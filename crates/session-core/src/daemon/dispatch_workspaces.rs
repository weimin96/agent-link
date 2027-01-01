use super::*;

pub(super) async fn browser_operate(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
    operation: devbridge_protocol::BrowserOperation,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.browser_operate(request_id, operation).await
        })
        .await
}

pub(super) async fn browser_read(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
    request: devbridge_protocol::BrowserReadRequest,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.browser_read(request_id, request).await
        })
        .await
}

pub(super) async fn browser_form_check(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.browser_check_tools(request_id).await
        })
        .await
}

pub(super) async fn browser_navigate(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
    request: devbridge_protocol::BrowserNavigationRequest,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.browser_navigate(request_id, request).await
        })
        .await
}

pub(super) async fn computer_operate(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
    operation: devbridge_protocol::ComputerOperation,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.computer_operate(request_id, operation).await
        })
        .await
}

pub(super) async fn terminal(
    state: &DaemonState,
    session_id: SessionId,
    operation: TerminalDaemonOperation,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            let result = match operation {
                TerminalDaemonOperation::Open(r) => s
                    .terminal_open(r.terminal_id, r.cols, r.rows)
                    .await
                    .map(|v| serde_json::json!(v)),
                TerminalDaemonOperation::Input(r) => match r.bytes() {
                    Ok(bytes) => s
                        .terminal_input(r.terminal_id, &bytes)
                        .await
                        .map(|v| serde_json::json!(v)),
                    Err(e) => Err(e),
                },
                TerminalDaemonOperation::EndInput(r) => s
                    .terminal_input_end(r.terminal_id)
                    .await
                    .map(|v| serde_json::json!(v)),
                TerminalDaemonOperation::Read(r) => s
                    .terminal_read(r.terminal_id, r.cursor, r.limit)
                    .await
                    .map(|v| serde_json::json!(v)),
                TerminalDaemonOperation::Resize(r) => s
                    .terminal_resize(r.terminal_id, r.cols, r.rows)
                    .await
                    .map(|v| serde_json::json!(v)),
                TerminalDaemonOperation::Close(r) => s
                    .terminal_close(r.terminal_id)
                    .await
                    .map(|v| serde_json::json!(v)),
            };
            match result {
                Ok(data) => DaemonMessage::Ok { data },
                Err(err) => err_msg(err),
            }
        }
        Err(err) => err_msg(err),
    }
}

pub(super) async fn explore(
    state: &DaemonState,
    session_id: SessionId,
    request: devbridge_protocol::WorkspaceRequest,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.explore_workspace(request).await
        })
        .await
}

pub(super) async fn change(
    state: &DaemonState,
    session_id: SessionId,
    operation: ChangeDaemonOperation,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            let result = match operation {
                ChangeDaemonOperation::Context(r) => {
                    s.change_context(r).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Propose(p) => {
                    s.propose_change(p).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Recover(r) => {
                    s.recover_change(r).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Status(r) => {
                    s.change_status(r).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Apply(r) => {
                    s.apply_change(r, false).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Discard(r) => {
                    s.discard_change(r).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Restore(r) => {
                    s.apply_change(r, true).await.map(|v| serde_json::json!(v))
                }
                ChangeDaemonOperation::Validate {
                    request_id,
                    request,
                } => {
                    let action_name = format!("change.validate:{}", request.action_name);
                    match s.validate_change(request_id, request).await {
                        Ok(accepted) => {
                            state
                                .record_task(
                                    s.target_device_id,
                                    DaemonTaskReceipt {
                                        session_id,
                                        task_id: accepted.task_id,
                                        request_id: Some(request_id),
                                        original_session_id: None,
                                        action_name,
                                        history_read_only: false,
                                        state: accepted.state,
                                        exit_code: None,
                                        evidence: None,
                                        last_observed_ms: 0,
                                    },
                                )
                                .await;
                            Ok(serde_json::json!(accepted))
                        }
                        Err(error) => Err(error),
                    }
                }
            };
            match result {
                Ok(data) => {
                    if let Ok(status) = serde_json::from_value::<
                        devbridge_protocol::ChangeStatusResponse,
                    >(data.clone())
                    {
                        state
                            .record_history(
                                session_id,
                                s.target_device_id,
                                HistoryPayload::Change { status },
                            )
                            .await;
                    }
                    DaemonMessage::Ok { data }
                }
                Err(err) => err_msg(err),
            }
        }
        Err(err) => err_msg(err),
    }
}
