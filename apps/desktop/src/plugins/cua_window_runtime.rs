// This module is compiled inside macOS preflight's private service adapter.
// Every call is a fresh, bounded service; it cannot be used as a driver proxy.
use super::computer::{controls, native, provider::Key, vision, SelectedWindow};
use agentlink_application::computer::CuaFailure;
use agentlink_domain::ErrorCode;

fn visual_failure(stage: CuaFailure) -> (ErrorCode, &'static str) {
    // Same fixed allowlist as the Windows provider; do not log native text.
    eprintln!("AGENTLINK_CUA stage={}", stage.tag());
    (stage.code(), stage.message())
}

// Official CUA 0.87 deliberately reports secure-event-input enabled as a
// passing health check. The product must independently reject true/unknown.
fn window_session_safe(status: &Value) -> bool {
    let Some(checks) = status["checks"].as_array() else {return false};
    let mut active = checks.iter().filter(|c| c["name"] == "session_active");
    let mut secure = checks.iter().filter(|c| c["name"] == "secure_event_input");
    active.next().is_some_and(|c| c["status"] == "pass") && active.next().is_none()
        && secure.next().is_some_and(|c| c["status"] == "pass" && c["data"]["secure_event_input_enabled"] == false)
        && secure.next().is_none()
}

#[cfg(test)]
#[test]
fn protected_input_is_never_admitted_even_when_health_status_passes() {
    let state = |value: Value| json!({"checks":[{"name":"session_active","status":"pass"},{"name":"secure_event_input","status":"pass","data":{"secure_event_input_enabled":value}}]});
    assert!(window_session_safe(&state(json!(false))));
    assert!(!window_session_safe(&state(json!(true))));
    assert!(!window_session_safe(&state(Value::Null)));
    assert!(!window_session_safe(&json!({"checks":[{"name":"session_active","status":"pass"}]})));
}

// The official 0.87 accessibility tree intentionally normalizes text; prove
// the exact value locally. Missing/incomplete native evidence suppresses fill.
async fn exact_frame(
    w: &SelectedWindow,
    mut state: serde_json::Value,
    expected: &str,
    cancel: watch::Receiver<bool>,
) -> Result<controls::Frame, &'static str> {
    let mut initial = controls::frame(w, &state)?;
    let Some(i) = controls::document_row(w, &state) else {
        initial.controls.retain(|name, _| !controls::field(w, name));
        initial.note = None;
        return Ok(initial);
    };
    let win = w.clone();
    let id = state["elements"][i]["automation_id"]
        .as_str()
        .map(str::to_owned);
    let value = expected.to_owned();
    let matches = tokio::task::spawn_blocking(move || {
        native::document_equals(&win, id.as_deref(), &value, &cancel)
    })
    .await
    .unwrap_or(false);
    state["elements"][i]["value"] = if matches {
        json!(expected)
    } else {
        serde_json::Value::Null
    };
    controls::frame(w, &state)
}

pub(super) enum WindowOutcome {
    Semantic(Option<controls::Frame>),
    Visual(vision::Outcome),
}
pub(super) async fn window_operation(
    dir: PathBuf,
    driver: PathBuf,
    release: Release,
    selected: SelectedWindow,
    key: Option<Key>,
    cancel: watch::Receiver<bool>,
) -> Result<Option<controls::Frame>, (ErrorCode, &'static str)> {
    match run_window(dir, driver, release, selected, key, None, cancel).await? {
        WindowOutcome::Semantic(f) => Ok(f),
        _ => Err((ErrorCode::StateUnknown, RPC)),
    }
}
pub(super) async fn visual_operation(
    dir: PathBuf,
    driver: PathBuf,
    release: Release,
    selected: SelectedWindow,
    job: vision::Job,
    cancel: watch::Receiver<bool>,
) -> Result<vision::Outcome, (ErrorCode, &'static str)> {
    match run_window(dir, driver, release, selected, None, Some(job), cancel).await? {
        WindowOutcome::Visual(v) => Ok(v),
        _ => Err((ErrorCode::StateUnknown, RPC)),
    }
}
async fn run_window(
    dir: PathBuf,
    driver: PathBuf,
    release: Release,
    selected: SelectedWindow,
    key: Option<Key>,
    visual: Option<vision::Job>,
    mut cancel: watch::Receiver<bool>,
) -> Result<WindowOutcome, (ErrorCode, &'static str)> {
    let denied = |m| (ErrorCode::PermissionDenied, m);
    let unknown = |m| (ErrorCode::StateUnknown, m);
    let visual_requested = visual.is_some();
    let diagnose = |stage, fallback| if visual_requested { visual_failure(stage) } else { fallback };
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(denied(CANCELLED));
    }
    let root = dir.clone();
    let entry = driver.clone();
    let initial = selected.clone();
    let (file_lock, mut state, probe) = tokio::task::spawn_blocking(move || {
        native::check_host_signer().map_err(|_| "AgentLink 发布签名未通过")?;
        if !native::check(&initial) {
            return Err("所选窗口已变化");
        }
        let lock = super::super::lock_dir(&root).map_err(|_| "无法锁定 Cua 私有安装")?;
        let mut state = super::super::read_state(&root, super::super::PluginId::CuaDriver)
            .map_err(|_| "无法核实 Cua 状态")?;
        if state.cleanup_pending
            || state.preflight_pending
            || state.current_version.as_deref() != Some(release.version)
        {
            return Err("Cua 已停用、更换或清理未确认");
        }
        if super::super::checked_entry(&root, release).ok().as_ref() != Some(&entry)
            || super::super::verify_platform(&entry, release).is_err()
        {
            return Err(INVALID_PLUGIN);
        }
        let (id, mut probe) = super::super::cua_recovery::prepare(&root).map_err(|_| "无法创建窗口操作私有目录")?;
        super::super::cua_recovery::arm(&root, &mut state, id, &mut probe).map_err(|_| "无法登记窗口操作回收意图")?;
        Ok((lock, state, probe))
    })
    .await
    .map_err(|_| diagnose(CuaFailure::PluginRejected, denied("无法核实 Cua 本机状态")))?
    .map_err(|message| diagnose(if message == "所选窗口已变化" { CuaFailure::WindowChangedBefore } else { CuaFailure::PluginRejected }, denied(message)))?;
    let mut dirty = false;
    let result=async {
        let work=fs::canonicalize(probe.path()).map_err(|_|denied(RPC))?;
        let owner=fs::metadata(&work).map_err(|_|denied(RPC))?.uid();
        let (host,_)=declared_host().map_err(denied)?;
        let bundle=driver.ancestors().nth(3).ok_or(denied(INVALID_PLUGIN))?;
        signature(bundle,"identifier \"com.trycua.driver\" and anchor apple generic and certificate leaf[subject.OU] = \"YCK386LBJ7\"",&mut cancel).await.map_err(|r|{dirty |= !r.cleanup_confirmed;denied(INVALID_PLUGIN)})?;
        let manifest_path=work.join("operation.json");
        let mut manifest=controls::manifest(&selected,key.as_ref().map(|k|k.name.as_str()));
        if let Some(tool)=visual.as_ref().and_then(|v|v.tool()){manifest["allow"]["tools"].as_array_mut().ok_or(denied(RPC))?.push(json!(tool));}
        let bytes=serde_json::to_vec(&manifest).map_err(|_|denied(RPC))?;
        tokio::fs::write(&manifest_path,bytes).await.map_err(|_|denied("无法写入精确窗口范围"))?;
        if *cancel.borrow()||cancel.has_changed().is_err(){return Err(denied(CANCELLED));}
        let socket=work.join("service.sock");
        let mut service=isolated(&driver,&work)
             .args(["serve","--embedded","--no-overlay","--no-automation-prompts","--permission-mode","bounded","--approve-capability-manifest","--capability-manifest"])
             .arg(&manifest_path).arg("--socket").arg(&socket).arg("--pid-file").arg(work.join("service.pid"))
             .spawn().map_err(|_|diagnose(CuaFailure::PrivateService,denied("无法启动私有窗口驱动")))?;
        let read_cancel=cancel.clone();
        let mut proxy=None;
        let result=tokio::select!{biased;
            _=cancelled(&mut cancel)=>Err(unknown(CANCELLED)),
            r=timeout(AWAIT_PROBE,async{
                let driver_pid=service.id().ok_or(denied(RPC))?;
                wait_private_socket(&mut service,&socket,owner).await.map_err(|m|diagnose(CuaFailure::PrivateService,denied(m)))?;
                let mut command=isolated(&driver,&work);command.args(["mcp","--embedded"]);
                if visual.is_none(){command.arg("--text-only");}
                proxy=Some(command.arg("--socket").arg(&socket).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|_|denied(RPC))?);
                let mut m=Mcp::with_budget(proxy.as_mut().ok_or(denied(RPC))?,if visual.is_some(){vision::MAX_REPLY}else{REPLY_BUDGET}).map_err(denied)?;
                let(health,permissions)=m.evidence().await.map_err(|m|diagnose(CuaFailure::ManifestHandshake,denied(m)))?;
                let(accessibility,screen)=match_evidence(&Identity{host_id:HOST_ID,host:&host,driver:&driver,version:release.version,entry_sha:release.entry_sha,host_pid:std::process::id(),driver_pid},&health,&permissions).map_err(|m|diagnose(CuaFailure::ManifestHandshake,denied(m)))?;
                if !accessibility{return Err(diagnose(CuaFailure::NativeFocus,denied("AgentLink 尚未获得辅助功能授权")));}
                // Explicit ordinary, unlocked session. Never prompt or escalate.
                let status=window_tool(&mut m,5,"health_report",json!({"include":["secure_event_input","session_active"]})).await.map_err(|m|diagnose(CuaFailure::NativeFocus,denied(m)))?;
                if !window_session_safe(&status){return Err(diagnose(CuaFailure::NativeFocus,denied("锁屏、受保护输入或会话状态未知")));}
                let win=selected.clone();
                if !tokio::task::spawn_blocking(move||native::check(&win)).await.unwrap_or(false){return Err(denied("所选窗口已变化"));}
                if let Some(visual)=visual {
                    if !screen{return Err(visual_failure(CuaFailure::CaptureUnavailable))}
                    let deadline=tokio::time::Instant::now()+Duration::from_secs(3);
                    loop{
                        let win=selected.clone();
                        if tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){break}
                        if tokio::time::Instant::now()>=deadline{return Err(visual_failure(CuaFailure::NativeFocus))}
                        sleep(Duration::from_millis(80)).await;
                    }
                    let response=m.call(6,json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"get_window_state","arguments":vision::read_args(&selected)}})).await.map_err(|_|visual_failure(CuaFailure::CaptureUnavailable))?;
                    if response["isError"]==true{return Err(visual_failure(CuaFailure::CaptureUnavailable))}
                    let current=vision::capture(&selected,&response).map_err(|_|visual_failure(CuaFailure::CaptureInvalid))?;
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){return Err(visual_failure(CuaFailure::WindowChangedBefore))}
                    if matches!(visual,vision::Job::Capture){return Ok(WindowOutcome::Visual(vision::Outcome::Captured(current)))}
                    let (tool,args)=vision::action_args(&selected,&visual,&current).map_err(|m|if m==vision::STALE{(ErrorCode::RequestConflict,m)}else{denied(m)})?;
                    let key_input=matches!(tool,"type_text"|"press_key");
                    if key_input{
                        let win=selected.clone();let text=tool=="type_text";
                        if !tokio::task::spawn_blocking(move||native::visual_focus(&win,text)).await.unwrap_or(false){return Err(visual_failure(CuaFailure::NativeFocus))}
                    }
                    if *read_cancel.borrow() || read_cancel.has_changed().is_err(){return Err(denied(CANCELLED))}
                    let expected_text_count=if tool=="type_text" {args["text"].as_str().map(|s|s.chars().count() as u64)}else{None};
                    let outcome=m.call(7,json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":tool,"arguments":args}})).await.map_err(unknown)?;
                    if !vision::dispatched(&outcome,expected_text_count){return Err(visual_failure(CuaFailure::DriverInputUncertain))}
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){return Err(visual_failure(CuaFailure::PostScopeLost))}
                    return Ok(WindowOutcome::Visual(vision::Outcome::Dispatched))
                }
                if key.as_ref().is_some_and(|k|k.fill.is_some() || controls::generic(&selected)){
                    let deadline=tokio::time::Instant::now()+Duration::from_secs(3);
                    loop {
                        let win=selected.clone();
                        if tokio::task::spawn_blocking(move||native::foreground(&win)).await.unwrap_or(false){break;}
                        if tokio::time::Instant::now()>=deadline{return Err(denied("批准后请手动切回所选窗口"));}
                        sleep(Duration::from_millis(100)).await;
                    }
                }
                let state=window_tool(&mut m,6,"get_window_state",controls::inspect_args(&selected)).await.map_err(denied)?;
                let frame=exact_frame(&selected,state,"",read_cancel.clone()).await.map_err(denied)?;
                let Some(expected)=key else{return Ok(WindowOutcome::Semantic(Some(frame)));};
                if frame.digest!=expected.digest{return Err(denied("控件所在窗口已变化，请重新检查"));}
                let token=frame.controls.get(&expected.name).ok_or(denied("控件已失效"))?;
                let w=selected.clone();
                if !tokio::task::spawn_blocking(move||native::check(&w)).await.unwrap_or(false){return Err(denied("所选窗口已变化"));}
                if let Some(text)=expected.fill {
                    if !controls::field(&selected,&expected.name)||frame.note.is_none(){return Err(denied("当前窗口没有已核验的空白文本区"));}
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::foreground(&win)).await.unwrap_or(false){return Err(denied("已选窗口不在前台"));}
                    let _=window_tool(&mut m,7,"set_value",json!({"element_token":token,"ui_tree_revision":frame.revision,"value":text,"post_action_wait":"none"})).await.map_err(unknown)?;
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){return Err(unknown("填写后窗口已变化，不要重试"));}
                    let state=window_tool(&mut m,8,"get_window_state",controls::inspect_args(&selected)).await.map_err(unknown)?;
                    let after=exact_frame(&selected,state,&text,read_cancel.clone()).await.map_err(unknown)?;
                    if !controls::note_matches(&after,&frame,&text){return Err(unknown("文本区填写未获精确回读；不要重试"));}
                    return Ok(WindowOutcome::Semantic(None));
                }
                if controls::navigation(&selected,&expected.name){
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){return Err(denied("所选窗口已变化或不在前台"));}
                    let _=window_tool(&mut m,7,"click",json!({"element_token":token,"ui_tree_revision":frame.revision,"action":"press","delivery_mode":"background","post_action_wait":"none"})).await.map_err(unknown)?;
                    let win=selected.clone();
                    if !tokio::task::spawn_blocking(move||native::check(&win)&&native::foreground(&win)).await.unwrap_or(false){return Err(unknown("点击后窗口已变化，不要重试"));}
                    let after=window_tool(&mut m,8,"get_window_state",controls::inspect_args(&selected)).await.map_err(unknown)?;
                    if !controls::activated(&controls::frame(&selected,&after).map_err(unknown)?,&frame,&expected.name) {return Err(unknown("控件状态未获精确回读；不要重试"));}
                    return Ok(WindowOutcome::Semantic(None))
                }
                let outcome=window_tool(&mut m,7,"click",json!({"element_token":token,"ui_tree_revision":frame.revision,"action":"press","delivery_mode":"background","post_action_wait":"none"})).await.map_err(unknown)?;
                if !controls::verified_press(&outcome){return Err(unknown("操作已发送但效果未获验证；不要重试"));}
                Ok(WindowOutcome::Semantic(None))
            })=>r.unwrap_or(Err(unknown(TIMEOUT))),
        };
        let p=match proxy.as_mut(){Some(child)=>reap(child).await,None=>true};
        let d=reap(&mut service).await;
        if !(p&&d){dirty=true;return Err(unknown("Cua 私有子进程停止未确认"));}
        result
    }.await;
    if !dirty {
        tokio::task::spawn_blocking(move || {
            let _lock = file_lock;
            super::super::cua_recovery::finish(&dir, &mut state, probe)
        })
        .await
        .map_err(|_| unknown("Cua 回收意图写入未确认"))?
        .map_err(|_| unknown("Cua 回收意图写入未确认"))?;
    }
    result
}
async fn window_tool(m: &mut Mcp, id: u64, name: &'static str, args: Value) -> ProbeResult<Value> {
    let response=m.call(id,json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).await?;
    if response["isError"] == true {
        return Err("Cua 未确认当前窗口操作");
    }
    // Do not parse or forward unstructured text from the native control.
    let v = response
        .get("structuredContent")
        .filter(|v| v.is_object())
        .ok_or(RPC)?;
    Ok(v.clone())
}
