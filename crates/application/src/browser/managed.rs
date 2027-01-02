//! Pinned Agent Browser adapter for the owner-approved private self-check and
//! live browser surface. Approved navigation and ordinary input are bounded;
//! no caller-supplied raw selector, script or launch option. The live mode uses
//! native Chromium sandbox plus origin routing, not an additional OS sandbox.
mod controls;
mod live_surface;
use super::ScopedBrowserNavigator;
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::BrowserNavigationRequest;
use async_trait::async_trait;
use controls::{Observed, Role, View};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::Command,
    sync::{watch, Mutex},
    task::JoinHandle,
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const DRIVER_SHA: &str = "2d066f18d715ef7e89eb5bd4026cd2a266e9532c9e1dcd07fe018bdf87183fc7";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const DRIVER_SIZE: u64 = 22_435_504;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const CHROME: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
];
#[cfg(all(windows, target_arch = "x86_64"))]
const DRIVER_SHA: &str = "a90d64f8b010b0fcba570b4835ccbf8e5b6ca3b0ac9bc325ecb03fa96b19fa29";
#[cfg(all(windows, target_arch = "x86_64"))]
const DRIVER_SIZE: u64 = 25_354_752;
/// Also used by plugin enable to refuse enabling without any installed browser.
pub fn browser_available() -> bool {
    browser_candidate().is_some()
}
fn browser_candidate() -> Option<PathBuf> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        CHROME.iter().map(PathBuf::from).find(|path| path.is_file())
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let mut candidates = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            let Some(base) = std::env::var_os(key) else {
                continue;
            };
            let base = PathBuf::from(base);
            candidates.push(base.join("Google/Chrome/Application/chrome.exe"));
            candidates.push(base.join("Microsoft/Edge/Application/msedge.exe"));
        }
        candidates.push(PathBuf::from(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ));
        candidates.into_iter().find(|path| path.is_file())
    }
}
const ORIGIN: &str = "http://agentlink-check.invalid";
// The page changes its actionable control after a real input event. Names
// vary per run; neither selectors nor provider refs are accepted from callers.
const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>AgentLink</title><label>Query __NONCE__<input type=text maxlength=48 autocomplete=off></label><button type=button>Preview __NONCE__</button><output id="result"></output><script nonce="__NONCE__">const box=document.querySelector('input'),button=document.querySelector('button'); box.addEventListener('input',()=>{button.textContent='Apply __NONCE__'});button.addEventListener('click',()=>{document.querySelector('output').textContent='checked:'+box.value});</script>"#;
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "managed browser result or cleanup unconfirmed",
    )
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "managed browser not available or plugin disabled",
    )
}
/// An immutable, independently verified executable. A disable signal invalidates
/// this lease permanently, even if the user subsequently re-enables the plugin.
pub struct ManagedFormDriver {
    bin: PathBuf,
    chrome: PathBuf,
    lease: watch::Receiver<u64>,
    state: Mutex<Option<Arc<Run>>>,
}
/// Read only the compiled-in exact artifact and bound the read even if the
/// file changes between metadata lookup and opening. The verified bytes, not
/// a mutable installation path, become the private runtime for one surface.
fn verified_driver_bytes(bin: &Path) -> Result<Vec<u8>, DomainError> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(bin).map_err(|_| unavailable())?;
    if !bin.is_absolute() || !meta.file_type().is_file() || meta.len() != DRIVER_SIZE {
        return Err(unavailable());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(bin).map_err(|_| unavailable())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let opened = file.metadata().map_err(|_| unavailable())?;
        if !opened.is_file()
            || opened.nlink() != 1
            || opened.permissions().mode() & 0o022 != 0
            || opened.dev() != meta.dev()
            || opened.ino() != meta.ino()
        {
            return Err(unavailable());
        }
    }
    #[cfg(windows)]
    agentlink_storage::verify_private_file(&file).map_err(|_| unavailable())?;
    let mut raw = Vec::with_capacity(usize::try_from(DRIVER_SIZE).map_err(|_| unavailable())?);
    file.take(DRIVER_SIZE + 1)
        .read_to_end(&mut raw)
        .map_err(|_| unavailable())?;
    if raw.len() as u64 != DRIVER_SIZE || hex::encode(Sha256::digest(&raw)) != DRIVER_SHA {
        return Err(unavailable());
    }
    Ok(raw)
}

impl ManagedFormDriver {
    pub async fn new(bin: PathBuf, lease: watch::Receiver<u64>) -> Result<Self, DomainError> {
        let trusted = tokio::task::spawn_blocking(move || {
            verified_driver_bytes(&bin)?;
            Ok::<_, DomainError>(bin)
        })
        .await
        .map_err(|_| unavailable())??;
        let chrome = browser_candidate().ok_or_else(unavailable)?;
        Ok(Self {
            bin: trusted,
            chrome,
            lease,
            state: Mutex::new(None),
        })
    }

    /// A disable, update or uninstall can retire the installation while the
    /// old browser is still closing. Create one owner-private, pinned runtime
    /// in this surface's disposable root before any launch, so all calls and
    /// cleanup continue to use exactly those verified bytes. Never consult
    /// PATH or the managed installation again for an already opened surface.
    async fn own_runtime(&self) -> Result<(tempfile::TempDir, PathBuf, PathBuf), DomainError> {
        let source = self.bin.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Write as _;
            let raw = verified_driver_bytes(&source)?;
            // The temporary root stays with the blocking writer until the
            // executable handle is closed, even if the async caller is
            // revoked mid-copy (Windows must not remove an open file).
            let (root, work) = private_work().map_err(|_| unavailable())?;
            let dest = work.join(if cfg!(windows) {
                "agent-browser-win32-x64.exe"
            } else {
                "agent-browser"
            });
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o700);
            }
            let mut exe = opts.open(&dest).map_err(|_| unavailable())?;
            agentlink_storage::verify_private_file(&exe).map_err(|_| unavailable())?;
            exe.write_all(&raw).map_err(|_| unavailable())?;
            exe.sync_all().map_err(|_| unavailable())?;
            drop(exe);
            Ok((root, work, dest))
        })
        .await
        .map_err(|_| unavailable())?
    }
    async fn start(&self) -> Result<Arc<Run>, DomainError> {
        let mut slot = self.state.lock().await;
        if slot.is_some() || !matches!(self.lease.has_changed(), Ok(false)) {
            return Err(unavailable());
        }
        let (root, work, runtime) = self.own_runtime().await?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|_| unavailable())?;
        let proxy = format!(
            "http://{}",
            listener.local_addr().map_err(|_| unavailable())?
        );
        let nonce = RequestId::new().to_string();
        let url = format!("{ORIGIN}/{nonce}");
        let page = PAGE.replace("__NONCE__", &nonce);
        let first = format!("GET {url} HTTP/1.1");
        let challenge = nonce.clone();
        let srv = tokio::spawn(async move {
            // This endpoint is NEVER a forward proxy. Only our one document is
            // served. Missing/foreign authorities, CONNECT and any other path
            // cannot trigger DNS, TCP, disk access or dynamic content.
            while let Ok((mut stream, _)) = listener.accept().await {
                let _=tokio::time::timeout(Duration::from_millis(300),async {
                    let mut buf=Vec::new();
                    while buf.len()<4096&&!buf.windows(4).any(|x|x==b"\r\n\r\n"){
                        let mut chunk=[0u8;512]; let n=stream.read(&mut chunk).await?;if n==0{break}buf.extend_from_slice(&chunk[..n]);
                    }
                    if buf.starts_with(format!("{first}\r\n").as_bytes()) {
                        let hdr=format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; script-src 'nonce-{nonce}'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",page.len());
                        stream.write_all(hdr.as_bytes()).await?;stream.write_all(page.as_bytes()).await?;
                    }else {stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;}
                    stream.shutdown().await
                }).await;
            }
        });
        let run = Arc::new(Run {
            inner: Arc::new(RunInner {
                bin: runtime,
                chrome: self.chrome.clone(),
                _root: root,
                work,
                challenge,
                url,
                proxy,
                server: std::sync::Mutex::new(Some(srv)),
                cleanup: Mutex::new(ClosePhase::Open),
                allowed_host: "agentlink-check.invalid".into(),
                idle: "12000",
                launched: AtomicBool::new(false),
            }),
        });
        *slot = Some(run.clone());
        Ok(run)
    }
}
fn private_work() -> std::io::Result<(tempfile::TempDir, PathBuf)> {
    #[cfg(unix)]
    let root = tempfile::Builder::new()
        .prefix("db-web-")
        .tempdir_in("/tmp")?;
    #[cfg(windows)]
    let root = tempfile::Builder::new().prefix("db-web-").tempdir()?;
    #[cfg(unix)]
    let work = root.path().to_path_buf();
    #[cfg(windows)]
    let work = agentlink_storage::ensure_private_directory(&root.path().join("surface"))
        .map_err(|_| std::io::Error::other("private browser directory unavailable"))?;
    for sub in [
        "home", "tmp", "cache", "data", "state", "run", "socket", "local",
    ] {
        std::fs::create_dir(work.join(sub))?;
    }
    Ok((root, work))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClosePhase {
    Open,
    ProviderConfirmed,
    Released,
}
struct Run {
    inner: Arc<RunInner>,
}
struct RunInner {
    bin: PathBuf,
    chrome: PathBuf,
    _root: tempfile::TempDir,
    work: PathBuf,
    url: String,
    challenge: String,
    proxy: String,
    server: std::sync::Mutex<Option<JoinHandle<()>>>,
    cleanup: Mutex<ClosePhase>,
    allowed_host: String,
    idle: &'static str,
    launched: AtomicBool,
}
impl std::ops::Deref for Run {
    type Target = RunInner;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if let Ok(mut server) = self.inner.server.lock() {
            if let Some(handle) = server.take() {
                handle.abort();
            }
        }
        let released = self
            .inner
            .cleanup
            .try_lock()
            .map(|phase| *phase == ClosePhase::Released)
            .unwrap_or(false);
        if released {
            return;
        }
        // A task abort or dropped SessionBrowser can drop the last Surface/Run
        // before its async close runs. Spawn one bounded idempotent retry on the
        // live runtime; explicit close() remains the primary deterministic path.
        let inner = self.inner.clone();
        let launched = inner.launched.load(Ordering::Acquire);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if inner.close_owned(launched).await.is_err() {
                    eprintln!("AGENTLINK_BROWSER stage=DROP_CLOSE_UNCONFIRMED");
                }
            });
        }
    }
}
impl RunInner {
    fn pid_file(&self) -> PathBuf {
        self.work.join("socket/namespaces/owned/run/one.pid")
    }
    /// Agent Browser can confirm its close command before the Windows daemon
    /// has released the copied executable and private profile file handles.
    /// Acknowledge closure only after both the scoped provider receipt and
    /// complete local deletion. Retry filesystem observation/removal, not a
    /// confirmed provider command; never unlink its pid file to fake closure.
    async fn close_owned(&self, launched: bool) -> Result<(), DomainError> {
        let mut phase = self.cleanup.lock().await;
        if *phase == ClosePhase::Released {
            return Ok(());
        }
        if *phase == ClosePhase::Open {
            if let Ok(mut server) = self.server.lock() {
                if let Some(handle) = server.take() {
                    handle.abort();
                }
            }
            if launched {
                let result = self.cmd(&["close"]).await.inspect_err(|_| {
                    eprintln!("AGENTLINK_BROWSER stage=PROVIDER_CLOSE_UNCONFIRMED");
                })?;
                if result["closed"] != true {
                    eprintln!("AGENTLINK_BROWSER stage=PROVIDER_CLOSE_UNCONFIRMED");
                    return Err(unknown());
                }
            }
            *phase = ClosePhase::ProviderConfirmed;
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(3);
        let pid = self.pid_file();
        loop {
            match tokio::fs::try_exists(&pid).await {
                Ok(false) => break,
                Ok(true) if tokio::time::Instant::now() < until => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                _ => {
                    eprintln!("AGENTLINK_BROWSER stage=OWNED_PID_FILE_UNCONFIRMED");
                    return Err(unknown());
                }
            }
        }
        loop {
            match tokio::fs::remove_dir_all(self._root.path()).await {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !tokio::fs::try_exists(self._root.path())
                        .await
                        .map_err(|_| unknown())?
                    {
                        break;
                    }
                    // Nested file disappearance can race directory traversal.
                    if tokio::time::Instant::now() >= until {
                        return Err(unknown());
                    }
                }
                Err(e)
                    if tokio::time::Instant::now() < until
                        && (matches!(
                            e.kind(),
                            std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::DirectoryNotEmpty
                                | std::io::ErrorKind::WouldBlock
                        ) || cfg!(windows)
                            && matches!(e.raw_os_error(), Some(32 | 33 | 145))) => {}
                Err(e) => {
                    eprintln!(
                        "AGENTLINK_BROWSER stage=OWNED_PROFILE_CLEANUP_UNCONFIRMED os_code={:?}",
                        e.raw_os_error()
                    );
                    return Err(unknown());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        *phase = ClosePhase::Released;
        eprintln!("AGENTLINK_BROWSER stage=PRIVATE_RUNTIME_RELEASED");
        Ok(())
    }
    async fn cmd(&self, args: &[&str]) -> Result<Value, DomainError> {
        if args.first().is_some_and(|arg| *arg == "open") {
            self.launched.store(true, Ordering::Release);
        }
        let r = self.work.as_path();
        let mut cmd = Command::new(&self.bin);
        cmd.env_clear();
        #[cfg(unix)]
        {
            cmd.env("PATH", "/usr/bin:/bin")
                .env("HOME", r.join("home"))
                .env("TMPDIR", r.join("tmp"))
                .env("XDG_CACHE_HOME", r.join("cache"))
                .env("XDG_DATA_HOME", r.join("data"))
                .env("XDG_STATE_HOME", r.join("state"))
                .env("XDG_RUNTIME_DIR", r.join("run"));
        }
        #[cfg(windows)]
        {
            let system_root = std::env::var_os("SystemRoot")
                .filter(|value| Path::new(value).is_absolute())
                .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
            cmd.env("SystemRoot", system_root)
                .env("HOME", r.join("home"))
                .env("APPDATA", r.join("home"))
                .env("LOCALAPPDATA", r.join("local"))
                .env("TEMP", r.join("tmp"))
                .env("TMP", r.join("tmp"))
                // Loopback CDP and the local fixture proxy must bypass any
                // host system proxy. USERPROFILE stays unset: Chrome 159 stalls
                // when it is redirected to a non-standard temporary root.
                .env("NO_PROXY", "127.0.0.1,localhost");
            cmd.creation_flags(0x0800_0000);
        }
        cmd.env("AGENT_BROWSER_SOCKET_DIR", r.join("socket"))
            // Pages can initiate downloads themselves. Keep any such files
            // inside the same private temporary surface, never the owner Downloads.
            .env("AGENT_BROWSER_DOWNLOAD_PATH", r.join("tmp"))
            .env("AGENT_BROWSER_IDLE_TIMEOUT_MS", self.idle)
            .env("AGENT_BROWSER_MAX_SESSIONS", "1")
            .current_dir(r)
            .args([
                "--namespace",
                "owned",
                "--session",
                "one",
                "--executable-path",
            ])
            .arg(&self.chrome)
            .args([
                "--args",
                "--use-mock-keychain,--proxy-bypass-list=<-loopback>,--disable-quic,--disable-http2,--disable-background-networking,--disable-dns-prefetch,--disable-extensions,--disable-sync,--auth-schemes=basic,--webrtc-ip-handling-policy=disable_non_proxied_udp",
                "--allowed-domains",
                &self.allowed_host,
                "--proxy",
                &self.proxy,
                "--json",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|_| unknown())?;
        let mut bytes = Vec::new();
        let op = async {
            child
                .stdout
                .take()
                .ok_or_else(unknown)?
                .take(16_385)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| unknown())?;
            if bytes.len() > 16_384 || !child.wait().await.map_err(|_| unknown())?.success() {
                return Err(unknown());
            }
            let v: Value = serde_json::from_slice(&bytes).map_err(|_| unknown())?;
            if v["success"] != true {
                return Err(unknown());
            }
            Ok(v["data"].clone())
        };
        tokio::time::timeout(Duration::from_secs(8), op)
            .await
            .map_err(|_| unknown())?
    }
    async fn observed(&self) -> Result<Observed, DomainError> {
        if self.cmd(&["get", "url"]).await?["url"] != self.url {
            return Err(unknown());
        }
        Observed::parse(&self.cmd(&["snapshot", "-i"]).await?)
    }
    async fn observe(&self) -> Result<View, DomainError> {
        Ok(self.observed().await?.issue(&self.url))
    }
    async fn resolve(&self, view: View, id: RequestId, role: Role) -> Result<String, DomainError> {
        view.resolve(&self.url, &self.observed().await?, id, role)
    }
    async fn check(&self) -> Result<(), DomainError> {
        let page = self.cmd(&["open", &self.url]).await?;
        if page["url"] != self.url
            || page["title"] != "AgentLink"
            || page["lifecycle"]["effectiveLaunch"]["browserLaunched"] != true
            || page["lifecycle"]["reused"] != false
        {
            return Err(unknown());
        }
        let field_name = format!("Query {}", self.challenge);
        let old_name = format!("Preview {}", self.challenge);
        let action_name = format!("Apply {}", self.challenge);
        let before = self.observe().await?;
        let field = before.control(Role::Field, &field_name)?;
        let old = self.observe().await?;
        let stale_button = old.control(Role::Button, &old_name)?;
        let field_ref = self.resolve(before, field, Role::Field).await?;
        let marker = RequestId::new().to_string();
        self.cmd(&["fill", &field_ref, &marker]).await?;
        let field = self.cmd(&["get", "value", &field_ref]).await?;
        if field["value"] != marker {
            return Err(unknown());
        }
        // Filling changed the actual JS application state. Prove the old
        // observed button is no longer actionable before acquiring a new ref.
        let updated = self.observed().await?;
        if old
            .resolve(&self.url, &updated, stale_button, Role::Button)
            .is_ok()
        {
            return Err(unknown());
        }
        let view = updated.issue(&self.url);
        let button = view.control(Role::Button, &action_name)?;
        let button_ref = self.resolve(view, button, Role::Button).await?;
        self.cmd(&["click", &button_ref]).await?;
        let observed = self.cmd(&["get", "text", "#result"]).await?;
        if observed["text"] != format!("checked:{marker}") {
            return Err(unknown());
        }
        let location = self.cmd(&["get", "url"]).await?;
        if location["url"] != self.url {
            return Err(unknown());
        }
        Ok(())
    }
}
#[async_trait]
impl ScopedBrowserNavigator for ManagedFormDriver {
    fn owner_scope_active(&self) -> bool {
        self.supports_form_check()
    }
    fn supports_live(&self) -> bool {
        self.supports_form_check()
    }
    async fn open_live(
        &self,
        request: &BrowserNavigationRequest,
    ) -> Result<Arc<dyn super::LiveBrowserSurface>, DomainError> {
        live_surface::Surface::new(self, request)
            .await
            .map(|s| s as Arc<dyn super::LiveBrowserSurface>)
    }
    fn supports_static_read(&self) -> bool {
        self.supports_form_check()
    }
    async fn read_static(&self, r: &BrowserNavigationRequest) -> Result<String, DomainError> {
        if !self.supports_static_read() {
            return Err(unavailable());
        }
        let mut lease = self.lease.clone();
        tokio::select! {biased;_=lease.changed()=>Err(unavailable()),result=super::reader::read(r)=>result}
    }
    async fn read_document(
        &self,
        address: &super::ApprovedDocumentAddress,
    ) -> Result<super::PublicDocument, DomainError> {
        if !self.supports_static_read() {
            return Err(unavailable());
        }
        let mut lease = self.lease.clone();
        tokio::select! { biased; _=lease.changed()=>Err(unavailable()),result=super::reader::document(address)=>result }
    }
    fn supports_navigation(&self) -> bool {
        false
    }
    fn supports_form_check(&self) -> bool {
        matches!(self.lease.has_changed(), Ok(false))
    }
    async fn navigate_exact(&self, _: &BrowserNavigationRequest) -> Result<(), DomainError> {
        Err(unavailable())
    }
    async fn check_form(&self) -> Result<(), DomainError> {
        let mut lease = self.lease.clone();
        if !matches!(lease.has_changed(), Ok(false)) {
            return Err(unavailable());
        }
        let run = self.start().await?;
        tokio::select! { biased; _=lease.changed()=>Err(unavailable()), result=run.check()=>result }
    }
    async fn close(&self) -> Result<(), DomainError> {
        let mut state = self.state.lock().await;
        let Some(run) = state.as_ref() else {
            return Ok(());
        };
        run.close_owned(true).await?;
        *state = None;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod run_lifecycle_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        run: Option<Run>,
        root_path: PathBuf,
        log_path: PathBuf,
        _outer: tempfile::TempDir,
    }

    fn make_fixture(launched: bool) -> Result<Fixture, DomainError> {
        let outer = tempfile::tempdir().map_err(|_| unavailable())?;
        let log_path = outer.path().join("calls.log");
        let (root, work) = private_work().map_err(|_| unavailable())?;
        let root_path = root.path().to_path_buf();
        let script = work.join("fake-agent-browser");
        let script_body = format!(
            "#!/bin/sh\npid=\"$AGENT_BROWSER_SOCKET_DIR/namespaces/owned/run/one.pid\"\nlast=\"\"\nfor arg in \"$@\"; do last=\"$arg\"; done\nprintf '%s\\n' \"$last\" >> \"{}\"\nif [ \"$last\" = \"close\" ]; then\n  rm -f \"$pid\"\n  printf '{{\"success\":true,\"data\":{{\"closed\":true}}}}\\n'\nelse\n  printf '{{\"success\":true,\"data\":{{}}}}\\n'\nfi\n",
            log_path.display()
        );
        std::fs::write(&script, script_body).map_err(|_| unavailable())?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| unavailable())?;
        if launched {
            let pid_file = work.join("socket/namespaces/owned/run/one.pid");
            if let Some(parent) = pid_file.parent() {
                std::fs::create_dir_all(parent).map_err(|_| unavailable())?;
            }
            std::fs::write(&pid_file, b"12345\n").map_err(|_| unavailable())?;
        }
        let run = Run {
            inner: Arc::new(RunInner {
                bin: script.clone(),
                chrome: script,
                _root: root,
                work,
                url: "http://127.0.0.1:1/nonce".into(),
                challenge: "fixture".into(),
                proxy: "http://127.0.0.1:1".into(),
                server: std::sync::Mutex::new(None),
                cleanup: Mutex::new(ClosePhase::Open),
                allowed_host: "agentlink-check.invalid".into(),
                idle: "12000",
                launched: AtomicBool::new(launched),
            }),
        };
        Ok(Fixture {
            run: Some(run),
            root_path,
            log_path,
            _outer: outer,
        })
    }

    async fn wait_removed(path: &Path) -> Result<(), DomainError> {
        tokio::time::timeout(Duration::from_secs(6), async {
            while tokio::fs::try_exists(path).await.unwrap_or(true) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| unknown())
    }

    #[tokio::test]
    async fn dropped_launched_run_closes_provider_and_removes_profile() -> Result<(), DomainError> {
        let mut fixture = make_fixture(true)?;
        drop(fixture.run.take());
        wait_removed(&fixture.root_path).await?;
        let log = std::fs::read_to_string(&fixture.log_path).map_err(|_| unavailable())?;
        assert_eq!(log.lines().collect::<Vec<_>>(), vec!["close"]);
        Ok(())
    }

    #[tokio::test]
    async fn revoked_surface_cannot_reuse_the_route_or_launch_its_browser(
    ) -> Result<(), DomainError> {
        use crate::browser::{origin_proxy::OriginProxy, LiveBrowserSurface};
        let mut fixture = make_fixture(false)?;
        let run = fixture.run.take().ok_or_else(unavailable)?;
        let request = BrowserNavigationRequest {
            url: run.url.clone(),
        };
        let proxy = OriginProxy::bind_live(&request).await?;
        let origin = reqwest::Url::parse(&request.url).map_err(|_| unavailable())?;
        let (grant, active) = watch::channel(0);
        let surface = live_surface::Surface::supervise(run, proxy, active, origin);
        assert!(surface.available());
        grant.send_replace(1);
        assert!(!surface.available());
        assert!(surface.inspect().await.is_err());
        wait_removed(&fixture.root_path).await?;
        surface.close().await?;
        assert!(
            !fixture.log_path.exists(),
            "revocation must never launch a provider"
        );
        Ok(())
    }

    #[tokio::test]
    async fn dropped_unlaunched_run_removes_profile_without_provider_close(
    ) -> Result<(), DomainError> {
        let mut fixture = make_fixture(false)?;
        drop(fixture.run.take());
        wait_removed(&fixture.root_path).await?;
        assert!(
            !fixture.log_path.exists(),
            "unlaunched run must not issue provider close"
        );
        Ok(())
    }

    #[tokio::test]
    async fn explicit_close_is_idempotent_and_drop_after_release_is_noop() -> Result<(), DomainError>
    {
        let mut fixture = make_fixture(true)?;
        let run = fixture.run.take().ok_or_else(unavailable)?;
        run.close_owned(true).await?;
        run.close_owned(true).await?;
        drop(run);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!fixture.root_path.exists());
        let log = std::fs::read_to_string(&fixture.log_path).map_err(|_| unavailable())?;
        assert_eq!(log.lines().collect::<Vec<_>>(), vec!["close"]);
        Ok(())
    }
}
