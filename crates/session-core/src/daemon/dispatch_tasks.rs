use super::*;

pub(super) async fn action_list(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.list_actions().await {
            Ok(actions) => DaemonMessage::Ok {
                data: serde_json::json!({ "actions": actions }),
            },
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn review_workflow(
    state: &DaemonState,
    session_id: SessionId,
    plan: devbridge_protocol::WorkflowPlan,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| s.review_workflow(plan).await)
        .await
}

pub(super) async fn action_run(
    state: &DaemonState,
    session_id: SessionId,
    request_id: RequestId,
    action_name: String,
    args: Vec<String>,
    workflow: Option<devbridge_protocol::WorkflowStepContext>,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            if workflow.is_some() && !args.is_empty() {
                return err_msg(DomainError::invalid_argument(
                    "workflow steps cannot take additional arguments",
                ));
            }
            let _dispatch = match state.action_dispatch(request_id) {
                Ok(guard) => guard,
                Err(error) => return err_msg(error),
            };
            let first = match state
                .prepare_action_receipt(&s, request_id, &action_name, &args, workflow.as_ref())
                .await
            {
                Ok(first) => first,
                Err(error) => return err_msg(error),
            };
            let dispatch = match workflow {
                Some(ctx) => s.submit_workflow_step(request_id, &action_name, ctx).await,
                None => s.submit_task_receipt(request_id, &action_name, args).await,
            };
            match dispatch {
                Ok(TaskSubmissionReceipt::Accepted(accepted)) => {
                    if let Err(error) = state
                        .confirm_action_receipt(&s, session_id, request_id, accepted.task_id, false)
                        .await
                    {
                        return err_msg(error);
                    }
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
                    DaemonMessage::Ok {
                        data: serde_json::json!(accepted),
                    }
                }
                Ok(TaskSubmissionReceipt::Rejected(err)) => {
                    // On replay, even a verified rejection may only describe
                    // the new attempt; the first attempt could have executed.
                    if first
                        && matches!(
                            err.code(),
                            ErrorCode::PermissionDenied
                                | ErrorCode::InvalidArgument
                                | ErrorCode::CapabilityUnavailable
                        )
                    {
                        if let Err(error) = state
                            .record_action_rejection(&s, request_id, err.code())
                            .await
                        {
                            return err_msg(error);
                        }
                    }
                    err_msg(err)
                }
                Err(err) => err_msg(err),
            }
        }
        Err(err) => err_msg(err),
    }
}

pub(super) async fn task_history_by_request(
    state: &DaemonState,
    session_id: SessionId,
    original_request_id: RequestId,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.request_task_history_by_request(original_request_id).await {
            Ok(grant) => {
                if let Err(error) = state
                    .confirm_action_receipt(
                        &s,
                        grant.original_session_id,
                        original_request_id,
                        grant.task_id,
                        true,
                    )
                    .await
                {
                    return err_msg(error);
                }
                state
                    .record_task(
                        s.target_device_id,
                        DaemonTaskReceipt {
                            session_id,
                            task_id: grant.task_id,
                            request_id: Some(original_request_id),
                            original_session_id: Some(grant.original_session_id),
                            action_name: grant.action_name.clone(),
                            history_read_only: true,
                            state: grant.state,
                            exit_code: grant.exit_code,
                            evidence: None,
                            last_observed_ms: 0,
                        },
                    )
                    .await;
                DaemonMessage::Ok {
                    data: serde_json::json!(grant),
                }
            }
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn task_history(
    state: &DaemonState,
    session_id: SessionId,
    task_id: TaskId,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.request_task_history(task_id).await {
            Ok(grant) => {
                state
                    .record_task(
                        s.target_device_id,
                        DaemonTaskReceipt {
                            session_id,
                            task_id: grant.task_id,
                            request_id: None,
                            original_session_id: Some(grant.original_session_id),
                            action_name: grant.action_name.clone(),
                            history_read_only: true,
                            state: grant.state,
                            exit_code: grant.exit_code,
                            evidence: None,
                            last_observed_ms: 0,
                        },
                    )
                    .await;
                DaemonMessage::Ok {
                    data: serde_json::json!(grant),
                }
            }
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn task_list(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(_) => DaemonMessage::Ok {
            data: serde_json::json!(state.tasks.lock().await.list(session_id)),
        },
        Err(error) => err_msg(error),
    }
}

pub(super) async fn task_status(
    state: &DaemonState,
    session_id: SessionId,
    task_id: TaskId,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.task_status(task_id).await {
            Ok(status) => {
                state
                    .observe_task(s.target_device_id, session_id, &status)
                    .await;
                DaemonMessage::Ok {
                    data: serde_json::json!(status),
                }
            }
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn task_logs(
    state: &DaemonState,
    session_id: SessionId,
    task_id: TaskId,
    offset: u64,
    limit: usize,
    after_seq: Option<i64>,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.task_logs(task_id, offset, limit, after_seq).await
        })
        .await
}

pub(super) async fn task_log_search(
    state: &DaemonState,
    session_id: SessionId,
    task_id: TaskId,
    request: devbridge_protocol::LogSearchRequest,
) -> DaemonMessage {
    state
        .remote_reply(session_id, async move |s| {
            s.search_task_logs(task_id, request).await
        })
        .await
}

pub(super) async fn task_cancel(
    state: &DaemonState,
    session_id: SessionId,
    task_id: TaskId,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.cancel_task(task_id).await {
            Ok(status) => {
                state
                    .observe_task(s.target_device_id, session_id, &status)
                    .await;
                DaemonMessage::Ok {
                    data: serde_json::json!(status),
                }
            }
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}
