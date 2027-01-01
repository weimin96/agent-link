//! Real official CUA Windows route: a per-read, current-user, exact-window
//! bounded service plus its MCP client. Not a general purpose driver proxy.
use super::{vision, SelectedWindow};
use agentlink_application::computer::CuaFailure;
use serde_json::{json, Value};
type Result<T> = std::result::Result<T, &'static str>;
const BAD: &str = "CUA 匿名窗口回执不完整或与已批准窗口不符";
fn manifest(w: &SelectedWindow) -> Value {
    json!({"version":1,"mode":"bounded","expires_after":"20s","idle_timeout":"12s",
    "allow":{"tools":["get_window_state"]},"resources":{"desktop":{"windows":[{"pid":w.pid,"window_id":w.window_id}]}}})
}
fn args(w: &SelectedWindow) -> Value {
    json!({"pid":w.pid,"window_id":w.window_id,"include_accessibility_tree":true,"include_screenshot":false,"tree_format":"elements","max_depth":20,"max_elements":160,"timeout_ms":850,"verbose":false})
}
fn counts(w: &SelectedWindow, v: &Value) -> Result<Vec<String>> {
    if v["pid"].as_u64() != Some(w.pid.into())
        || v["window_id"].as_u64() != Some(w.window_id.into())
        || v["elements_complete"] != true
        || v["degraded"] == true
        || v["window_enabled"] == false
        || [
            "owned_windows",
            "screenshot",
            "capture_id",
            "image",
            "escalation",
        ]
        .iter()
        .any(|k| v.get(k).is_some())
    {
        return Err(BAD);
    }
    let es = v["elements"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 160)
        .ok_or(BAD)?;
    let mut buckets = [0u16; 4];
    for e in es {
        if e["is_password"] == true || e["pid"].as_u64().is_some_and(|p| p != u64::from(w.pid)) {
            return Err(BAD);
        }
        let role = e["role"].as_str().ok_or(BAD)?;
        if role == "Dialog"
            || role == "Password"
            || role == "Window" && e["depth"].as_u64() != Some(0)
        {
            return Err(BAD);
        }
        if role == "Edit" && e["is_password"] != false {
            return Err(BAD);
        }
        let i = match role {
            "Button" => 0,
            "Edit" | "Document" => 1,
            "TabItem" => 2,
            _ => 3,
        };
        buckets[i] += 1;
    }
    Ok(["buttons", "editors", "tabs", "other-controls"]
        .into_iter()
        .zip(buckets)
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("readonly-{k}-{n}"))
        .collect())
}
/// The pinned Windows press_key implementation returns this exact
/// successful PostMessage receipt even when it cannot verify the UI effect.
/// Its *advisory* escalation is not an operation or an authorization. Never
/// call it. All actual refused/partial/foreground/desktop cases still fail.
fn background_key_dispatch(out: &Value, tool: &str) -> bool {
    let v = &out["structuredContent"];
    tool == "press_key"
        && v.get("route").is_none()
        && out.get("isError").is_none_or(|e| e == false)
        && v["path"] == "key_events"
        && v["effect"] == "unverifiable"
        && v["verified"] == false
        && v["verify"] == "unreadable"
        && v.get("scope").is_none_or(|s| s == "window")
        && v.get("delivery_mode").is_none_or(|s| s == "background")
        && v["escalation"]["recommended"] == "foreground"
        && v["escalation"]["reason"].is_string()
        && v.get("code").is_none()
        && v.get("partial").is_none()
        && v.get("delivered_chars").is_none()
        && v["locked_input"] != true
}
/// Pinned Cua 0.87 projects legacy refusals to the closed public
/// ActionResult (cua-driver-core/src/action_record.rs: public_result).
/// The absence of an actual delivery is part of its refused invariant.
/// Advice/next_call are data only; they never authorize another operation.
fn normalized_refusal_code(v: &Value) -> Option<&str> {
    let fields = v.as_object()?;
    if !matches!(
        v["route"].as_str(),
        Some("accessibility" | "synthetic_events")
    ) || v["effect"] != "refused"
        || fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "effect" | "route" | "error" | "escalation" | "summary" | "hint" | "next_call"
            )
        })
        || ["summary", "hint"]
            .iter()
            .any(|key| v.get(key).is_some_and(|value| !value.is_string()))
    {
        return None;
    }
    if let Some(escalation) = v.get("escalation") {
        if escalation.as_object()?.len() != 2
            || !matches!(
                escalation["target"].as_str(),
                Some("pixel" | "foreground" | "page" | "session")
            )
            || !matches!(
                escalation["reason"].as_str(),
                Some(
                    "route_unavailable"
                        | "delivery_failed"
                        | "effect_unconfirmed"
                        | "suspected_noop"
                        | "permission_required"
                )
            )
        {
            return None;
        }
    }
    if let Some(next) = v.get("next_call") {
        if next.as_object()?.len() != 2
            || !next["tool"].is_string()
            || !next["arguments"].is_object()
        {
            return None;
        }
    }
    let error = v["error"].as_object()?;
    if error
        .keys()
        .any(|key| !matches!(key.as_str(), "code" | "hint"))
        || v["error"].get("hint").is_some_and(|hint| !hint.is_string())
    {
        return None;
    }
    v["error"]["code"].as_str()
}
fn action_receipt(
    out: &Value,
    tool: &str,
    expected_text_count: Option<u64>,
) -> std::result::Result<(), CuaFailure> {
    if vision::dispatched(out, expected_text_count) || background_key_dispatch(out, tool) {
        return Ok(());
    }
    let v = &out["structuredContent"];
    // Explicitly refused upstream code is known to precede input. Never
    // reinterpret a mixed/malformed public envelope as a legacy success.
    let code = if out["isError"] == true && v["effect"] == "refused" {
        if v.get("route").is_some() {
            normalized_refusal_code(v)
        } else if v.get("partial").is_none()
            && v.get("delivered_chars")
                .is_none_or(|n| n.as_u64() == Some(0))
            && v.get("failed_paths").is_none()
            && v.get("scope").is_none_or(|s| s == "window")
            && v.get("delivery_mode").is_none_or(|s| s == "background")
            && v.get("delivery").is_none()
            && v.get("error").is_none()
        {
            v["code"].as_str()
        } else {
            None
        }
    } else {
        None
    };
    match code {
        Some("background_unavailable" | "background_occluded") => {
            Err(CuaFailure::DriverBackgroundUnavailable)
        }
        Some("background_uipi_blocked") => Err(CuaFailure::DriverUipi),
        Some("outside_capability_manifest" | "permission_denied") => {
            Err(CuaFailure::DriverPolicyRefused)
        }
        _ => Err(CuaFailure::DriverInputUncertain),
    }
}
#[cfg(windows)]
pub(super) use native::{inspect, visual};
#[cfg(windows)]
mod native {
    use super::*;
    use crate::plugins::{self, windows_cua, PluginId};
    use process_wrap::tokio::{ChildWrapper, CommandWrap, JobObject, KillOnDrop};
    use std::{fs, io::Write, path::Path, process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::windows::named_pipe::ClientOptions,
        process::{ChildStdin, ChildStdout, Command},
        sync::watch,
        time::{sleep, timeout},
    };
    type Child = Box<dyn ChildWrapper>;
    const NOT_READY: &str = "已安装的 Windows CUA 未通过受限会话验证；未改用其它后端执行。";
    fn stopped(c: &watch::Receiver<bool>) -> bool {
        *c.borrow() || c.has_changed().is_err()
    }
    fn owned(c: Command) -> Result<Child> {
        CommandWrap::from(c)
            .wrap(JobObject)
            .wrap(KillOnDrop)
            .spawn()
            .map_err(|_| NOT_READY)
    }
    fn command(entry: &Path, dir: &Path) -> Result<Command> {
        let shell = super::super::windows::system_shell().map_err(|_| NOT_READY)?;
        let system = shell.ancestors().nth(3).ok_or(NOT_READY)?;
        let os = system.parent().ok_or(NOT_READY)?;
        let mut c = Command::new(entry);
        c.current_dir(dir)
            .env_clear()
            .env("SystemRoot", os)
            .env("windir", os)
            .env("PATH", system)
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .env("LOCALAPPDATA", dir)
            .env("APPDATA", dir)
            .env("TEMP", dir)
            .env("TMP", dir)
            .env("CUA_DRIVER_RS_HOME", dir)
            .env("CUA_DRIVER_TELEMETRY_HOME", dir)
            .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0")
            .env("CUA_DRIVER_EMBEDDED", "1")
            .env("DO_NOT_TRACK", "1")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(c)
    }
    async fn reap(c: &mut Child) -> bool {
        let _ = c.start_kill();
        matches!(timeout(Duration::from_secs(3), c.wait()).await, Ok(Ok(_)))
    }
    async fn wait_pipe(c: &mut Child, pipe: &str, pid_path: &Path) -> Result<()> {
        let pid = c.id().ok_or(NOT_READY)?;
        loop {
            if c.try_wait().map_err(|_| NOT_READY)?.is_some() {
                return Err(NOT_READY);
            }
            if tokio::fs::read_to_string(pid_path)
                .await
                .is_ok_and(|p| p.trim().parse::<u32>() == Ok(pid))
            {
                match ClientOptions::new().open(pipe) {
                    Ok(mut client) => {
                        client
                            .write_all(b"{\"method\":\"metadata\"}\n")
                            .await
                            .map_err(|_| NOT_READY)?;
                        let mut line = Vec::new();
                        BufReader::new(client.take(8193))
                            .read_until(b'\n', &mut line)
                            .await
                            .map_err(|_| NOT_READY)?;
                        let m: Value = serde_json::from_slice(&line).map_err(|_| NOT_READY)?;
                        if line.len() > 8192
                            || m["ok"] != true
                            || m["result"]["pid"] != pid
                            || m["result"]["embedded"] != true
                            || m["result"]["driver_version"] != windows_cua::VERSION
                        {
                            return Err(NOT_READY);
                        }
                        return Ok(());
                    }
                    Err(e) if matches!(e.raw_os_error(), Some(2 | 231)) => {}
                    Err(_) => return Err(NOT_READY),
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
    struct Wire {
        input: ChildStdin,
        output: BufReader<tokio::io::Take<ChildStdout>>,
    }
    impl Wire {
        async fn send(&mut self, msg: Value) -> Result<()> {
            let mut line = serde_json::to_vec(&msg).map_err(|_| NOT_READY)?;
            line.push(b'\n');
            self.input.write_all(&line).await.map_err(|_| NOT_READY)?;
            self.input.flush().await.map_err(|_| NOT_READY)
        }
        async fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
            self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .await?;
            for _ in 0..16 {
                let mut line = Vec::new();
                self.output
                    .read_until(b'\n', &mut line)
                    .await
                    .map_err(|_| NOT_READY)?;
                if line.last() != Some(&b'\n') {
                    return Err(NOT_READY);
                }
                let mut msg: Value = serde_json::from_slice(&line).map_err(|_| NOT_READY)?;
                if msg["jsonrpc"] != "2.0" || msg.get("method").is_some() && msg.get("id").is_some()
                {
                    return Err(NOT_READY);
                }
                if msg["id"].as_u64() == Some(id) {
                    if !msg["result"].is_object() || msg.get("error").is_some() {
                        return Err(NOT_READY);
                    }
                    return Ok(msg["result"].take());
                }
            }
            Err(NOT_READY)
        }
        async fn init(&mut self) -> Result<()> {
            let init=self.call(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"agentlink-selected-window","version":"1"}})).await?;
            if !init["protocolVersion"].is_string() {
                return Err(NOT_READY);
            }
            self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await?;
            // No window contents: require proof the real service enforces its manifest.
            let reject = self
                .call(
                    2,
                    "tools/call",
                    json!({"name":"get_session","arguments":{}}),
                )
                .await?;
            if reject["isError"]!=true || !reject["content"].as_array().is_some_and(|c|c.iter().any(|x|x["type"]=="text"&&x["text"]=="Permission denied: tool 'get_session' is outside the capability manifest")){return Err(NOT_READY);}
            Ok(())
        }
        async fn read(&mut self, w: &SelectedWindow) -> Result<Vec<String>> {
            self.init().await?;
            let frame = self
                .call(
                    3,
                    "tools/call",
                    json!({"name":"get_window_state","arguments":args(w)}),
                )
                .await?;
            if frame["isError"] == true
                || frame["content"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|x| x["type"] != "text"))
            {
                return Err(BAD);
            }
            counts(w, &frame["structuredContent"])
        }
    }
    #[derive(Copy, Clone)]
    enum RunFailure {
        Stale,
        Safe(CuaFailure),
    }
    impl From<CuaFailure> for RunFailure {
        fn from(f: CuaFailure) -> Self {
            Self::Safe(f)
        }
    }
    impl RunFailure {
        fn diagnostic(self) -> agentlink_domain::DomainError {
            match self {
                Self::Stale => agentlink_domain::DomainError::new(
                    agentlink_domain::ErrorCode::RequestConflict,
                    vision::STALE,
                ),
                Self::Safe(f) => f.error(),
            }
        }
        fn tag(self) -> &'static str {
            match self {
                Self::Stale => "CUA_STALE_FRAME",
                Self::Safe(f) => f.tag(),
            }
        }
    }
    type OperationResult<T> = std::result::Result<T, RunFailure>;
    enum Outcome {
        Counts(Vec<String>),
        Visual(vision::Outcome),
    }
    pub(in crate::plugins::cua_preflight::computer) async fn inspect(
        plugin_dir: &Path,
        w: &SelectedWindow,
        cancel: watch::Receiver<bool>,
        disabled: watch::Receiver<bool>,
        budget: Duration,
    ) -> Result<Vec<String>> {
        match operate(plugin_dir, w, None, cancel, disabled, budget)
            .await
            .map_err(|_| NOT_READY)?
        {
            Outcome::Counts(v) => Ok(v),
            _ => Err(NOT_READY),
        }
    }
    pub(in crate::plugins::cua_preflight::computer) async fn visual(
        plugin_dir: &Path,
        w: &SelectedWindow,
        job: vision::Job,
        cancel: watch::Receiver<bool>,
        disabled: watch::Receiver<bool>,
        budget: Duration,
    ) -> std::result::Result<vision::Outcome, agentlink_domain::DomainError> {
        match operate(plugin_dir, w, Some(job), cancel, disabled, budget)
            .await
            .map_err(RunFailure::diagnostic)?
        {
            Outcome::Visual(v) => Ok(v),
            _ => Err(CuaFailure::DriverInputUncertain.error()),
        }
    }
    async fn operate(
        plugin_dir: &Path,
        w: &SelectedWindow,
        visual: Option<vision::Job>,
        mut cancel: watch::Receiver<bool>,
        mut disabled: watch::Receiver<bool>,
        budget: Duration,
    ) -> OperationResult<Outcome> {
        let started = std::time::Instant::now();
        if budget.is_zero() || stopped(&cancel) || stopped(&disabled) {
            return Err(CuaFailure::BeforeDispatch.into());
        }
        let d = plugin_dir.to_owned();
        let (guard, mut state, entry, _images, scratch_id, scratch) =
            tokio::task::spawn_blocking(move || {
                let guard = plugins::lock_dir(&d).map_err(|_| NOT_READY)?;
                let id = PluginId::CuaDriver;
                let state = plugins::read_state(&d, id).map_err(|_| NOT_READY)?;
                if state.cleanup_pending || state.preflight_pending {
                    return Err(NOT_READY);
                }
                let rel = id
                    .release(state.current_version.as_deref().ok_or(NOT_READY)?)
                    .map_err(|_| NOT_READY)?;
                let entry = plugins::checked_entry(&d, rel).map_err(|_| NOT_READY)?;
                if entry.file_name().and_then(|x| x.to_str()) != Some(windows_cua::ENTRY) {
                    return Err(NOT_READY);
                }
                let (scratch_id, scratch) =
                    plugins::cua_recovery::prepare(&d).map_err(|_| NOT_READY)?;
                let f = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(scratch.path().join("scope.json"))
                    .map_err(|_| NOT_READY)?;
                agentlink_storage::verify_private_file(&f).map_err(|_| NOT_READY)?;
                let images = windows_cua::hold_executables(&entry).map_err(|_| NOT_READY)?;
                Ok((guard, state, entry, images, scratch_id, (scratch, f)))
            })
            .await
            .map_err(|_| RunFailure::Safe(CuaFailure::PluginRejected))?
            .map_err(|_| RunFailure::Safe(CuaFailure::PluginRejected))?;
        let (mut scratch, mut f) = scratch;
        let work = scratch.path().to_path_buf();
        let dir = work.as_path();
        let mut scope = manifest(w);
        if let Some(tool) = visual.as_ref().and_then(|v| v.tool()) {
            scope["allow"]["tools"]
                .as_array_mut()
                .ok_or(CuaFailure::PrivateService)?
                .push(json!(tool));
        }
        f.write_all(&serde_json::to_vec(&scope).map_err(|_| CuaFailure::PrivateService)?)
            .map_err(|_| CuaFailure::PrivateService)?;
        f.sync_all().map_err(|_| CuaFailure::PrivateService)?;
        drop(f);
        let pipe = format!(r"\\.\pipe\agentlink-cua-{}", uuid::Uuid::new_v4());
        let pid_file = dir.join("service.pid");
        plugins::cua_recovery::arm(plugin_dir, &mut state, scratch_id, &mut scratch)
            .map_err(|_| CuaFailure::PrivateService)?;
        let mut service: Option<Child> = None;
        let mut client: Option<Child> = None;
        let ct = cancel.clone();
        let dt = disabled.clone();
        let mut phase = CuaFailure::PrivateService;
        let mut maybe_input = false;
        let result: Option<OperationResult<Outcome>> = tokio::select! {biased;
            _=cancel.changed()=>None,
            _=disabled.changed()=>None,
            r=timeout(budget,async {
                phase=CuaFailure::PluginRejected;
                windows_cua::verify_signatures(&entry,dir).await.map_err(|_|phase)?;
                phase=CuaFailure::WindowChangedBefore;
                super::super::windows::check(w).await.map_err(|_|phase)?;
                phase=CuaFailure::PrivateService;
                let mut s=command(&entry,dir).map_err(|_|phase)?;
                s.args(["serve","--embedded","--no-overlay","--no-automation-prompts","--permission-mode","bounded","--approve-capability-manifest","--capability-manifest"])
                    .arg(dir.join("scope.json")).arg("--socket").arg(&pipe).arg("--pid-file").arg(&pid_file);
                service=Some(owned(s).map_err(|_|phase)?);
                wait_pipe(service.as_mut().ok_or(phase)?,&pipe,&pid_file).await.map_err(|_|phase)?;
                let mut m=command(&entry,dir).map_err(|_|phase)?;
                m.args(["mcp","--embedded"]);if visual.is_none(){m.arg("--text-only");}
                m.arg("--socket").arg(&pipe).stdout(Stdio::piped());
                client=Some(owned(m).map_err(|_|phase)?);
                let c=client.as_mut().ok_or(phase)?;
                let mut wire=Wire{input:c.stdin().take().ok_or(phase)?,output:BufReader::new(c.stdout().take().ok_or(phase)?.take(if visual.is_some(){vision::MAX_REPLY}else{192*1024}))};
                if let Some(job)=visual{
                    phase=CuaFailure::ManifestHandshake;
                    wire.init().await.map_err(|_|phase)?;
                    phase=CuaFailure::NativeFocus;
                    let native_bounds=super::super::windows::visual_check(w,job.tool().filter(|t|matches!(*t,"type_text"|"press_key")),ct.clone(),dt.clone(),Duration::from_secs(4)).await.map_err(|_|phase)?;
                    phase=CuaFailure::CaptureUnavailable;
                    let snap=wire.call(3,"tools/call",json!({"name":"get_window_state","arguments":vision::read_args(w)})).await.map_err(|_|phase)?;
                    if snap["isError"]==true{return Err(phase.into())}
                    phase=CuaFailure::CaptureInvalid;
                    let current=vision::capture(w,&snap).map_err(|_|phase)?;
                    if matches!(job,vision::Job::Capture){
                        phase=CuaFailure::WindowChangedBefore;
                        super::super::windows::check(w).await.map_err(|_|phase)?;
                        return Ok(Outcome::Visual(vision::Outcome::Captured(current)))
                    }
                    phase=CuaFailure::BeforeDispatch;
                    let(tool,mut args)=vision::action_args(w,&job,&current).map_err(|s|if s==vision::STALE{RunFailure::Stale}else{phase.into()})?;
                    let mut action_id=4;
                    if let Some(mut native)=vision::native_scroll_request(w,&job,&current){
                        native["ui_bounds"]=json!(native_bounds);
                        phase=CuaFailure::BeforeDispatch;
                        if stopped(&ct)||stopped(&dt){return Err(phase.into())}
                        // This is an explicit Scroll operation (not a key
                        // translated into scrolling). The native helper must
                        // prove scope, geometry and actual position readback.
                        phase=CuaFailure::DriverInputUncertain;
                        maybe_input=true;
                        match super::super::windows::native_scroll(native,ct.clone(),dt.clone(),Duration::from_secs(6)).await?{
                            super::super::windows::ScrollStatus::Verified=>{
                                phase=CuaFailure::PostScopeLost;
                                super::super::windows::check(w).await.map_err(|_|phase)?;
                                eprintln!("AGENTLINK_CUA stage=CUA_NATIVE_SCROLL_VERIFIED elapsed_ms={}",started.elapsed().as_millis());
                                return Ok(Outcome::Visual(vision::Outcome::Dispatched))
                            }
                            super::super::windows::ScrollStatus::Edge=>{
                                maybe_input=false;
                                return Err(CuaFailure::ScrollBoundary.into())
                            }
                            super::super::windows::ScrollStatus::Unsupported=>{
                                // The fixed UIA helper attested it never
                                // dispatched. Only here may the official CUA
                                // background route be chosen; reacquire the
                                // exact original pixels after its UIA query.
                                maybe_input=false;
                                phase=CuaFailure::CaptureUnavailable;
                                let new=wire.call(4,"tools/call",json!({"name":"get_window_state","arguments":vision::read_args(w)})).await.map_err(|_|phase)?;
                                if new["isError"]==true{return Err(phase.into())}
                                phase=CuaFailure::CaptureInvalid;
                                let fresh=vision::capture(w,&new).map_err(|_|phase)?;
                                phase=CuaFailure::BeforeDispatch;
                                args=vision::action_args(w,&job,&fresh).map_err(|s|if s==vision::STALE{RunFailure::Stale}else{phase.into()})?.1;
                                action_id=5;
                            }
                        }
                    }else{
                        phase=CuaFailure::NativeFocus;
                        super::super::windows::visual_check(w,Some(tool),ct.clone(),dt.clone(),Duration::from_secs(3)).await.map_err(|_|phase)?;
                    }
                    phase=CuaFailure::BeforeDispatch;
                    if stopped(&ct)||stopped(&dt){return Err(phase.into())}
                    phase=CuaFailure::DriverInputUncertain;
                    maybe_input=true;
                    let expected_text_count=if tool=="type_text" {args["text"].as_str().map(|s|s.chars().count() as u64)}else{None};
                    let out=wire.call(action_id,"tools/call",json!({"name":tool,"arguments":args})).await.map_err(|_|phase)?;
                    action_receipt(&out,tool,expected_text_count)?;
                    phase=CuaFailure::PostScopeLost;
                    super::super::windows::check(w).await.map_err(|_|phase)?;
                    return Ok(Outcome::Visual(vision::Outcome::Dispatched))
                }
                phase=CuaFailure::ManifestHandshake;
                let count=wire.read(w).await.map_err(|_|phase)?;
                phase=CuaFailure::WindowChangedBefore;
                super::super::windows::check(w).await.map_err(|_|phase)?;
                Ok(Outcome::Counts(count))
            })=>r.ok()
        };
        let result = result.unwrap_or_else(|| {
            Err(if maybe_input {
                CuaFailure::TimeoutAfterDispatch
            } else {
                CuaFailure::TimeoutBeforeDispatch
            }
            .into())
        });
        let c = match client.as_mut() {
            Some(c) => reap(c).await,
            None => true,
        };
        let s = match service.as_mut() {
            Some(c) => reap(c).await,
            None => true,
        };
        drop(client);
        drop(service);

        if !s || !c {
            return Err(CuaFailure::CleanupUncertain.into());
        }
        plugins::cua_recovery::finish(plugin_dir, &mut state, scratch)
            .map_err(|_| CuaFailure::CleanupUncertain)?;
        drop(guard);
        if let Err(reason) = result {
            // Stable categories only. The vendor response is never logged.
            eprintln!(
                "AGENTLINK_CUA stage={} code={} elapsed_ms={}",
                phase.tag(),
                reason.tag(),
                started.elapsed().as_millis()
            );
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn w() -> SelectedWindow {
        SelectedWindow {
            app: "win.notepad".into(),
            pid: 15,
            window_id: 28,
            started_us: 10,
        }
    }
    #[test]
    fn exact_official_postmessage_advisory_does_not_mean_failure_or_foreground_permission() {
        // Pinned 0.87 platform-windows/src/tools/press_key.rs success branch.
        let good = json!({"structuredContent":{"path":"key_events","key":"pagedown","verified":false,"verify":"unreadable","effect":"unverifiable","escalation":{"recommended":"foreground","reason":"advisory only"}}});
        assert!(action_receipt(&good, "press_key", None).is_ok());
        assert!(action_receipt(&good, "type_text", None).is_err());
        for (key, value) in [
            ("effect", json!("partial")),
            ("verified", json!(true)),
            ("verify", json!("unknown")),
            ("path", json!("SendInput")),
            ("scope", json!("desktop")),
            ("delivery_mode", json!("foreground")),
            ("code", json!("background_unavailable")),
            ("locked_input", json!(true)),
        ] {
            let mut bad = good.clone();
            bad["structuredContent"][key] = value;
            assert!(action_receipt(&bad, "press_key", None).is_err(), "{key}");
        }
        let mut refused = good.clone();
        refused["isError"] = json!(true);
        refused["structuredContent"]["effect"] = json!("refused");
        refused["structuredContent"]["code"] = json!("background_unavailable");
        assert_eq!(
            action_receipt(&refused, "press_key", None),
            Err(CuaFailure::DriverBackgroundUnavailable)
        );
        refused["structuredContent"]["effect"] = json!("unverifiable");
        assert_eq!(
            action_receipt(&refused, "press_key", None),
            Err(CuaFailure::DriverInputUncertain)
        );
    }
    #[test]
    fn normalized_refusal_is_not_a_dispatch_and_advice_cannot_authorize_input() {
        let good = json!({"isError":true,"structuredContent":{
            "effect":"refused","route":"synthetic_events",
            "error":{"code":"background_unavailable","hint":"advisory"},
            "escalation":{"target":"foreground","reason":"delivery_failed"},
            "next_call":{"tool":"type_text","arguments":{"delivery_mode":"foreground"}}
        }});
        assert_eq!(
            action_receipt(&good, "type_text", None),
            Err(CuaFailure::DriverBackgroundUnavailable)
        );
        for (code, expected) in [
            ("background_uipi_blocked", CuaFailure::DriverUipi),
            (
                "background_occluded",
                CuaFailure::DriverBackgroundUnavailable,
            ),
            ("permission_denied", CuaFailure::DriverPolicyRefused),
            ("unknown", CuaFailure::DriverInputUncertain),
        ] {
            let mut candidate = good.clone();
            candidate["structuredContent"]["error"]["code"] = json!(code);
            assert_eq!(action_receipt(&candidate, "scroll", None), Err(expected));
        }
        for (key, val) in [
            ("effect", json!("unverifiable")),
            ("route", json!("global_input")),
            ("delivery", json!({"mode":"background","delivered_count":1})),
            ("evidence", json!([{"kind":"value_readback"}])),
            ("partial", json!(true)),
            ("path", json!("key_events")),
            ("code", json!("background_unavailable")),
            (
                "error",
                json!({"code":"background_unavailable","extra":"mixed"}),
            ),
            (
                "escalation",
                json!({"recommended":"foreground","reason":"advisory"}),
            ),
            ("next_call", json!({"tool":"type_text","arguments":[]})),
        ] {
            let mut candidate = good.clone();
            candidate["structuredContent"][key] = val;
            assert_eq!(
                action_receipt(&candidate, "type_text", None),
                Err(CuaFailure::DriverInputUncertain),
                "{key}"
            );
        }
        let mut not_error = good;
        not_error["isError"] = json!(false);
        assert_eq!(
            action_receipt(&not_error, "type_text", None),
            Err(CuaFailure::DriverInputUncertain)
        );
    }
    #[test]
    fn manifest_and_reply_bind_one_window_without_sensitive_data() -> Result<()> {
        let w = w();
        let m = manifest(&w);
        assert_eq!(m["allow"]["tools"], json!(["get_window_state"]));
        assert_eq!(
            m["resources"]["desktop"]["windows"],
            json!([{"pid":15,"window_id":28}])
        );
        assert_eq!(args(&w)["include_screenshot"], false);
        let good = json!({"window_id":28,"pid":15,"elements_complete":true,"elements":[{"role":"Button","label":"private title","value":"private text"},{"role":"Edit","is_password":false,"value":"secret local text"}]});
        assert_eq!(
            counts(&w, &good)?,
            ["readonly-buttons-1", "readonly-editors-1"]
        );
        for (field, v) in [
            ("window_id", json!(29)),
            ("pid", json!(9)),
            ("owned_windows", json!([{}])),
            ("degraded", json!(true)),
            ("elements_complete", json!(false)),
            ("elements", json!([{"role":"Edit"}])),
            ("elements", json!([{"role":"Edit","is_password":true}])),
        ] {
            let mut b = good.clone();
            b[field] = v;
            assert!(counts(&w, &b).is_err());
        }
        Ok(())
    }
}
