//! Authorized file listing and read streams.
use super::*;

pub(super) async fn dispatch(
    msg: InnerMessage,
    context: HostRpcContext<'_>,
    runtime: FileRuntime<'_>,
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
        task_binding: _,
        local_revoke_rx,
        still_admitted,
        command_preauthorized: _,
        peer_fingerprint: _,
    } = context;
    let FileRuntime {
        active_pull,
        active_resumable_pull,
        session_transfers,
    } = runtime;
    match msg.body {
        MessageBody::FileListRequest(fl_req) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileRead)
            {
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
            let Some(scope) = services.file_scope.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no file scope configured",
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
            if let Err(err) = pull::check_root(scope, &fl_req.root_id) {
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
            let deadline = msg
                .deadline
                .min(expires_at)
                .min(authority.session_deadline(msg.session_id)?);
            let page = session_transfers
                .listings
                .page(scope.clone(), fl_req, local_revoke_rx.clone(), deadline)
                .await;
            let page = page.and_then(|page| {
                authority.authorize(msg.session_id, controller_device_id, Capability::FileRead)?;
                if *local_revoke_rx.borrow()
                    || local_revoke_rx.has_changed().is_err()
                    || !still_admitted()
                {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "directory listing no longer authorized",
                    ));
                }
                if Utc::now() >= deadline {
                    return Err(DomainError::new(
                        ErrorCode::Timeout,
                        "directory listing deadline elapsed",
                    ));
                }
                Ok(page)
            });
            match page {
                Ok(page) => {
                    let resp = InnerMessage {
                        session_id: msg.session_id,
                        request_id: msg.request_id,
                        seq,
                        deadline,
                        body: MessageBody::FileListResponse(page),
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
        }
        MessageBody::FilePullOpen(open) => {
            // Clear any prior stream before accepting a new version-bound request.
            *active_resumable_pull = None;
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileRead)
            {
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
            let Some(scope) = services.file_scope.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no file scope configured",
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
            let directory = match session_transfers.check_root(scope, &open.root_id) {
                Ok(mode) => mode,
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
            let opened = if directory {
                pull::PullReader::open_directory_at(scope, &open, local_revoke_rx).await
            } else {
                pull::PullReader::open_at(scope, &open, local_revoke_rx).await
            };
            let reader = match opened {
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
            let pending_read = PendingResumableRead {
                peer: controller_device_id,
                session: msg.session_id,
                root_id: open.root_id.clone(),
                path: open.path.clone(),
                checkpoint: reader.checkpoint(),
                resuming: open.checkpoint.is_some(),
            };
            let approved = !*local_revoke_rx.borrow()
                && still_admitted()
                && authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileRead)
                    .is_ok()
                && (session_transfers.authorizes_file_read(
                    msg.session_id,
                    msg.request_id,
                    pending_read.resuming,
                )? || tokio::select! {
                    biased;
                    _=local_revoke_rx.changed()=>false,
                    value=tokio::time::timeout((expires_at-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)),prompt.approve_resumable_read(&pending_read))=>value.unwrap_or(false),
                });
            if !approved
                || *local_revoke_rx.borrow()
                || !still_admitted()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileRead)
                    .is_err()
            {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable read denied by target owner",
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
            if let Err(err) = reader.validate_source(scope).await {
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
            if *local_revoke_rx.borrow()
                || !still_admitted()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileRead)
                    .is_err()
            {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable read approval no longer active",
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
            let response = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(60),
                body: MessageBody::FilePullOpened(FilePullOpenedBody {
                    path: open.path,
                    checkpoint: reader.checkpoint(),
                }),
            };
            send_encrypted(transport, noise, route_id, &response).await?;
            *active_resumable_pull = Some(reader);
        }
        body @ (MessageBody::FilePullRequest(_) | MessageBody::FilePullRead(_)) => {
            let (mut fp_req, resumable) = match body {
                MessageBody::FilePullRequest(r) => (r, false),
                MessageBody::FilePullRead(r) => (r, true),
                _ => return Ok(()),
            };
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileRead)
            {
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
            let Some(scope) = services.file_scope.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no file scope configured",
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
            let count = fp_req
                .pull_window_chunks
                .unwrap_or(1)
                .clamp(1, transport.file_window_cap());
            let limit = fp_req.limit.clamp(1, REMOTE_FILE_CHUNK_BYTES) as u64;
            for index in 0..count {
                if *local_revoke_rx.borrow()
                    || authority
                        .authorize(msg.session_id, controller_device_id, Capability::FileRead)
                        .is_err()
                {
                    return Ok(());
                }
                let result = if resumable {
                    let result = match active_resumable_pull.as_mut() {
                        Some(reader) => reader.chunk(scope, &fp_req, local_revoke_rx).await,
                        None => Err(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "no approved resumable read stream",
                        )),
                    };
                    if result.as_ref().is_err() || result.as_ref().is_ok_and(|body| body.eof) {
                        *active_resumable_pull = None;
                    }
                    result
                } else {
                    pull::read_chunk(active_pull, scope, &fp_req, local_revoke_rx).await
                };
                match result {
                    Ok(mut body) => {
                        if *local_revoke_rx.borrow()
                            || authority
                                .authorize(
                                    msg.session_id,
                                    controller_device_id,
                                    Capability::FileRead,
                                )
                                .is_err()
                        {
                            return Ok(());
                        }
                        let next = body.offset + (body.total_size - body.offset).min(limit);
                        let remaining = (count - index - 1).min(
                            (body.total_size - next)
                                .div_ceil(limit)
                                .min(u64::from(count)) as u8,
                        );
                        body.window_remaining = fp_req.pull_window_chunks.map(|_| remaining);
                        let response = InnerMessage {
                            session_id: msg.session_id,
                            request_id: msg.request_id,
                            seq: seq + u64::from(index),
                            deadline: Utc::now() + Duration::seconds(60),
                            body: MessageBody::FilePullResponse(body),
                        };
                        send_encrypted_file(
                            transport,
                            noise,
                            route_id,
                            response,
                            fp_req.compact_file_frames == Some(true),
                        )
                        .await?;
                        if remaining == 0 {
                            break;
                        }
                        fp_req.offset = next;
                    }
                    Err(err) => {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq + u64::from(index),
                            &err,
                        )
                        .await;
                        break;
                    }
                }
            }
        }
        _ => {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "non-file message routed to file dispatcher",
            ))
        }
    }
    Ok(())
}
