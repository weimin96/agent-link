use super::*;
use crate::{OwnerDecision, PendingApproval};
use agentlink_identity::{AuditEvent, InMemoryAuditSink, SystemClock};
use agentlink_protocol::{TerminalInputBody, TerminalOpenBody, TerminalReadBody, TerminalRefBody};
use agentlink_transport::TransportMode;
use std::path::PathBuf;
type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Prompt;
#[async_trait::async_trait]
impl ApprovalPrompt for Prompt {
    async fn prompt_owner(&self, _: &PendingApproval) -> OwnerDecision {
        unreachable!("test uses the existing session grant")
    }
    async fn approve_terminal(&self, _: &PendingTerminalApproval) -> bool {
        std::future::pending().await
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    owner: SessionTerminal,
    authority: LocalSessionAuthority,
    revoke: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
}
impl Fixture {
    fn new(audit: Arc<dyn AuditSink>) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let config = TerminalConfig {
            program: PathBuf::from("/bin/sh"),
            cwd: dir.path().canonicalize()?,
        };
        let session = SessionId::new();
        let peer = DeviceId::new();
        let authority = LocalSessionAuthority::new(Arc::new(SystemClock), audit.clone());
        authority.approve_session(
            session,
            peer,
            [3; 32],
            BTreeSet::from([Capability::FullTerminal]),
            Some(120),
        )?;
        let owner = SessionTerminal::new(Some(config), audit, peer, session);
        let (revoke, rx) = watch::channel(false);
        Ok(Self {
            _dir: dir,
            owner,
            authority,
            revoke,
            rx,
        })
    }
    async fn send(
        &mut self,
        body: MessageBody,
        approved: bool,
    ) -> Result<MessageBody, DomainError> {
        self.owner
            .dispatch(
                body,
                &Prompt,
                &self.authority,
                TransportCapabilities {
                    mode: TransportMode::Wss,
                    supports_pty: true,
                    supports_realtime_push: true,
                },
                Utc::now() + chrono::Duration::seconds(90),
                &mut self.rx,
                || true,
                approved,
            )
            .await
    }
}
fn open(id: RequestId) -> MessageBody {
    MessageBody::TerminalOpen(TerminalOpenBody {
        terminal_id: id,
        cols: 80,
        rows: 24,
    })
}
fn close(id: RequestId) -> MessageBody {
    MessageBody::TerminalClose(TerminalRefBody { terminal_id: id })
}
fn read(id: RequestId, cursor: u64) -> MessageBody {
    MessageBody::TerminalRead(TerminalReadBody {
        terminal_id: id,
        cursor,
        limit: 4096,
    })
}

#[tokio::test]
async fn dispatch_real_pty_rechecks_scope_returns_exact_receipt_and_revokes() -> TestResult {
    let audit = Arc::new(InMemoryAuditSink::new());
    let mut a = Fixture::new(audit.clone())?;
    let mut b = Fixture::new(audit.clone())?;
    let id = RequestId::new();
    assert!(
        matches!(a.send(open(id),true).await?, MessageBody::TerminalOpened(r) if r.idle_lease_seconds==12)
    );
    assert!(b.send(read(id, 0), true).await.is_err());
    assert!(b.send(close(id), true).await.is_err());
    assert!(a.send(open(RequestId::new()), true).await.is_err());
    let input = MessageBody::TerminalInput(TerminalInputBody {
        terminal_id: id,
        data_b64: base64::engine::general_purpose::STANDARD
            .encode(b"printf '\\nLIFE_%s\\n' READY\n"),
    });
    assert!(matches!(
        a.send(input, true).await?,
        MessageBody::TerminalInputAck(_)
    ));
    let mut bytes = Vec::new();
    let mut cursor = 0;
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let MessageBody::TerminalOutput(r) = a.send(read(id, cursor), true).await? else {
                return Err(conflict());
            };
            cursor = r.next_offset;
            bytes.extend(r.bytes()?);
            if String::from_utf8_lossy(&bytes)
                .lines()
                .any(|s| s.trim() == "LIFE_READY")
            {
                break Ok::<_, DomainError>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    let MessageBody::TerminalClosed(first) = a.send(close(id), true).await? else {
        return Err("close receipt missing".into());
    };
    assert_eq!(first.state, TerminalState::Closed);
    assert!(matches!(a.send(close(id),true).await?,MessageBody::TerminalClosed(r) if r==first));
    assert!(a.send(open(id), true).await.is_err());
    let next = RequestId::new();
    a.send(open(next), true).await?;
    a.revoke.send_replace(true);
    assert!(a.send(read(next, 0), true).await.is_err());
    a.owner.stop().await?;
    assert_eq!(
        a.owner.resources.receipt(next).map(|r| r.state),
        Some(TerminalState::Closed)
    );
    assert!(audit
        .snapshot()
        .iter()
        .all(|e| !e.result.contains("LIFE_READY")));
    Ok(())
}

#[tokio::test]
async fn cancelled_prompt_never_launches_and_new_id_still_works() -> TestResult {
    let audit = Arc::new(InMemoryAuditSink::new());
    let mut f = Fixture::new(audit.clone())?;
    let id = RequestId::new();
    tokio::select! { biased; _=f.send(open(id),false)=>return Err("unexpected approval".into()), _=std::future::ready(())=>{} }
    assert!(f.send(open(id), true).await.is_err());
    assert!(!audit
        .snapshot()
        .iter()
        .any(|e| e.action == "terminal.opened"));
    f.send(open(RequestId::new()), true).await?;
    f.owner.stop().await?;
    Ok(())
}

struct AuditRejectClose;
impl AuditSink for AuditRejectClose {
    fn record(&self, event: AuditEvent) -> Result<(), DomainError> {
        if event.action == "terminal.close" {
            return Err(cleanup_unknown());
        }
        Ok(())
    }
}
#[tokio::test]
async fn missing_close_audit_fences_native_replacement() -> TestResult {
    let mut f = Fixture::new(Arc::new(AuditRejectClose))?;
    let id = RequestId::new();
    f.send(open(id), true).await?;
    let MessageBody::TerminalClosed(receipt) = f.send(close(id), true).await? else {
        return Err("close receipt missing".into());
    };
    assert_eq!(receipt.state, TerminalState::CleanupUnknown);
    assert!(matches!(f.send(close(id),true).await?,MessageBody::TerminalClosed(r) if r==receipt));
    assert!(f.send(open(RequestId::new()), true).await.is_err());
    assert!(f.owner.stop().await.is_err());
    Ok(())
}

#[test]
fn cancelled_queued_native_launch_is_fenced_not_published() -> TestResult {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?;
    rt.block_on(async {
        let audit=Arc::new(InMemoryAuditSink::new());
        let mut f=Fixture::new(audit.clone())?;
        let (release, wait)=std::sync::mpsc::channel::<()>();
        let (started, ready)=tokio::sync::oneshot::channel();
        let first=tokio::task::spawn_blocking(move || { let _=started.send(()); let _=wait.recv(); });
        ready.await?;
        let id=RequestId::new();
        tokio::select! { biased; _=f.send(open(id),true)=>return Err("unexpected open".into()), _=std::future::ready(())=>{} }
        assert!(f.owner.resources.unconfirmed(id));
        assert!(f.owner.stop().await.is_err());
        assert!(f.send(open(RequestId::new()),true).await.is_err());
        release.send(())?;
        first.await?;
        // FIFO barrier after the queued native launch.
        tokio::task::spawn_blocking(|| ()).await?;
        assert!(!audit.snapshot().iter().any(|e| e.action=="terminal.opened" || e.action=="terminal.close"));
        Ok(())
    })
}

#[tokio::test]
async fn real_actor_renews_only_on_successful_activity_and_expires_at_exact_deadline() -> TestResult
{
    let mut f = Fixture::new(Arc::new(InMemoryAuditSink::new()))?;
    let id = RequestId::new();
    f.send(open(id), true).await?;
    f.send(read(id, 0), true).await?;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(8)).await;
    f.send(read(id, 0), true).await?;
    tokio::time::advance(Duration::from_secs(5)).await;
    // The opening lease has elapsed but the authorized read extended it.
    assert!(f.owner.active(id)?.closed().is_none());
    let invalid = MessageBody::TerminalRead(TerminalReadBody {
        terminal_id: id,
        cursor: 0,
        limit: 0,
    });
    assert!(f.send(invalid, true).await.is_err());
    tokio::time::advance(Duration::from_secs(7)).await;
    tokio::task::yield_now().await;
    let MessageBody::TerminalClosed(receipt) = f.send(close(id), true).await? else {
        return Err("expected closed receipt".into());
    };
    assert_eq!(receipt.reason, Some(TerminalCloseReason::IdleLeaseExpired));
    assert_eq!(receipt.state, TerminalState::Closed);
    Ok(())
}

#[tokio::test]
async fn discarded_spawn_closes_the_real_unpublished_shell_and_audits_once() -> TestResult {
    let audit = Arc::new(InMemoryAuditSink::new());
    let f = Fixture::new(audit.clone())?;
    let id = RequestId::new();
    let pending = UnpublishedPty::spawn(
        f.owner.config.clone().ok_or("config")?,
        80,
        24,
        audit.clone(),
        f.owner.resources.scope(),
        id,
        f.rx.clone(),
        Utc::now() + chrono::Duration::seconds(30),
    )
    .await?;
    drop(pending);
    assert_eq!(
        audit
            .snapshot()
            .iter()
            .filter(|e| e.action == "terminal.close"
                && e.decision == "confirmed"
                && e.result.contains(&id.to_string()))
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn rejected_native_config_consumes_id_but_not_live_slot() -> TestResult {
    let mut f = Fixture::new(Arc::new(InMemoryAuditSink::new()))?;
    let config = f.owner.config.clone().ok_or("config")?;
    f.owner.config.as_mut().ok_or("config")?.cwd = PathBuf::from("relative");
    let id = RequestId::new();
    assert!(f
        .send(open(id), true)
        .await
        .is_err_and(|e| e.code() == ErrorCode::InvalidArgument));
    f.owner.config = Some(config);
    assert!(f
        .send(open(id), true)
        .await
        .is_err_and(|e| e.code() == ErrorCode::RequestConflict));
    f.send(open(RequestId::new()), true).await?;
    f.owner.stop().await?;
    Ok(())
}
