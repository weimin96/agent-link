//! Single-invitation native provider. Driver element tokens never survive an
//! invocation. Opaque references are single-use, exact peer/session bound, and
//! a fresh tree with the same protected fingerprint must precede an action.
use super::super::mac;
use super::{controls, vision, Release, SelectedWindow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use devbridge_application::computer::ScopedComputerProvider;
use devbridge_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use devbridge_protocol::{
    ComputerControl, ComputerControlRole, ComputerOperation, ComputerReceipt,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
type Result<T> = std::result::Result<T, DomainError>;
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "computer window access is no longer authorized",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "computer operation not confirmed; do not retry",
    )
}
#[derive(Clone)]
pub(in crate::plugins) struct Key {
    pub name: String,
    pub digest: [u8; 32],
    pub fill: Option<String>,
    expires: Instant,
}
struct Local {
    owner: Option<(SessionId, DeviceId)>,
    refs: BTreeMap<RequestId, Key>,
    stopped: bool,
    visual: vision::Slot,
}
pub(in crate::plugins) struct NativeProvider {
    window: SelectedWindow,
    dir: PathBuf,
    entry: PathBuf,
    release: Release,
    disable: watch::Receiver<bool>,
    stop_tx: watch::Sender<bool>,
    local: Mutex<Local>,
    // Serializes exact cleanup with stop(), independent of a cancelled RPC future.
    done: Arc<tokio::sync::Mutex<()>>,
}
impl NativeProvider {
    pub(super) fn new(
        window: SelectedWindow,
        dir: PathBuf,
        entry: PathBuf,
        release: Release,
        stop_tx: watch::Sender<bool>,
        disable: watch::Receiver<bool>,
    ) -> Self {
        Self {
            window,
            dir,
            entry,
            release,
            disable,
            stop_tx,
            local: Mutex::new(Local {
                owner: None,
                refs: BTreeMap::new(),
                stopped: false,
                visual: vision::Slot::default(),
            }),
            done: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
    fn key(&self, local: &Local, op: &ComputerOperation) -> Result<Key> {
        let (id, fill) = match op {
            ComputerOperation::Press { control_id } => (control_id, None),
            ComputerOperation::Fill { control_id, text } => (control_id, Some(text)),
            _ => return Err(denied()),
        };
        let mut key = local
            .refs
            .get(id)
            .filter(|k| k.expires > Instant::now())
            .cloned()
            .ok_or_else(denied)?;
        if (fill.is_some() && !controls::field(&self.window, &key.name))
            || (fill.is_none()
                && self.window.app != "com.apple.calculator"
                && !controls::navigation(&self.window, &key.name))
        {
            return Err(denied());
        }
        key.fill = fill.cloned();
        Ok(key)
    }
    fn authorized(&self, s: SessionId, p: DeviceId) -> Result<()> {
        let mut local = self.local.lock().map_err(|_| denied())?;
        if local.stopped
            || *self.disable.borrow()
            || self.disable.has_changed().is_err()
            || *self.stop_tx.borrow()
        {
            return Err(denied());
        }
        if *local.owner.get_or_insert((s, p)) != (s, p) {
            return Err(denied());
        }
        Ok(())
    }
    async fn perform_visual(
        &self,
        s: SessionId,
        p: DeviceId,
        id: RequestId,
        op: &ComputerOperation,
        expires: DateTime<Utc>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<ComputerReceipt> {
        let lock = self.done.clone().try_lock_owned().map_err(|_| denied())?;
        let job = {
            let mut local = self.local.lock().map_err(|_| denied())?;
            local.refs.clear();
            local.visual.take(op)?
        };
        let (dir, entry, release, window) = (
            self.dir.clone(),
            self.entry.clone(),
            self.release,
            self.window.clone(),
        );
        let mut disable = self.disable.clone();
        let mut stop = self.stop_tx.subscribe();
        let (tx, rx) = watch::channel(false);
        let out=tokio::spawn(async move{
            let _guard=lock;
            let budget=(expires-Utc::now()).to_std().unwrap_or_default().min(Duration::from_secs(12));
            let work=mac::visual_operation(dir,entry,release,window,job,rx);tokio::pin!(work);
            tokio::select!{biased;r=&mut work=>r,
                _=async{if *cancel.borrow()||*disable.borrow()||*stop.borrow(){return}
                    tokio::select!{biased;_=cancel.changed()=>{},_=disable.changed()=>{},_=stop.changed()=>{},_=tokio::time::sleep(budget)=>{}}
                }=>{tx.send_replace(true);work.await}}
        }).await.map_err(|_|unknown())?.map_err(|e|DomainError::new(e.0,e.1))?;
        self.authorized(s, p)?;
        let (performed, dispatched, frame) = match out {
            vision::Outcome::Captured(c) => (
                true,
                false,
                Some(self.local.lock().map_err(|_| denied())?.visual.captured(c)),
            ),
            vision::Outcome::Dispatched => (false, true, None),
        };
        Ok(ComputerReceipt {
            request_id: id,
            controls: vec![],
            performed,
            dispatched,
            frame,
        })
    }
}
impl Drop for NativeProvider {
    fn drop(&mut self) {
        self.stop_tx.send_replace(true);
    }
}
#[async_trait]
impl ScopedComputerProvider for NativeProvider {
    fn owner_scope_active(&self) -> bool {
        !*self.disable.borrow()
            && self.disable.has_changed().is_ok()
            && !*self.stop_tx.borrow()
            && self.local.lock().is_ok_and(|local| !local.stopped)
    }
    fn approval_subject(
        &self,
        s: SessionId,
        p: DeviceId,
        op: &ComputerOperation,
    ) -> Result<String> {
        self.authorized(s, p)?;
        if op.visual() {
            return Ok(format!(
                "{} · {}",
                self.window.label(),
                if matches!(op, ComputerOperation::Snapshot) {
                    "采集所选窗口画面（另需批准分享）"
                } else {
                    "执行一次画面内操作（批准后切回此窗口）"
                }
            ));
        }
        match op {
            ComputerOperation::Inspect => Ok(self.window.label()),
            _ => {
                let local = self.local.lock().map_err(|_| denied())?;
                let key = self.key(&local, op)?;
                Ok(if key.fill.is_some() {
                    format!(
                        "{} · 空白文档（批准后请切回此窗口；应用可能自动保存）",
                        self.window.label()
                    )
                } else if let Some(cmd) = super::document_buttons::named(&key.name) {
                    super::document_buttons::subject(cmd, &self.window.label())
                } else if let Some(n) = key.name.strip_prefix("select-tab-") {
                    format!(
                        "{} · 切换第 {n} 个选项卡（批准后切回此窗口）",
                        self.window.label()
                    )
                } else if let Some(n) = key.name.strip_prefix("expand-section-") {
                    format!(
                        "{} · 展开第 {n} 个折叠区（批准后切回此窗口）",
                        self.window.label()
                    )
                } else {
                    format!("{} · {}", self.window.label(), key.name)
                })
            }
        }
    }
    fn preview_for_action(
        &self,
        s: SessionId,
        p: DeviceId,
        op: &ComputerOperation,
    ) -> Result<devbridge_protocol::ComputerFrame> {
        self.authorized(s, p)?;
        self.local.lock().map_err(|_| denied())?.visual.preview(op)
    }
    fn mark_frame_shared(&self, s: SessionId, p: DeviceId, id: RequestId) -> Result<()> {
        self.authorized(s, p)?;
        self.local.lock().map_err(|_| denied())?.visual.share(id)
    }
    fn forget_frame(&self) {
        if let Ok(mut l) = self.local.lock() {
            l.visual.clear()
        }
    }
    async fn perform_approved(
        &self,
        s: SessionId,
        p: DeviceId,
        id: RequestId,
        op: &ComputerOperation,
        expires: DateTime<Utc>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<ComputerReceipt> {
        self.authorized(s, p)?;
        op.validate()?;
        if *cancel.borrow() || cancel.has_changed().is_err() || Utc::now() >= expires {
            return Err(denied());
        }
        if op.visual() {
            return self.perform_visual(s, p, id, op, expires, cancel).await;
        }
        let key = {
            let mut l = self.local.lock().map_err(|_| denied())?;
            let result = match op {
                ComputerOperation::Inspect => None,
                _ => Some(self.key(&l, op)?),
            };
            l.refs.clear();
            l.visual.clear();
            result
        };
        let lock = self.done.clone().try_lock_owned().map_err(|_| denied())?;
        let dir = self.dir.clone();
        let entry = self.entry.clone();
        let release = self.release;
        let window = self.window.clone();
        let mut disable = self.disable.clone();
        let mut stop = self.stop_tx.subscribe();
        // The worker owns and reaps both exact child handles even if this caller is
        // dropped while an operation is in flight. stop() joins via the same mutex.
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            let _lock = lock;
            let deadline = (expires - Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(Duration::from_secs(12));
            let job = mac::window_operation(dir, entry, release, window, key, rx);
            tokio::pin!(job);
            tokio::select! {biased;
              r=&mut job=>r,
              _=async{
               if *cancel.borrow()||*disable.borrow()||*stop.borrow(){return;}
               tokio::select!{biased;_=disable.changed()=>{},_=stop.changed()=>{},_=cancel.changed()=>{},_=tokio::time::sleep(deadline)=>{}}
              }=>{tx.send_replace(true);job.await}
            }
        });
        let result = task
            .await
            .map_err(|_| unknown())?
            .map_err(|e| DomainError::new(e.0, e.1))?;
        self.authorized(s, p)?;
        let mut controls = Vec::new();
        let mut l = self.local.lock().map_err(|_| denied())?;
        if l.stopped {
            return Err(denied());
        }
        if let Some(frame) = result {
            for name in frame.observations {
                controls.push(ComputerControl {
                    control_id: RequestId::new(),
                    role: ComputerControlRole::Observation,
                    name,
                });
            }
            for name in frame.controls.into_keys() {
                let id = RequestId::new();
                l.refs.insert(
                    id,
                    Key {
                        name: name.clone(),
                        digest: frame.digest,
                        fill: None,
                        expires: Instant::now() + Duration::from_secs(60),
                    },
                );
                controls.push(ComputerControl {
                    control_id: id,
                    role: if controls::field(&self.window, &name) {
                        ComputerControlRole::TextField
                    } else {
                        ComputerControlRole::Button
                    },
                    name,
                });
            }
        }
        Ok(ComputerReceipt {
            request_id: id,
            controls,
            performed: true,
            dispatched: false,
            frame: None,
        })
    }
    async fn stop(&self) -> Result<()> {
        self.stop_tx.send_replace(true);
        {
            let mut l = self.local.lock().map_err(|_| denied())?;
            l.stopped = true;
            l.refs.clear();
            l.visual.clear();
        }
        let _guard = self.done.lock().await;
        Ok(())
    }
}
