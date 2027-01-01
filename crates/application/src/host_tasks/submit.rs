//! Target task submission and explicit owner approval.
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
        prompt: _,
        expires_at,
        task_binding,
        peer_fingerprint: _,
        local_revoke_rx,
        still_admitted,
        command_preauthorized,
    } = context;
    let TaskRuntime {
        approved_history: _,
        task_workers,
        active_task_cancels,
    } = runtime;
    match msg.body {
        MessageBody::TaskSubmit(submit) => {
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
            let resolved = match orch.registry().resolve(&submit.action_name, &submit.args) {
                Ok((def, argv)) => (def.clone(), argv),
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
            if let Err(err) = authority.authorize(
                msg.session_id,
                controller_device_id,
                resolved.0.required_capability,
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
            let digest = crate::workflow::submission_digest(
                &submit.action_name,
                &submit.args,
                submit.workflow.as_ref(),
            );
            if !submit.request_digest_sha256.is_empty() && submit.request_digest_sha256 != digest {
                let err = DomainError::new(ErrorCode::RequestConflict, "request digest mismatch");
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
            let (record, outcome) = match orch.register_or_replay_bound(
                controller_device_id,
                msg.session_id,
                msg.request_id,
                &submit.action_name,
                &digest,
                task_workers.len() < 16,
                task_binding,
            ) {
                Ok(v) => v,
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
            // 幂等去重：绝不重复执行同一 request_id
            if outcome == RegistrationOutcome::Deduplicated {
                let record = match orch.get_bound_status(
                    record.id,
                    msg.session_id,
                    controller_device_id,
                    task_binding,
                ) {
                    Ok(value) => value,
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
                let resp = InnerMessage {
                    session_id: msg.session_id,
                    request_id: msg.request_id,
                    seq,
                    deadline: Utc::now() + Duration::seconds(30),
                    body: MessageBody::TaskAccepted(TaskAcceptedBody {
                        task_id: record.id,
                        state: record.state,
                    }),
                };
                send_rpc_reply(transport, noise, route_id, &resp).await?;
                return Ok(());
            }
            // Reuse the exact target-local command grant only for direct
            // registered actions. Workflow steps retain their separate review.
            let preauthorized = command_preauthorized.filter(|end| {
                *end > Utc::now()
                    && submit.workflow.is_none()
                    && services.task_approver.is_some()
                    && resolved.0.required_capability == Capability::PredefinedAction
            });
            let approved = if preauthorized.is_some() {
                true
            } else {
                match services.task_approver.as_ref() {
                    Some(approver) => {
                        tokio::select! {
                            biased;
                            _ = local_revoke_rx.changed() => false,
                            decision = tokio::time::timeout((expires_at - Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)), approver.approve_task(&submit.action_name, &submit.args, resolved.0.is_high_privilege)) => decision.unwrap_or(false),
                        }
                    }
                    None => false,
                }
            };
            if !approved
                || preauthorized.is_some_and(|end| Utc::now() >= end)
                || *local_revoke_rx.borrow()
                || !still_admitted()
                || authority
                    .authorize(
                        msg.session_id,
                        controller_device_id,
                        resolved.0.required_capability,
                    )
                    .is_err()
            {
                let _ = orch.store().transition_state(
                    record.id,
                    record.revision,
                    agentlink_domain::TaskState::Denied,
                    None,
                    Utc::now(),
                );
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "task execution denied by target owner",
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
            let accepted = match orch.store().approve_task(record.id, &digest, Utc::now()) {
                Ok(a) => a,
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
            let running =
                match orch
                    .store()
                    .claim_for_execution(accepted.id, accepted.revision, Utc::now())
                {
                    Ok(r) => r,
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
            let (cancel_tx, cancel_rx) = watch::channel(false);
            active_task_cancels.insert(running.id, cancel_tx);

            let orch_bg = Arc::clone(orch);
            let def_bg = resolved.0;
            let argv_bg = resolved.1;
            let running_bg = running.clone();
            let history = incoming_history::capture(
                msg.session_id,
                msg.request_id,
                agentlink_identity::IncomingAction::TaskStart,
            );
            task_workers.insert(
                running.id,
                tokio::spawn(async move {
                    let cfg = ExecutionConfig {
                        timeout: std::time::Duration::from_secs(def_bg.timeout_seconds.max(1)),
                        ..ExecutionConfig::default()
                    };
                    let result = orch_bg
                        .execute_claimed(
                            &running_bg,
                            &def_bg.program,
                            &argv_bg,
                            def_bg.working_dir.as_deref(),
                            &cfg,
                            cancel_rx,
                        )
                        .await;
                    if let Some(history) = history {
                        match result {
                            Ok(receipt) if receipt.storage_error.is_none() => {
                                history.finish_task(receipt.final_state)
                            }
                            _ => history.finish(agentlink_identity::IncomingOutcome::Unconfirmed),
                        }
                    }
                }),
            );

            let resp = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::TaskAccepted(TaskAcceptedBody {
                    task_id: running.id,
                    state: running.state,
                }),
            };
            send_rpc_reply(transport, noise, route_id, &resp).await?;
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
