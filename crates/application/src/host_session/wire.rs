use super::*;

/// Keep receiving encrypted frames while one admitted request is waiting for
/// local approval or executing bounded native work. Remote revocation and wire
/// loss signal the session-wide revoke watch so the operation's own receiver
/// clone cancels its approval dialog, driver, or native process cleanup. The
/// operation future is allowed to finish its cleanup before this returns.
#[allow(clippy::too_many_arguments)]
pub(super) async fn pump_wire_during<F, T>(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    seq: &mut u64,
    authority: &LocalSessionAuthority,
    session_id: SessionId,
    controller_device_id: DeviceId,
    session_revoke: &watch::Receiver<bool>,
    session_revoke_tx: &watch::Sender<bool>,
    owner_stop: &watch::Receiver<bool>,
    terminal_notice_sent: &mut bool,
    challenge: &mut Option<RequestId>,
    watcher: &Option<crate::connection_watch::ConnectionWatch>,
    prompt: &dyn ApprovalPrompt,
    operation: F,
) -> Result<(T, bool), DomainError>
where
    F: std::future::Future<Output = T>,
{
    let mut operation = Box::pin(operation);
    let mut cancel = session_revoke.clone();
    let mut owner = owner_stop.clone();
    let mut owner_observed = *terminal_notice_sent;
    let mut cancelled = *cancel.borrow();
    let mut peer_revoked = false;
    let mut stream_error: Option<DomainError> = None;
    let mut cleanup_deadline = None;
    loop {
        if cancelled || peer_revoked || stream_error.is_some() {
            cleanup_deadline.get_or_insert_with(|| {
                tokio::time::Instant::now() + std::time::Duration::from_secs(15)
            });
        }
        tokio::select! {
            biased;
            _ = wait_for_revoke(&mut owner), if !owner_observed => {
                owner_observed = true;
                if *owner.borrow() {
                    let _=authority.revoke_session(session_id,"local_owner_stop");
                    let _=session_revoke_tx.send(true);
                    super::terminal_notice(transport,noise,route_id,session_id,seq,terminal_notice_sent,"local_owner_stop").await;
                    cancelled=true;
                    // The caller must not send an ordinary success/error
                    // receipt once the explicit terminal notification wins.
                    peer_revoked=true;
                }
            }
            result = &mut operation => {
                if let Some(error) = stream_error {
                    return Err(error);
                }
                return Ok((result, peer_revoked));
            }
            _ = async {
                if let Some(deadline)=cleanup_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                return Err(stream_error.unwrap_or_else(|| DomainError::new(
                    ErrorCode::SessionRevoked,
                    "operation did not settle after session cancellation",
                )));
            }
            changed = cancel.changed(), if !cancelled => {
                if changed.is_err() || *cancel.borrow() {
                    cancelled = true;
                }
            }
            incoming = recv_encrypted(transport, noise), if !peer_revoked && stream_error.is_none() => {
                let message = match incoming {
                    Ok(message) => message,
                    Err(error) => {
                        stream_error = Some(error);
                        cancelled = true;
                        let _ = session_revoke_tx.send(true);
                        continue;
                    }
                };
                if message.session_id != session_id {
                    *seq += 1;
                    let error = DomainError::new(
                        ErrorCode::Unauthenticated,
                        "request is not bound to the granted session",
                    );
                    send_error(
                        transport,
                        noise,
                        route_id,
                        message.session_id,
                        message.request_id,
                        *seq,
                        &error,
                    )
                    .await;
                    continue;
                }
                match message.body {
                    MessageBody::SessionRevoke(revoke) => {
                        *seq += 1;
                        let _ = authority.revoke_session(message.session_id, &revoke.reason);
                        let _ = session_revoke_tx.send(true);
                        cancelled = true;
                        peer_revoked = true;
                    }
                    MessageBody::SessionPresence(proof) if *challenge == Some(proof) => {
                        match authority.confirm_connected_peer(
                            message.session_id,
                            controller_device_id,
                            noise.remote_public_key(),
                        ) {
                            Ok(live_until) => {
                                *seq += 1;
                                let next = RequestId::new();
                                let acknowledgement = InnerMessage {
                                    session_id: message.session_id,
                                    request_id: message.request_id,
                                    seq: *seq,
                                    deadline: Utc::now() + Duration::seconds(30),
                                    body: MessageBody::SessionPresenceAck(
                                        agentlink_protocol::PresenceAck {
                                            target_paused: Some(prompt.operation_gate().is_some_and(HostOperationGate::is_paused)),
                                            next_challenge: next,
                                            live_until,
                                        },
                                    ),
                                };
                                if let Err(error) =
                                    send_encrypted(transport, noise, route_id, &acknowledgement)
                                        .await
                                {
                                    stream_error = Some(error);
                                    cancelled = true;
                                    let _ = session_revoke_tx.send(true);
                                } else {
                                    *challenge = Some(next);
                                    if let Some(watcher) = watcher {
                                        watcher.proved(live_until);
                                    }
                                    prompt.connection_proved(message.session_id, live_until);
                                }
                            }
                            Err(error) => {
                                stream_error = Some(error);
                                cancelled = true;
                                let _ = session_revoke_tx.send(true);
                            }
                        }
                    }
                    MessageBody::SessionPresence(_) => {
                        stream_error = Some(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "invalid or stale peer presence proof",
                        ));
                        cancelled = true;
                        let _ = session_revoke_tx.send(true);
                    }
                    _ => {
                        // Controller RPCs are serialized per session. Never let a
                        // queued request starve a revoke frame behind it.
                        *seq += 1;
                        let error = DomainError::new(
                            ErrorCode::RequestConflict,
                            "another session operation is awaiting approval or cleanup",
                        );
                        send_error(
                            transport,
                            noise,
                            route_id,
                            message.session_id,
                            message.request_id,
                            *seq,
                            &error,
                        )
                        .await;
                    }
                }
            }
        }
    }
}
