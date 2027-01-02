//! Exact HWND UI Automation adapter. Fixed signed-system helper, JSON data on
//! stdin, no credentials/screenshot/input desktop APIs or remote script parser.
use super::{vision, SelectedWindow};
#[cfg(windows)]
use agentlink_application::computer::CuaFailure;
use agentlink_application::computer::ScopedComputerProvider;
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use agentlink_protocol::{
    ComputerControl, ComputerControlRole, ComputerOperation, ComputerReceipt,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::watch,
};
type Result<T> = std::result::Result<T, DomainError>;
const SCRIPT: &str = include_str!("windows-native.ps1");
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "所选 Windows 窗口未能核验。请确认它仍打开、无弹窗，并在审批后切回所选窗口。",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "Windows 控件操作结果未确认，请在本机核实，不要自动重试。",
    )
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "Windows UI 自动化不可用：需要普通用户交互会话、受信系统组件和已支持的应用窗口。",
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ref {
    name: String,
    token: String,
}
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
impl NativeBounds {
    fn valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(|n| n.is_finite() && n.abs() < 32768.)
            && self.width > 0.
            && self.height > 0.
    }
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ScrollStatus {
    Verified,
    Unsupported,
    Edge,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    ok: bool,
    #[serde(default)]
    uncertain: bool,
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    scroll_status: Option<ScrollStatus>,
    #[serde(default)]
    ui_bounds: Option<NativeBounds>,
    #[serde(default)]
    windows: Vec<SelectedWindow>,
    #[serde(default)]
    refs: Vec<Ref>,
    #[serde(default)]
    summary: Vec<String>,
}
/// Kernel-defined SystemRoot, not PATH, ComSpec, profile or a user-writable
/// environment variable. Resolve before starting PowerShell so its module base
/// is the installed system directory. There is no fallback to another exe.
pub(super) fn system_shell() -> Result<PathBuf> {
    let p = std::fs::canonicalize(
        r"\\?\GLOBALROOT\SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe",
    )
    .map_err(|_| unavailable())?;
    // .NET Framework module lookup expects an ordinary drive-qualified root.
    let path = p.to_str().ok_or_else(unavailable)?;
    let dos = path.strip_prefix(r"\\?\").unwrap_or(path);
    if dos.len() < 3 || !dos.as_bytes()[0].is_ascii_alphabetic() || !dos[1..].starts_with(r":\") {
        return Err(unavailable());
    }
    Ok(PathBuf::from(dos))
}
async fn run(
    q: Value,
    mut cancel: watch::Receiver<bool>,
    mut disabled: watch::Receiver<bool>,
    budget: Duration,
) -> Result<Reply> {
    let input = serde_json::to_vec(&q).map_err(|_| denied())?;
    if input.len() > 4096
        || budget.is_zero()
        || *cancel.borrow()
        || *disabled.borrow()
        || cancel.has_changed().is_err()
        || disabled.has_changed().is_err()
    {
        return Err(denied());
    }
    let executable = tokio::task::spawn_blocking(system_shell)
        .await
        .map_err(|_| unavailable())??;
    let home = executable.parent().ok_or_else(unavailable)?;
    let system = home.ancestors().nth(2).ok_or_else(unavailable)?;
    let os_root = system.parent().ok_or_else(unavailable)?;
    let mut cmd = Command::new(&executable);
    cmd.env_clear()
        .current_dir(home)
        .env("SystemRoot", os_root)
        .env("windir", os_root)
        .env("PATH", system)
        .env("PSModulePath", home.join("Modules"))
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            SCRIPT,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW. No elevation or uiAccess.
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
    let stdout = child.stdout.take().ok_or_else(unavailable)?;
    let action = q["mode"] == "act" || q["mode"] == "visual_scroll";
    let interrupted = || if action { unknown() } else { unavailable() };
    let result = tokio::select! {biased;
        _=cancel.changed()=>Err(interrupted()),
        _=disabled.changed()=>Err(interrupted()),
        _=tokio::time::sleep(budget)=>Err(interrupted()),
        out=async {
            stdin.write_all(&input).await.map_err(|_|interrupted())?;
            stdin.shutdown().await.map_err(|_|interrupted())?;
            drop(stdin);
            let mut out=Vec::new();
            stdout.take(16_385).read_to_end(&mut out).await.map_err(|_|interrupted())?;
            if out.len()>16_384 {return Err(interrupted());}
            let status=child.wait().await.map_err(|_|interrupted())?;
            let reply:Reply=serde_json::from_slice(&out).map_err(|_|interrupted())?;
            if reply.uncertain {return Err(unknown());}
            if !status.success()||!reply.ok {return Err(denied());}
            Ok(reply)
        }=>out,
    };
    if result.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.start_kill();
        if !matches!(
            tokio::time::timeout(Duration::from_secs(2), child.wait()).await,
            Ok(Ok(_))
        ) {
            return Err(unknown());
        }
    }
    result
}
fn supported(w: &SelectedWindow) -> bool {
    w.pid > 0
        && w.started_us > 0
        && w.window_id > 0
        && (matches!(
            w.app.as_str(),
            "win.notepad" | "win.calculator" | "win.paint"
        ) || w.app.strip_prefix("win.structure.").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 56
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+'))
        }))
}
pub(super) async fn candidates() -> std::result::Result<Vec<SelectedWindow>, String> {
    let (_tx, rx) = watch::channel(false);
    let r = run(
        json!({"mode":"list"}),
        rx.clone(),
        rx,
        Duration::from_secs(12),
    )
    .await
    .map_err(|e| e.to_string())?;
    if r.windows.len() > 32 || r.windows.iter().any(|w| !supported(w)) {
        return Err("窗口列表无效".into());
    }
    Ok(r.windows)
}
pub(super) async fn check(window: &SelectedWindow) -> std::result::Result<(), String> {
    if !supported(window) {
        return Err("不支持的窗口".into());
    }
    let (_tx, rx) = watch::channel(false);
    let reply = run(
        json!({"mode":"check","window":window}),
        rx.clone(),
        rx,
        Duration::from_secs(8),
    )
    .await
    .map_err(|e| e.to_string())?;
    if reply.scroll_status.is_some()
        || reply.ui_bounds.is_some()
        || !reply.confirmed
        || !reply.windows.is_empty()
        || !reply.summary.is_empty()
        || !reply.refs.is_empty()
    {
        return Err("所选窗口未确认".into());
    }
    Ok(())
}
#[cfg(windows)]
pub(super) async fn visual_check(
    w: &SelectedWindow,
    input_type: Option<&str>,
    cancel: watch::Receiver<bool>,
    disabled: watch::Receiver<bool>,
    budget: Duration,
) -> std::result::Result<NativeBounds, &'static str> {
    let r = run(
        json!({"mode":"visual","window":w,"input_type":input_type}),
        cancel,
        disabled,
        budget,
    )
    .await
    .map_err(|_| "所选窗口身份或安全上下文未获核验")?;
    if r.scroll_status.is_some()
        || !r.confirmed
        || !r.refs.is_empty()
        || !r.summary.is_empty()
        || !r.windows.is_empty()
    {
        return Err("所选窗口未确认");
    }
    r.ui_bounds
        .filter(|b| b.valid())
        .ok_or("所选窗口尺寸未确认")
}
#[cfg(windows)]
pub(super) async fn native_scroll(
    q: Value,
    cancel: watch::Receiver<bool>,
    disabled: watch::Receiver<bool>,
    budget: Duration,
) -> std::result::Result<ScrollStatus, CuaFailure> {
    let reply = run(q, cancel, disabled, budget).await.map_err(|e| {
        if e.code() == ErrorCode::StateUnknown {
            CuaFailure::DriverInputUncertain
        } else {
            CuaFailure::NativeFocus
        }
    })?;
    scroll_status(reply)
}
fn scroll_status(
    reply: Reply,
) -> std::result::Result<ScrollStatus, agentlink_application::computer::CuaFailure> {
    use agentlink_application::computer::CuaFailure;
    if !reply.ok
        || reply.uncertain
        || !reply.windows.is_empty()
        || !reply.refs.is_empty()
        || !reply.summary.is_empty()
        || reply.ui_bounds.is_some()
    {
        return Err(CuaFailure::DriverInputUncertain);
    }
    match (reply.scroll_status, reply.confirmed) {
        (Some(ScrollStatus::Verified), true) => Ok(ScrollStatus::Verified),
        (Some(s @ (ScrollStatus::Unsupported | ScrollStatus::Edge)), false) => Ok(s),
        _ => Err(CuaFailure::DriverInputUncertain),
    }
}
#[derive(Clone)]
struct Handle {
    name: String,
    token: String,
    role: ComputerControlRole,
    expiry: Instant,
}
#[derive(Default)]
struct Bound {
    owner: Option<(SessionId, DeviceId)>,
    refs: BTreeMap<RequestId, Handle>,
    visual: vision::Slot,
}
pub(super) struct Provider {
    window: SelectedWindow,
    state: Mutex<Bound>,
    cua: Option<PathBuf>,
    tx: watch::Sender<bool>,
    disabled: watch::Receiver<bool>,
    done: Arc<tokio::sync::Mutex<()>>,
}
impl Provider {
    pub(super) fn new(
        window: SelectedWindow,
        tx: watch::Sender<bool>,
        disabled: watch::Receiver<bool>,
        cua: Option<PathBuf>,
    ) -> Self {
        Self {
            window,
            cua,
            state: Mutex::new(Bound::default()),
            tx,
            disabled,
            done: Arc::default(),
        }
    }
    fn authorized(&self, s: SessionId, p: DeviceId) -> Result<std::sync::MutexGuard<'_, Bound>> {
        if *self.tx.borrow() || *self.disabled.borrow() || self.disabled.has_changed().is_err() {
            return Err(denied());
        }
        let mut b = self.state.lock().map_err(|_| denied())?;
        if *b.owner.get_or_insert((s, p)) != (s, p) {
            return Err(denied());
        }
        Ok(b)
    }
    fn lookup(b: &Bound, op: &ComputerOperation) -> Result<Option<Handle>> {
        let (id, role) = match op {
            ComputerOperation::Inspect => return Ok(None),
            ComputerOperation::Press { control_id } => (control_id, ComputerControlRole::Button),
            ComputerOperation::Fill { control_id, .. } => {
                (control_id, ComputerControlRole::TextField)
            }
            _ => return Err(denied()),
        };
        b.refs
            .get(id)
            .filter(|h| h.role == role && h.expiry > Instant::now())
            .cloned()
            .map(Some)
            .ok_or_else(denied)
    }
    #[cfg(windows)]
    async fn perform_visual(
        &self,
        s: SessionId,
        p: DeviceId,
        id: RequestId,
        op: &ComputerOperation,
        expires: DateTime<Utc>,
        cancel: watch::Receiver<bool>,
    ) -> Result<ComputerReceipt> {
        let dir = self.cua.clone().ok_or_else(unavailable)?;
        let lock = self.done.clone().try_lock_owned().map_err(|_| denied())?;
        let job = {
            let mut state = self.authorized(s, p)?;
            state.refs.clear();
            state.visual.take(op)?
        };
        let w = self.window.clone();
        let disabled = self.disabled.clone();
        let budget = (expires - Utc::now())
            .to_std()
            .map_err(|_| denied())?
            .min(Duration::from_secs(13));
        let out = tokio::spawn(async move {
            let _guard = lock;
            super::windows_cua_session::visual(&dir, &w, job, cancel, disabled, budget).await
        })
        .await
        .map_err(|_| unknown())??;
        let mut state = self.authorized(s, p)?;
        let (performed, dispatched, frame) = match out {
            vision::Outcome::Captured(c) => (true, false, Some(state.visual.captured(c))),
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
fn native_document_scope(app: &str) -> bool {
    app.strip_prefix("win.structure.").is_some_and(|id| {
        !id.is_empty()
            && id.len() <= 56
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+'))
    })
}
fn role(app: &str, name: &str) -> Option<ComputerControlRole> {
    if native_document_scope(app) {
        if super::document_buttons::named(name).is_some() {
            return Some(ComputerControlRole::Button);
        }
        if name == "empty-document" {
            return Some(ComputerControlRole::TextField);
        }
        if name
            .strip_prefix("select-tab-")
            .or_else(|| name.strip_prefix("expand-section-"))
            .is_some_and(|n| {
                n.parse::<u8>()
                    .is_ok_and(|i| (1..=12).contains(&i) && n == i.to_string())
            })
        {
            return Some(ComputerControlRole::Button);
        }
    }
    if app == "win.notepad" && name == "empty-note" {
        return Some(ComputerControlRole::TextField);
    }
    if app == "win.calculator"
        && name.len() == 7
        && name.starts_with("digit-")
        && name.as_bytes()[6].is_ascii_digit()
    {
        return Some(ComputerControlRole::Button);
    }
    None
}
fn valid_summary(s: &str) -> bool {
    let Some((k, n)) = s.rsplit_once('-') else {
        return false;
    };
    matches!(
        k,
        "readonly-buttons" | "readonly-editors" | "readonly-tabs" | "readonly-other-controls"
    ) && n.len() <= 3
        && n.bytes().all(|c| c.is_ascii_digit())
        && n.parse::<u16>().is_ok_and(|i| (1..=241).contains(&i))
}
fn observe(app: &str, r: Reply) -> Result<(BTreeMap<RequestId, Handle>, Vec<ComputerControl>)> {
    let mut refs = BTreeMap::new();
    let mut controls = Vec::new();
    let mut unique = BTreeSet::new();
    let mut tokens = BTreeSet::new();
    if r.scroll_status.is_some()
        || r.ui_bounds.is_some()
        || r.confirmed
        || !r.windows.is_empty()
        || r.refs.len() + r.summary.len() > 32
    {
        return Err(denied());
    }
    for el in r.refs {
        let role = role(app, &el.name).ok_or_else(denied)?;
        let rid = if native_document_scope(app) {
            let Some((rid, hash)) = el.token.split_once('#') else {
                return Err(denied());
            };
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(denied());
            }
            rid
        } else {
            el.token.as_str()
        };
        if rid.len() > 128
            || rid.is_empty()
            || !rid.split('.').all(|p| p.parse::<i32>().is_ok())
            || !tokens.insert(rid.to_owned())
            || !unique.insert(el.name.clone())
        {
            return Err(denied());
        }
        let id = RequestId::new();
        refs.insert(
            id,
            Handle {
                name: el.name.clone(),
                token: el.token,
                role,
                expiry: Instant::now() + Duration::from_secs(60),
            },
        );
        controls.push(ComputerControl {
            control_id: id,
            name: el.name,
            role,
        });
    }
    for name in r.summary {
        if !valid_summary(&name) || !unique.insert(name.clone()) {
            return Err(denied());
        }
        // Deliberately do NOT register an actionable handle.
        controls.push(ComputerControl {
            control_id: RequestId::new(),
            role: ComputerControlRole::Observation,
            name,
        });
    }
    Ok((refs, controls))
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.tx.send_replace(true);
    }
}
#[async_trait]
impl ScopedComputerProvider for Provider {
    fn owner_scope_active(&self) -> bool {
        !*self.tx.borrow()
            && !*self.disabled.borrow()
            && self.disabled.has_changed().is_ok()
            && self.state.lock().is_ok()
    }
    fn approval_subject(
        &self,
        s: SessionId,
        p: DeviceId,
        op: &ComputerOperation,
    ) -> Result<String> {
        let b = self.authorized(s, p)?;
        let scope = self.window.label();
        if op.visual() {
            if self.cua.is_none() {
                return Err(unavailable());
            }
            return Ok(format!(
                "{scope} · {}",
                if matches!(op, ComputerOperation::Snapshot) {
                    "采集所选窗口画面（另需批准分享）"
                } else {
                    "执行一次画面内操作（批准后切回此窗口）"
                }
            ));
        }
        Ok(match Self::lookup(&b, op)? {
            Some(h) if super::document_buttons::named(&h.name).is_some() => {
                super::document_buttons::subject(
                    super::document_buttons::named(&h.name).ok_or_else(denied)?,
                    &scope,
                )
            }
            Some(h) if h.name == "empty-document" => {
                format!("{scope} · 填写唯一空白文档（应用可能自动保存；批准后切回此窗口）")
            }
            Some(h) if h.name.starts_with("expand-section-") => format!(
                "{scope} · 展开第 {} 个折叠区（批准后切回此窗口）",
                &h.name["expand-section-".len()..]
            ),
            Some(h) if h.name.starts_with("select-tab-") => format!(
                "{scope} · 选择第 {} 个选项卡（批准后切回此窗口）",
                &h.name["select-tab-".len()..]
            ),
            Some(h) => format!("{} · {}（批准后请切回此窗口）", scope, h.name),
            None => scope,
        })
    }
    fn preview_for_action(
        &self,
        s: SessionId,
        p: DeviceId,
        op: &ComputerOperation,
    ) -> Result<agentlink_protocol::ComputerFrame> {
        self.authorized(s, p)?.visual.preview(op)
    }
    fn mark_frame_shared(&self, s: SessionId, p: DeviceId, id: RequestId) -> Result<()> {
        self.authorized(s, p)?.visual.share(id)
    }
    fn forget_frame(&self) {
        if let Ok(mut b) = self.state.lock() {
            b.visual.clear();
        }
    }
    async fn perform_approved(
        &self,
        s: SessionId,
        p: DeviceId,
        id: RequestId,
        op: &ComputerOperation,
        expires: DateTime<Utc>,
        cancel: watch::Receiver<bool>,
    ) -> Result<ComputerReceipt> {
        op.validate()?;
        if op.visual() {
            #[cfg(windows)]
            {
                return self.perform_visual(s, p, id, op, expires, cancel).await;
            }
            #[cfg(not(windows))]
            {
                return Err(unavailable());
            }
        }
        let mut q = json!({"mode":"inspect","window":self.window});
        if native_document_scope(&self.window.app) {
            q["commands"] = json!(super::document_buttons::COMMANDS);
        }
        let lock = self.done.clone().try_lock_owned().map_err(|_| denied())?;
        {
            let mut b = self.authorized(s, p)?;
            let key = Self::lookup(&b, op)?;
            b.refs.clear();
            b.visual.clear();
            if let Some(h) = key {
                q["mode"] = json!("act");
                q["name"] = json!(h.name);
                q["token"] = json!(h.token);
                match op {
                    ComputerOperation::Fill { text, .. } => {
                        q["action"] = json!("fill");
                        q["text"] = json!(text)
                    }
                    ComputerOperation::Press { .. } => q["action"] = json!("press"),
                    _ => return Err(denied()),
                }
            }
        }
        let remaining = (expires - Utc::now())
            .to_std()
            .map_err(|_| denied())?
            .min(Duration::from_secs(12));
        let disabled = self.disabled.clone();
        // Detached from a cancelled request until our exact child is reaped;
        // stop() signals and joins this lock. No unknown write is replayed.
        #[cfg(windows)]
        let cua = self
            .cua
            .clone()
            .zip(matches!(op, ComputerOperation::Inspect).then(|| self.window.clone()));
        let reply = tokio::spawn(async move {
            let _guard = lock;
            #[cfg(windows)]
            if let Some((dir, w)) = cua {
                let deadline = Instant::now() + remaining;
                // Native precheck first: no password, nested dialog or foreign UI.
                // Native opaque refs are still exclusively consumed by typed UIA writes.
                let mut r = run(q, cancel.clone(), disabled.clone(), remaining).await?;
                let t = deadline.saturating_duration_since(Instant::now());
                r.summary = super::windows_cua_session::inspect(&dir, &w, cancel, disabled, t)
                    .await
                    .map_err(|message| {
                        DomainError::new(ErrorCode::CapabilityUnavailable, message)
                    })?;
                return Ok(r);
            }
            run(q, cancel, disabled, remaining).await
        })
        .await
        .map_err(|_| unknown())??;
        let mut b = self.authorized(s, p)?;
        let controls = if matches!(op, ComputerOperation::Inspect) {
            let (refs, items) = observe(&self.window.app, reply)?;
            b.refs = refs;
            items
        } else if reply.scroll_status.is_none()
            && reply.ui_bounds.is_none()
            && reply.confirmed
            && reply.refs.is_empty()
            && reply.windows.is_empty()
            && reply.summary.is_empty()
        {
            Vec::new()
        } else {
            return Err(unknown());
        };
        Ok(ComputerReceipt {
            request_id: id,
            controls,
            performed: true,
            dispatched: false,
            frame: None,
        })
    }
    async fn stop(&self) -> Result<()> {
        self.tx.send_replace(true);
        {
            let mut b = self.state.lock().map_err(|_| denied())?;
            b.refs.clear();
            b.visual.clear();
        }
        let _ = self.done.lock().await;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn reply(v: Value) -> Result<Reply> {
        serde_json::from_value(v).map_err(|_| denied())
    }
    #[test]
    fn embedded_windows_helper_fits_createprocess_command_line_limit() {
        // CreateProcessW has a 32767 UTF-16-unit limit. Count conservative
        // escape overhead plus the fixed signed-system shell path/flags.
        let escaped = SCRIPT.encode_utf16().count()
            + SCRIPT.chars().filter(|c| matches!(c, '"' | '\\')).count()
            + 1024;
        assert!(
            escaped < 32767,
            "embedded helper exceeds Windows process argument budget"
        );
    }
    #[test]
    fn native_bounds_are_finite_nonempty() {
        assert!(NativeBounds {
            x: -4.,
            y: 20.,
            width: 700.,
            height: 800.
        }
        .valid());
        for width in [0., -10., f64::NAN, 32768.] {
            assert!(!NativeBounds {
                x: 0.,
                y: 0.,
                width,
                height: 20.
            }
            .valid())
        }
    }
    #[test]
    fn scroll_outcome_never_treats_unsupported_or_unknown_as_verified() -> Result<()> {
        assert_eq!(
            scroll_status(reply(
                json!({"ok":true,"confirmed":true,"scroll_status":"verified"})
            )?)
            .ok(),
            Some(ScrollStatus::Verified)
        );
        assert_eq!(
            scroll_status(reply(
                json!({"ok":true,"confirmed":false,"scroll_status":"unsupported"})
            )?)
            .ok(),
            Some(ScrollStatus::Unsupported)
        );
        assert_eq!(
            scroll_status(reply(
                json!({"ok":true,"confirmed":false,"scroll_status":"edge"})
            )?)
            .ok(),
            Some(ScrollStatus::Edge)
        );
        assert!(scroll_status(reply(
            json!({"ok":true,"confirmed":true,"scroll_status":"unsupported"})
        )?)
        .is_err());
        assert!(scroll_status(reply(json!({"ok":true,"confirmed":true}))?).is_err());
        assert!(scroll_status(reply(
            json!({"ok":true,"confirmed":true,"uncertain":true,"scroll_status":"verified"})
        )?)
        .is_err());
        Ok(())
    }
    #[test]
    fn inspected_handles_are_app_typed_and_observations_are_never_writable() -> Result<()> {
        let r = reply(
            json!({"ok":true,"refs":[{"name":"empty-note","token":"1.2.3"}],"summary":["readonly-editors-1"]}),
        )?;
        let (refs, controls) = observe("win.notepad", r)?;
        let b = Bound {
            owner: None,
            refs,
            visual: vision::Slot::default(),
        };
        assert!(Provider::lookup(
            &b,
            &ComputerOperation::Fill {
                control_id: controls[0].control_id,
                text: "你好".into()
            }
        )?
        .is_some());
        assert!(Provider::lookup(
            &b,
            &ComputerOperation::Press {
                control_id: controls[0].control_id
            }
        )
        .is_err());
        assert!(Provider::lookup(
            &b,
            &ComputerOperation::Press {
                control_id: controls[1].control_id
            }
        )
        .is_err());
        for (app, name, token) in [
            ("win.notepad", "digit-1", "1"),
            ("win.paint", "empty-note", "1"),
            ("win.calculator", "digit-1", "private-title"),
            ("win.terminal", "empty-note", "1"),
        ] {
            assert!(observe(
                app,
                reply(json!({"ok":true,"refs":[{"name":name,"token":token}]}))?
            )
            .is_err());
        }
        assert!(!valid_summary("readonly-secret-1"));
        assert!(reply(json!({"ok":true,"document":"secret"})).is_err());
        Ok(())
    }

    #[test]
    fn generic_controls_only_accept_canonical_actions_and_unique_native_ids() -> Result<()> {
        let app = "win.structure.Fixture";
        let make = |mut refs: Value| {
            for row in refs.as_array_mut().ok_or_else(denied)? {
                let rid = row["token"].as_str().ok_or_else(denied)?;
                row["token"] = json!(format!("{rid}#{}", "a".repeat(64)));
            }
            reply(json!({"ok":true,"refs":refs}))
        };
        let (_, items) = observe(
            app,
            make(json!([
                {"name":"select-tab-2","token":"1.2.3"},
                {"name":"empty-document","token":"1.2.4"}
            ]))?,
        )?;
        assert!(observe(
            app,
            reply(json!({"ok":true,"refs":[{"name":"select-tab-1","token":"1"}]}))?
        )
        .is_err());
        assert_eq!(items[0].role, ComputerControlRole::Button);
        assert_eq!(items[1].role, ComputerControlRole::TextField);
        let (_, nav) = observe(app, make(json!([{"name":"zoom-in","token":"3.4"}]))?)?;
        assert_eq!(nav[0].role, ComputerControlRole::Button);
        assert!(observe(
            app,
            make(json!([{"name":"Next page (private filename)","token":"3.4"}]))?
        )
        .is_err());
        for name in [
            "select-tab-0",
            "select-tab-01",
            "select-tab-13",
            "click",
            "empty-note",
            "password",
        ] {
            assert!(observe(app, make(json!([{"name":name,"token":"1.2"}]))?).is_err());
        }
        assert!(observe(
            app,
            make(json!([
                {"name":"select-tab-1","token":"1.2"}, {"name":"select-tab-2","token":"1.2"}
            ]))?
        )
        .is_err());
        Ok(())
    }

    /// Production candidate discovery (including signature, process lifetime
    /// and protected install path), not a fixture provider or injected HWND.
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[tokio::test]
    #[ignore = "real Windows: scripts/windows-generic-window-smoke.ps1, explicit owner approval"]
    async fn real_owned_generic_document() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let pid = std::env::var("AGENTLINK_OWNED_DOCUMENT_PID")?.parse::<u32>()?;
        let action = std::env::var("AGENTLINK_OWNED_DOCUMENT_ACTION")?;
        let w = candidates()
            .await
            .map_err(std::io::Error::other)?
            .into_iter()
            .find(|w| w.pid == pid && native_document_scope(&w.app))
            .ok_or("exact signed disposable document unavailable")?;
        let (tx, rx) = watch::channel(false);
        let provider = Provider::new(w, tx, rx, None);
        let (_source, cancel) = watch::channel(false);
        let session = SessionId::new();
        let peer = DeviceId::new();
        let expiry = Utc::now() + chrono::Duration::seconds(50);
        let snapshot = provider
            .perform_approved(
                session,
                peer,
                RequestId::new(),
                &ComputerOperation::Inspect,
                expiry,
                cancel.clone(),
            )
            .await?;
        let invalid = snapshot.controls.iter().any(|c| {
            c.role != ComputerControlRole::Observation
                && !c.name.starts_with("expand-section-")
                && !c.name.starts_with("select-tab-")
                && c.name != "empty-document"
                && super::super::document_buttons::named(&c.name).is_none()
        });
        if invalid {
            return Err("unexpected reference".into());
        }
        let op = match action.as_str() {
            "tab" | "expand" => {
                let prefix = if action == "tab" {
                    "select-tab-"
                } else {
                    "expand-section-"
                };
                let control = snapshot
                    .controls
                    .iter()
                    .find(|c| c.role == ComputerControlRole::Button && c.name.starts_with(prefix))
                    .ok_or("no eligible unselected tab / collapsed button in the signed fixture")?;
                ComputerOperation::Press {
                    control_id: control.control_id,
                }
            }
            "fill" => ComputerOperation::Fill {
                control_id: snapshot
                    .controls
                    .iter()
                    .find(|c| {
                        c.role == ComputerControlRole::TextField && c.name == "empty-document"
                    })
                    .ok_or("document cannot prove empty writable ValuePattern/TextPattern")?
                    .control_id,
                text: "AgentLink fixture 你好".into(),
            },
            name if super::super::document_buttons::named(name).is_some() => {
                ComputerOperation::Press {
                    control_id: snapshot
                        .controls
                        .iter()
                        .find(|c| c.role == ComputerControlRole::Button && c.name == name)
                        .ok_or("exact document reading button unavailable in fixture")?
                        .control_id,
                }
            }
            _ => return Err("unsupported fixture action".into()),
        };
        assert!(provider
            .approval_subject(session, DeviceId::new(), &op)
            .is_err());
        provider.approval_subject(session, peer, &op)?;
        let receipt = provider
            .perform_approved(session, peer, RequestId::new(), &op, expiry, cancel)
            .await?;
        assert!(receipt.performed && receipt.controls.is_empty());
        assert!(provider.approval_subject(session, peer, &op).is_err());
        provider.stop().await?;
        assert!(provider
            .approval_subject(session, peer, &ComputerOperation::Inspect)
            .is_err());
        Ok(())
    }

    /// Called only by the explicit disposable desktop smoke. No scanned app is
    /// chosen on the controller's behalf: we require the exact new Notepad PID.
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[tokio::test]
    #[ignore = "requires isolated interactive Windows desktop; scripts/windows-selected-window-smoke.ps1"]
    async fn real_owned_blank_note() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let pid = std::env::var("AGENTLINK_FIXTURE_NOTEPAD_PID")?.parse::<u32>()?;
        let w = candidates()
            .await
            .map_err(std::io::Error::other)?
            .into_iter()
            .find(|w| w.pid == pid && w.app == "win.notepad")
            .ok_or("exact signed fixture not available")?;
        let (tx, rx) = watch::channel(false);
        let optional_official = std::env::var_os("AGENTLINK_CUA_WIN_PLUGIN_DIR").map(PathBuf::from);
        if let Some(dir) = &optional_official {
            agentlink_storage::verify_private_directory(dir)?;
        }
        let provider = Provider::new(w, tx, rx, optional_official);
        let (_ct, cancel) = watch::channel(false);
        let s = SessionId::new();
        let p = DeviceId::new();
        let expires = Utc::now() + chrono::Duration::seconds(25);
        let result = provider
            .perform_approved(
                s,
                p,
                RequestId::new(),
                &ComputerOperation::Inspect,
                expires,
                cancel.clone(),
            )
            .await?;
        let field = result
            .controls
            .iter()
            .find(|c| c.role == ComputerControlRole::TextField && c.name == "empty-note")
            .ok_or("verified empty UIA ValuePattern unavailable; no keyboard fallback")?
            .control_id;
        let op = ComputerOperation::Fill {
            control_id: field,
            text: "AgentLink native fixture 你好".into(),
        };
        assert!(provider.approval_subject(s, DeviceId::new(), &op).is_err());
        let receipt = provider
            .perform_approved(s, p, RequestId::new(), &op, expires, cancel)
            .await?;
        assert!(receipt.performed && receipt.controls.is_empty());
        assert!(provider.approval_subject(s, p, &op).is_err());
        provider.stop().await?;
        assert!(provider
            .approval_subject(s, p, &ComputerOperation::Inspect)
            .is_err());
        Ok(())
    }
}
