//! Target action discovery, authenticated task history, logs and cancellation.
use super::*;

pub(super) async fn dispatch(
    msg: InnerMessage,
    context: HostRpcContext<'_>,
    runtime: TaskRuntime<'_>,
) -> Result<(), DomainError> {
    let HostRpcContext {
        transport,
        noise,
        route_id,
        seq,
        authority,
        controller_device_id,
        services,
        prompt,
        expires_at,
        task_binding,
        peer_fingerprint,
        local_revoke_rx,
        still_admitted,
        command_preauthorized: _,
    } = context;
    let TaskRuntime {
        approved_history,
        task_workers: _,
        active_task_cancels,
    } = runtime;
    match msg.body {
        MessageBody::ActionListRequest(_) => {
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                Capability::Diagnostics,
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            let actions = services
                .task_orchestrator
                .as_ref()
                .map(|o| {
                    o.list_action_definitions()
                        .into_iter()
                        .map(|d| ActionSummary {
                            name: d.name,
                            description: d.description,
                            required_capability: d.required_capability,
                            is_high_privilege: d.is_high_privilege,
                            allow_extra_args: d.allow_extra_args,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let resp = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::ActionListResponse(ActionListResponseBody { actions }),
            };
            send_rpc_reply(transport, noise, route_id, &resp).await?;
        }
        history @ (MessageBody::TaskHistoryRequest(_) | MessageBody::TaskHistoryByRequest(_)) => {
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                Capability::Diagnostics,
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            let Some(orch) = services.task_orchestrator.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target task history unavailable",
                );
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            };
            let task_id = match history {
                MessageBody::TaskHistoryRequest(body) => body.task_id,
                MessageBody::TaskHistoryByRequest(body) => {
                    match orch.store().find_historical_task_by_request(
                        controller_device_id,
                        body.original_request_id,
                        task_binding,
                    ) {
                        Ok(Some(id)) => id,
                        Ok(None) => {
                            let err = DomainError::new(
                                ErrorCode::PermissionDenied,
                                "task unavailable for this authenticated grant",
                            );
                            send_error(
                                transport,
                                noise,
                                route_id,
                                msg.session_id,
                                msg.request_id,
                                seq,
                                &err,
                            )
                            .await;
                            return Ok(());
                        }
                        Err(err) => {
                            send_error(
                                transport,
                                noise,
                                route_id,
                                msg.session_id,
                                msg.request_id,
                                seq,
                                &err,
                            )
                            .await;
                            return Ok(());
                        }
                    }
                }
                _ => {
                    let err = DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid task history request",
                    );
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                    return Ok(());
                }
            };
            let task = match orch.get_historical_status(task_id, controller_device_id, task_binding)
            {
                Ok(task) => task,
                Err(err) => {
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                    return Ok(());
                }
            };
            if !approved_history.contains(&task.id) {
                if approved_history.len() >= 32 {
                    let err = DomainError::new(
                        ErrorCode::RateLimited,
                        "session history approval limit reached",
                    );
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                    return Ok(());
                }
                let approval = PendingTaskHistory {
                    task_id: task.id,
                    original_session_id: task.session_id,
                    action_name: task.action_name.clone(),
                    state: task.state,
                    peer_device_id: controller_device_id,
                    peer_fingerprint: peer_fingerprint.to_owned(),
                };
                let approved = tokio::select! {
                    biased;
                    _ = local_revoke_rx.changed()=>false,
                    result=tokio::time::timeout((expires_at-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)),prompt.approve_task_history(&approval))=>result.unwrap_or(false),
                };
                if !approved
                    || *local_revoke_rx.borrow()
                    || !still_admitted()
                    || authority
                        .authorize(
                            msg.session_id,
                            controller_device_id,
                            Capability::Diagnostics,
                        )
                        .is_err()
                {
                    let _ = orch.store().record(AuditEvent {
                        event_id: MessageId::new().as_uuid(),
                        actor: "local-owner".to_owned(),
                        action: "task.history.read".to_owned(),
                        decision: "denied_or_expired".to_owned(),
                        result: format!(
                            "task={} grant_session={} peer={}",
                            task.id, msg.session_id, controller_device_id
                        ),
                        at: Utc::now(),
                    });
                    let err = DomainError::new(
                        ErrorCode::PermissionDenied,
                        "task history denied by target owner",
                    );
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                    return Ok(());
                }
                if let Err(err) = orch.store().record(AuditEvent {
                    event_id: MessageId::new().as_uuid(),
                    actor: "local-owner".to_owned(),
                    action: "task.history.read".to_owned(),
                    decision: "approved".to_owned(),
                    result: format!(
                        "task={} grant_session={} peer={}",
                        task.id, msg.session_id, controller_device_id
                    ),
                    at: Utc::now(),
                }) {
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                    return Ok(());
                }
                approved_history.insert(task.id);
            }
            let response = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::TaskHistoryGrant(TaskHistoryGrantBody {
                    task_id: task.id,
                    original_session_id: task.session_id,
                    action_name: task.action_name,
                    state: task.state,
                    exit_code: task.exit_code,
                }),
            };
            send_rpc_reply(transport, noise, route_id, &response).await?;
        }
        MessageBody::TaskStatusRequest(st_req) => {
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                if approved_history.contains(&st_req.task_id) {
                    Capability::Diagnostics
                } else {
                    Capability::PredefinedAction
                },
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            let Some(orch) = services.task_orchestrator.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no task orchestrator configured",
                );
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            };
            match if approved_history.contains(&st_req.task_id) {
                orch.get_historical_status(st_req.task_id, controller_device_id, task_binding)
            } else {
                orch.get_bound_status(
                    st_req.task_id,
                    msg.session_id,
                    controller_device_id,
                    task_binding,
                )
            } {
                Ok(task) => {
                    let resp = InnerMessage {
                        session_id: msg.session_id,
                        request_id: msg.request_id,
                        seq,
                        deadline: Utc::now() + Duration::seconds(30),
                        body: MessageBody::TaskStatus(TaskStatusBody {
                            task_id: task.id,
                            state: task.state,
                            exit_code: task.exit_code,
                            evidence: Some(orch.execution_evidence(&task)),
                        }),
                    };
                    send_rpc_reply(transport, noise, route_id, &resp).await?;
                }
                Err(err) => {
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                }
            }
        }
        MessageBody::TaskLogsRequest(log_req) => {
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                if approved_history.contains(&log_req.task_id) {
                    Capability::Diagnostics
                } else {
                    Capability::PredefinedAction
                },
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            let Some(orch) = services.task_orchestrator.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no task orchestrator configured",
                );
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            };
            if let Err(err) = if approved_history.contains(&log_req.task_id) {
                orch.get_historical_status(log_req.task_id, controller_device_id, task_binding)
            } else {
                orch.get_bound_status(
                    log_req.task_id,
                    msg.session_id,
                    controller_device_id,
                    task_binding,
                )
            } {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            if let Some(search) = &log_req.search {
                match orch.search_logs(log_req.task_id, search) {
                    Ok(page) => {
                        let resp = InnerMessage {
                            session_id: msg.session_id,
                            request_id: msg.request_id,
                            seq,
                            deadline: Utc::now() + Duration::seconds(30),
                            body: MessageBody::TaskLogsResponse(TaskLogsResponseBody {
                                task_id: log_req.task_id,
                                offset: page.offset,
                                next_offset: page.next_offset,
                                total_output_bytes: Some(page.end),
                                truncated: page.truncated,
                                data: String::new(),
                                events_json: Vec::new(),
                                search: Some(page),
                            }),
                        };
                        send_rpc_reply(transport, noise, route_id, &resp).await?;
                    }
                    Err(err) => {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq,
                            &err,
                        )
                        .await
                    }
                }
                return Ok(());
            }
            let page_res =
                orch.read_logs_page(log_req.task_id, log_req.offset, log_req.limit.min(8 * 1024));
            let events = if let Some(after) = log_req.after_seq {
                match orch.read_events_jsonl(log_req.task_id, after, log_req.limit.clamp(1, 200)) {
                    Ok(events) => events,
                    Err(err) => {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq,
                            &err,
                        )
                        .await;
                        return Ok(());
                    }
                }
            } else {
                Vec::new()
            };
            match page_res {
                Ok(page) => {
                    let mut resp = InnerMessage {
                        session_id: msg.session_id,
                        request_id: msg.request_id,
                        seq,
                        deadline: Utc::now() + Duration::seconds(30),
                        body: MessageBody::TaskLogsResponse(TaskLogsResponseBody {
                            task_id: page.task_id,
                            offset: page.offset,
                            next_offset: page.next_offset,
                            total_output_bytes: Some(page.total_bytes),
                            truncated: page.truncated,
                            data: page.data,
                            events_json: Vec::new(),
                            search: None,
                        }),
                    };
                    if let Err(error) = append_bounded_log_events(&mut resp, &events) {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq,
                            &error,
                        )
                        .await;
                        return Ok(());
                    }
                    send_rpc_reply(transport, noise, route_id, &resp).await?;
                }
                Err(err) => {
                    send_error(
                        transport,
                        noise,
                        route_id,
                        msg.session_id,
                        msg.request_id,
                        seq,
                        &err,
                    )
                    .await;
                }
            }
        }
        MessageBody::TaskCancel(cancel_req) => {
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                Capability::PredefinedAction,
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }
            let Some(orch) = services.task_orchestrator.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no task orchestrator configured",
                );
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            };
            if let Err(err) = orch.get_bound_status(
                cancel_req.task_id,
                msg.session_id,
                controller_device_id,
                task_binding,
            ) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &err,
                )
                .await;
                return Ok(());
            }

            if let Some(tx) = active_task_cancels.get(&cancel_req.task_id) {
                let _ = tx.send(true);
            }
            if let Some(orch) = services.task_orchestrator.as_ref() {
                match orch.get_bound_status(
                    cancel_req.task_id,
                    msg.session_id,
                    controller_device_id,
                    task_binding,
                ) {
                    Ok(task) => {
                        let resp = InnerMessage {
                            session_id: msg.session_id,
                            request_id: msg.request_id,
                            seq,
                            deadline: Utc::now() + Duration::seconds(30),
                            body: MessageBody::TaskStatus(TaskStatusBody {
                                task_id: task.id,
                                state: task.state,
                                exit_code: task.exit_code,
                                evidence: Some(orch.execution_evidence(&task)),
                            }),
                        };
                        send_rpc_reply(transport, noise, route_id, &resp).await?;
                    }
                    Err(err) => {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq,
                            &err,
                        )
                        .await;
                    }
                }
            }
        }
        _ => {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "non-task message routed to task dispatcher",
            ))
        }
    }
    Ok(())
}

const MAX_LOG_WIRE_BYTES: usize = 60 * 1024;
fn append_bounded_log_events(
    message: &mut InnerMessage,
    events: &[devbridge_storage::TaskEvent],
) -> Result<(), DomainError> {
    let mut used = message.encode()?.len();
    let MessageBody::TaskLogsResponse(body) = &mut message.body else {
        return Err(DomainError::new(
            ErrorCode::InternalError,
            "not a log reply",
        ));
    };
    if used > MAX_LOG_WIRE_BYTES {
        return Err(DomainError::new(
            ErrorCode::MessageTooLarge,
            "log page exceeds safe frame",
        ));
    }
    for event in events {
        let wire = serde_json::to_string(event)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode task event"))?;
        let extra = serde_json::to_vec(&wire)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot measure task event"))?
            .len()
            .saturating_add(1);
        if used.saturating_add(extra) > MAX_LOG_WIRE_BYTES {
            if body.events_json.is_empty() {
                return Err(DomainError::new(
                    ErrorCode::MessageTooLarge,
                    "single task event exceeds safe frame; inspect locally",
                ));
            }
            break;
        }
        used = used.saturating_add(extra);
        body.events_json.push(wire);
    }
    Ok(())
}
