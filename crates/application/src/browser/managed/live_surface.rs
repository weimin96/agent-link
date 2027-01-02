//! Separate private origin-routed browser. This is a Chrome sandbox and
//! proxy-based browser boundary, not an additional operating-system sandbox.
use super::{unavailable, unknown, ClosePhase, ManagedFormDriver, Run};
use crate::browser::{
    origin_proxy::OriginProxy, reader::clean_text, LiveBrowserSurface, LiveSnapshot,
};
use crate::resource_lifecycle::IdleLease;
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::{
    BrowserControl, BrowserControlRole, BrowserNavigationRequest, BrowserOperation,
};
use async_trait::async_trait;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, Mutex};

struct State {
    launched: bool,
    view: Option<View>,
    closed: bool,
}
struct View {
    page: String,
    refs: BTreeMap<String, RawControl>,
    controls: BTreeMap<RequestId, String>,
    created: Instant,
}
#[derive(Clone, PartialEq, Eq)]
struct RawControl {
    role: BrowserControlRole,
    label: String,
}
pub(super) struct Surface {
    run: Run,
    proxy: Mutex<OriginProxy>,
    lease: watch::Receiver<u64>,
    state: Mutex<State>,
    closed: AtomicBool,
    idle: watch::Receiver<Option<IdleLease>>,
    origin: reqwest::Url,
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "browser credential or navigation boundary refused",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "browser view reference is stale, unknown or changed",
    )
}
fn sensitive(s: &str) -> bool {
    let s = s.to_lowercase();
    [
        "password",
        "passwd",
        "passcode",
        "credential",
        "secret",
        "api-key",
        "apikey",
        "api_key",
        "access-token",
        "access_token",
        "otp",
        "2fa",
        "mfa",
        "one-time",
        "credit-card",
        "credit card",
        "card-number",
        "card_number",
        "signin",
        "sign-in",
        "login",
        "oauth",
        "authenticate",
        "authorization",
        "verify identity",
        "验证码",
        "密码",
        "密钥",
        "令牌",
        "登录",
        "银行卡",
        "认证",
    ]
    .iter()
    .any(|p| s.contains(p))
}
fn parsed(url: &str) -> Result<reqwest::Url, DomainError> {
    reqwest::Url::parse(url).map_err(|_| denied())
}
fn display_url(u: &reqwest::Url) -> Result<String, DomainError> {
    let mut url = u.clone();
    url.set_query(None);
    url.set_fragment(None);
    let s = url.to_string();
    BrowserNavigationRequest { url: s.clone() }
        .validate()
        .map_err(|_| denied())?;
    Ok(s)
}
fn parse_refs(value: &Value) -> Result<BTreeMap<String, RawControl>, DomainError> {
    let refs = value["refs"].as_object().ok_or_else(unknown)?;
    if refs.len() > 256 {
        return Err(unknown());
    }
    let mut result = BTreeMap::new();
    for (id, node) in refs {
        let role = match node["role"].as_str() {
            Some("textbox" | "searchbox") => BrowserControlRole::Textbox,
            Some("button") => BrowserControlRole::Button,
            Some("link") => BrowserControlRole::Link,
            _ => continue,
        };
        let Some(n) = id.strip_prefix('e') else {
            continue;
        };
        if n.is_empty() || n.len() > 5 || !n.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(label) = node["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !sensitive(s))
        else {
            continue;
        };
        // Snapshot labels are untrusted. Never expose an unbounded value or
        // control characters, and withhold labels that would be changed by
        // redaction rather than approving misleading text.
        let label_clean = clean_text(label, 128);
        if label_clean != label.trim() || label_clean.is_empty() || label_clean.len() > 128 {
            continue;
        }
        result.insert(
            format!("@{id}"),
            RawControl {
                role,
                label: label_clean,
            },
        );
    }
    Ok(result)
}
impl Surface {
    pub(super) async fn new(
        driver: &ManagedFormDriver,
        request: &BrowserNavigationRequest,
    ) -> Result<Arc<Self>, DomainError> {
        if !matches!(driver.lease.has_changed(), Ok(false)) {
            return Err(unavailable());
        }
        let origin = parsed(&request.url)?;
        if sensitive(origin.path()) {
            return Err(denied());
        }
        let proxy = OriginProxy::bind_live(request).await?;
        let (root, work, runtime) = driver.own_runtime().await?;
        let host = origin.host_str().ok_or_else(denied)?.to_owned();
        let run = Run {
            inner: Arc::new(super::RunInner {
                bin: runtime,
                chrome: driver.chrome.clone(),
                _root: root,
                work,
                url: request.url.clone(),
                challenge: String::new(),
                proxy: format!("http://{}", proxy.address()),
                server: std::sync::Mutex::new(None),
                cleanup: Mutex::new(ClosePhase::Open),
                allowed_host: host,
                idle: "300000",
                launched: AtomicBool::new(false),
            }),
        };
        Ok(Self::supervise(run, proxy, driver.lease.clone(), origin))
    }

    pub(super) fn supervise(
        run: Run,
        proxy: OriginProxy,
        mut lease: watch::Receiver<u64>,
        origin: reqwest::Url,
    ) -> Arc<Self> {
        let mut retired = proxy.observe_idle();
        let surface = Arc::new(Self {
            run,
            proxy: Mutex::new(proxy),
            lease: lease.clone(),
            state: Mutex::new(State {
                launched: false,
                view: None,
                closed: false,
            }),
            closed: AtomicBool::new(false),
            idle: retired.clone(),
            origin,
        });
        let weak = Arc::downgrade(&surface);
        tokio::spawn(async move {
            tokio::select! {
                _ = lease.changed() => {},
                _ = retired.wait_for(Option::is_none) => {},
            }
            if let Some(s) = weak.upgrade() {
                let _ = s.close().await;
            }
        });
        surface
    }
    async fn renew(&self) -> Result<(), DomainError> {
        let proxy = self.proxy.lock().await;
        if !self.available() {
            return Err(unavailable());
        }
        proxy.renew_live()
    }
    async fn cmd(&self, args: &[&str]) -> Result<Value, DomainError> {
        // Navigation also uses 'open'; only start(), not a subsequent visit,
        // may launch the private browser when there is no owned PID file.
        if !self.run.pid_file().exists() {
            return Err(unknown());
        }
        self.invoke(args).await
    }
    async fn invoke(&self, args: &[&str]) -> Result<Value, DomainError> {
        if !self.available() {
            return Err(unavailable());
        }
        let mut lease = self.lease.clone();
        let mut idle = self.idle.clone();
        tokio::select! {biased;
            _=lease.changed()=>Err(unavailable()),
            _=idle.wait_for(Option::is_none)=>Err(unknown()),
            v=self.run.cmd(args)=>v
        }
    }
    async fn page(&self) -> Result<(String, String), DomainError> {
        let v = self.cmd(&["get", "url"]).await?;
        let raw = v["url"].as_str().ok_or_else(unknown)?;
        let page = parsed(raw)?;
        if page.origin() != self.origin.origin()
            || !page.username().is_empty()
            || page.password().is_some()
            || sensitive(page.path())
        {
            return Err(denied());
        }
        // Internal, immutable host script, NOT an evaluate tool for the caller.
        // Refuse pages carrying recognized credential/identity controls or
        // frames. User content stays local until the separate disclosure.
        let guard=self.cmd(&["eval",r#"(()=>{const s='input[type=password],input[type=file],input[autocomplete*=password i],input[autocomplete=one-time-code i],input[autocomplete^=cc- i],input[autocomplete=webauthn i],iframe,object,embed';return !document.querySelector(s)})()"#]).await?;
        if guard["result"] != true {
            return Err(denied());
        }
        Ok((raw.to_owned(), display_url(&page)?))
    }
    async fn attr(&self, id: &str, name: &str) -> Result<Option<String>, DomainError> {
        let v = self.cmd(&["get", "attr", id, name]).await?;
        match &v["value"] {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            _ => Err(unknown()),
        }
    }
    async fn safe_target(&self, id: &str, c: &RawControl) -> Result<bool, DomainError> {
        // The role reported by Chrome alone is insufficient. Inspect live
        // attributes and never fill passwords, files, identity fields, or
        // activation of links to unapproved origins.
        if self.cmd(&["is", "visible", id]).await?["visible"] != true
            || self.cmd(&["is", "enabled", id]).await?["enabled"] != true
        {
            return Ok(false);
        }
        for field in ["name", "id", "autocomplete", "aria-label", "placeholder"] {
            if self.attr(id, field).await?.is_some_and(|v| sensitive(&v)) {
                return Ok(false);
            }
        }
        match c.role {
            BrowserControlRole::Textbox => {
                let ty = self.attr(id, "type").await?;
                if !matches!(ty.as_deref(), None | Some("text" | "search")) {
                    return Ok(false);
                }
                let ac = self.attr(id, "autocomplete").await?;
                Ok(ac.is_none_or(|s| s == "off"))
            }
            BrowserControlRole::Link => {
                let Some(href) = self.attr(id, "href").await? else {
                    return Ok(false);
                };
                if self.attr(id, "target").await?.is_some_and(|s| s != "_self")
                    || self.attr(id, "download").await?.is_some()
                {
                    return Ok(false);
                }
                let page = self.cmd(&["get", "url"]).await?;
                let u = parsed(page["url"].as_str().ok_or_else(unknown)?)?
                    .join(&href)
                    .map_err(|_| denied())?;
                Ok(u.origin() == self.origin.origin()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && !sensitive(u.path()))
            }
            BrowserControlRole::Button => Ok(true),
        }
    }
    async fn start(&self, state: &mut State) -> Result<(), DomainError> {
        if state.closed || !self.available() {
            return Err(unavailable());
        }
        if !state.launched {
            // Record intent before calling open so cancelled or partially
            // launched processes are also subject to ownership cleanup.
            state.launched = true;
            let page = self.invoke(&["open", &self.run.url]).await?;
            if page["url"] != self.run.url
                || page["lifecycle"]["effectiveLaunch"]["browserLaunched"] != true
                || page["lifecycle"]["reused"] != false
            {
                return Err(unknown());
            }
        }
        Ok(())
    }
}
#[async_trait]
impl LiveBrowserSurface for Surface {
    fn available(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self
                .idle
                .borrow()
                .is_some_and(|idle| idle.is_live(Instant::now()))
            && matches!(self.lease.has_changed(), Ok(false))
    }
    async fn inspect(&self) -> Result<LiveSnapshot, DomainError> {
        let mut state = self.state.lock().await;
        state.view = None;
        self.renew().await?;
        self.start(&mut state).await?;
        let (page, url) = self.page().await?;
        let snapshot = self.cmd(&["snapshot", "-i"]).await?;
        let refs = parse_refs(&snapshot)?;
        // Preserve ref generation across the second approval, return only
        // opaque IDs (not Agent Browser refs). Duplicate names are withheld.
        let mut names = BTreeSet::new();
        let mut ambiguous = BTreeSet::new();
        for c in refs.values() {
            if !names.insert(c.label.clone()) {
                ambiguous.insert(c.label.clone());
            }
        }
        let mut controls = vec![];
        let mut handles = BTreeMap::new();
        for (id, c) in &refs {
            if controls.len() >= 32 {
                break;
            }
            if ambiguous.contains(&c.label) {
                continue;
            }
            if c.role == BrowserControlRole::Link {
                let Some(href) = self.attr(id, "href").await? else {
                    continue;
                };
                if parsed(&page)?.join(&href).ok().is_none_or(|u| {
                    u.origin() != self.origin.origin()
                        || !u.username().is_empty()
                        || u.password().is_some()
                        || sensitive(u.path())
                }) {
                    continue;
                }
            }
            if c.role == BrowserControlRole::Textbox {
                if !matches!(
                    self.attr(id, "type").await?.as_deref(),
                    None | Some("text" | "search")
                ) {
                    continue;
                }
                if self
                    .attr(id, "autocomplete")
                    .await?
                    .is_some_and(|s| s != "off")
                {
                    continue;
                }
            }

            // Avoid an expensive attribute round-trip for every control.
            // Exact live attribute/security probes are repeated before action.
            let public = RequestId::new();
            handles.insert(public, id.clone());
            controls.push(BrowserControl {
                control_id: public,
                role: c.role,
                label: c.label.clone(),
            });
        }
        let text = self
            .cmd(&[
                "eval",
                r#"(()=>document.body?.innerText?.slice(0,4000)||'')()"#,
            ])
            .await?;
        let text = clean_text(text["result"].as_str().ok_or_else(unknown)?, 1200);
        let text = text
            .chars()
            .scan(0, |bytes, c| {
                *bytes += c.len_utf8();
                (*bytes <= 2400).then_some(c)
            })
            .collect::<String>();
        if self.page().await?.0 != page {
            return Err(conflict());
        }
        state.view = Some(View {
            page: page.clone(),
            refs,
            controls: handles,
            created: Instant::now(),
        });
        Ok(LiveSnapshot {
            source_url: url,
            local_url: page.clone(),
            text,
            controls,
        })
    }
    async fn open_initial(&self) -> Result<(), DomainError> {
        let mut state=self.state.lock().await;
        self.start(&mut state).await?;
        self.renew().await?;
        if self.page().await?.0 != self.run.url { return Err(unknown()); }
        Ok(())
    }
    async fn perform(&self, op: &BrowserOperation) -> Result<(), DomainError> {
        let mut state = self.state.lock().await;
        if state.closed || !state.launched || !self.available() {
            return Err(unavailable());
        }
        let prior = state.view.take();
        self.renew().await?;
        let (page, _) = self.page().await?;
        match op {
            BrowserOperation::Navigate { url } => {
                if parsed(url)?.origin() != self.origin.origin() || sensitive(parsed(url)?.path()) {
                    return Err(denied());
                }
                self.cmd(&["open", url]).await?;
                if self.page().await?.0 != *url {
                    return Err(unknown());
                }
            }
            BrowserOperation::Fill { control_id, .. } | BrowserOperation::Click { control_id } => {
                let prior = prior.ok_or_else(conflict)?;
                if prior.page != page || prior.created.elapsed() > Duration::from_secs(90) {
                    return Err(conflict());
                }
                let current = parse_refs(&self.cmd(&["snapshot", "-i"]).await?)?;
                if current != prior.refs {
                    return Err(conflict());
                }
                let id = prior.controls.get(control_id).ok_or_else(conflict)?;
                let c = current.get(id).ok_or_else(conflict)?;
                if !self.safe_target(id, c).await? {
                    return Err(denied());
                }
                if self.page().await?.0 != page {
                    return Err(conflict());
                }
                match op {
                    BrowserOperation::Fill { text, .. }
                        if c.role == BrowserControlRole::Textbox =>
                    {
                        if sensitive(text)
                            || agentlink_runtime::redact_sensitive_output(text) != *text
                        {
                            return Err(denied());
                        }
                        self.cmd(&["fill", id, text]).await?;
                        let result = self.cmd(&["get", "value", id]).await?;
                        if result["value"] != *text || self.page().await?.0 != page {
                            return Err(unknown());
                        }
                    }
                    BrowserOperation::Click { .. } if c.role != BrowserControlRole::Textbox => {
                        self.cmd(&["click", id]).await?;
                        // Agent Browser confirmed the action; inspect is the
                        // subsequent separate owner-reviewed effect/readback.
                        self.page().await?;
                    }
                    _ => return Err(conflict()),
                }
            }
            _ => return Err(conflict()),
        }
        Ok(())
    }
    async fn close(&self) -> Result<(), DomainError> {
        self.closed.store(true, Ordering::Release);
        let mut s = self.state.lock().await;
        if s.closed {
            return Ok(());
        }
        s.view = None;
        // Never skip closing the browser/Chrome just because origin proxy close
        // failed; attempt both and surface the first failure afterwards.
        let proxy_result = self.proxy.lock().await.close().await.inspect_err(|_| {
            eprintln!("AGENTLINK_BROWSER stage=ORIGIN_PROXY_CLOSE_UNCONFIRMED");
        });
        let run_result = self.run.close_owned(s.launched).await;
        proxy_result?;
        run_result?;
        s.closed = true;
        Ok(())
    }
}
