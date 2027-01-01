//! Ordinary tasks own a process group, not just the executable that was launched.
//! Keep the group leader waitable until *all* signals have been sent. A wait()
//! before killpg() would let the kernel reuse the numerical group identity.
use super::{wait_for_cancel, Ending, ExecutionConfig, RuntimeChild};
use rustix::io::Errno;
use rustix::process::{
    kill_process_group, test_kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions,
};
use std::{io, process::ExitStatus, time::Duration};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;

struct OwnedGroup {
    leader: Pid,
    armed: bool,
}

impl OwnedGroup {
    fn exited(&self) -> io::Result<bool> {
        loop {
            match waitid(
                WaitId::Pid(self.leader),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
            ) {
                Err(Errno::INTR) => continue,
                other => return Ok(other?.is_some()),
            }
        }
    }

    async fn wait_for_leader(&self) -> io::Result<()> {
        // Register first: an exit between subscription and waitid cannot be lost.
        let mut changes = signal(SignalKind::child())?;
        while !self.exited()? {
            changes
                .recv()
                .await
                .ok_or_else(|| io::Error::other("child event stream closed"))?;
        }
        Ok(())
    }

    fn signal(&self, sig: Signal) -> io::Result<()> {
        // A positive waitid (live OR waitable) identifies our own unreaped child.
        // ECHILD or any other uncertainty must never result in a numerical kill.
        self.exited()?;
        match kill_process_group(self.leader, sig) {
            Ok(()) | Err(Errno::SRCH) => Ok(()),
            // Darwin returns EPERM for a group containing only a zombie. This
            // is not proof of absence; reap then require ESRCH below.
            Err(Errno::PERM) if self.exited()? => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    async fn verify_gone(&self) -> io::Result<()> {
        loop {
            // Read-only after reap: PID/PGID reuse can cause Unknown, not a kill.
            match test_kill_process_group(self.leader) {
                Err(Errno::SRCH) => return Ok(()),
                Ok(()) | Err(Errno::INTR | Errno::PERM) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
}

impl Drop for OwnedGroup {
    fn drop(&mut self) {
        if self.armed {
            // A dropped task future before reap still owns its group; never leave
            // descendants merely because Tokio's kill-on-drop targets the leader.
            let _ = self.signal(Signal::KILL);
        }
    }
}

pub(super) async fn settle_execution(
    child: &mut RuntimeChild,
    cancel: &mut watch::Receiver<bool>,
    config: &ExecutionConfig,
) -> (Option<ExitStatus>, Ending) {
    let Some(leader) = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(Pid::from_raw)
    else {
        return (None, Ending::Natural);
    };
    let mut group = OwnedGroup {
        leader,
        armed: true,
    };
    let (ending, observed) = tokio::select! {
        biased;
        _ = wait_for_cancel(cancel) => (Ending::Cancelled, true),
        () = tokio::time::sleep(config.timeout) => (Ending::Timeout, true),
        event = group.wait_for_leader() => (Ending::Natural, event.is_ok()),
    };
    if !matches!(ending, Ending::Natural) && group.signal(Signal::TERM).is_ok() {
        tokio::time::sleep(config.cancel_grace).await;
    }
    // A naturally exited leader cannot legitimately leave running work attached
    // to this ordinary task. Independent user-owned PTYs do not use this runner.
    if group.signal(Signal::KILL).is_err() {
        return (None, ending);
    }
    group.armed = false; // No group signal, including Drop, is allowed after this point.
    let status = tokio::time::timeout(Duration::from_secs(2), async {
        let status = child.wait().await?;
        group.verify_gone().await?;
        Ok::<_, io::Error>(status)
    })
    .await;
    match status {
        Ok(Ok(status)) if observed => (Some(status), ending),
        _ => (None, ending),
    }
}
