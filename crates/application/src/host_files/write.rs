//! Version-bound file offers, writes, durable ACKs and commit.
use super::*;
fn accepted_window(request: Option<u8>, max: u8) -> Option<u8> {
    request.map(|n| n.min(max)).filter(|n| *n >= 2)
}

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
        task_binding,
        local_revoke_rx,
        still_admitted,
        command_preauthorized: _,
        peer_fingerprint: _,
    } = context;
    let FileRuntime {
        active_pull: _,
        active_resumable_pull: _,
        session_transfers,
    } = runtime;
    match msg.body {
        MessageBody::TransferOffer(offer) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)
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
            let Some(mgr) = services.transfer_manager.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no transfer manager configured",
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
            if let Err(err) = pull::check_root(mgr.scope(), &offer.root_id) {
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
            let proposal = TransferOffer {
                transfer_id: offer.transfer_id,
                relative_path: offer.relative_path,
                expected_size: offer.size_bytes,
                expected_sha256: offer.sha256,
            };
            let manager = mgr.clone();
            let proposed = proposal.clone();
            let preview = match crate::file_io::run(move || manager.preview(&proposed)).await {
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
            if *local_revoke_rx.borrow() || !still_admitted() {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "upload revoked during preview",
                ));
            }
            authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)?;
            if !offer.preview_only {
                let approved = session_transfers.authorizes_file_write(
                    &preview,
                    msg.session_id,
                    msg.request_id,
                    false,
                )? || tokio::select! {
                    biased;
                    _ = local_revoke_rx.changed() => false,
                    value = tokio::time::timeout((expires_at - Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)), prompt.approve_file_write(controller_device_id, msg.session_id, &offer.root_id, &preview)) => value.unwrap_or(false),
                };
                if !approved
                    || *local_revoke_rx.borrow()
                    || !still_admitted()
                    || authority
                        .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                        .is_err()
                {
                    let err = DomainError::new(
                        ErrorCode::PermissionDenied,
                        "file write denied by target owner",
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
                match crate::file_io::PreparedOffer::new(
                    mgr.clone(),
                    proposal,
                    local_revoke_rx.clone(),
                )
                .await
                {
                    Ok(current)
                        if current.preview == preview
                            && !*local_revoke_rx.borrow()
                            && still_admitted() =>
                    {
                        authority.authorize(
                            msg.session_id,
                            controller_device_id,
                            Capability::FileWrite,
                        )?;
                        current.adopt();
                        session_transfers.resources.insert(
                            offer.transfer_id,
                            OwnedTransfer::SessionOnly {
                                offer: TransferOffer {
                                    transfer_id: offer.transfer_id,
                                    relative_path: preview.relative_path.clone(),
                                    expected_size: preview.incoming_size,
                                    expected_sha256: preview.incoming_sha256.clone(),
                                },
                                existing_sha256: preview.existing_sha256.clone(),
                                root_sha256: root_digest(mgr.scope()),
                            },
                        );
                        if let Some(cap) =
                            accepted_window(offer.upload_window_chunks, transport.file_window_cap())
                        {
                            session_transfers
                                .upload_windows
                                .insert(offer.transfer_id, (cap, 0));
                        }
                    }
                    Ok(current) => {
                        let err = current.discard().await.err().unwrap_or_else(|| {
                            DomainError::new(
                                ErrorCode::RequestConflict,
                                "file changed after owner approval",
                            )
                        });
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
            let resp = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::TransferOfferAck(TransferOfferAckBody {
                    transfer_id: offer.transfer_id,
                    target_exists: preview.target_exists,
                    existing_size: preview.existing_size,
                    existing_sha256: preview.existing_sha256,
                    confirmed_offset: 0,
                    upload_window_chunks: if offer.preview_only {
                        accepted_window(offer.upload_window_chunks, transport.file_window_cap())
                    } else {
                        session_transfers
                            .upload_windows
                            .get(&offer.transfer_id)
                            .map(|(cap, _)| *cap)
                    },
                    compact_file_frames: (offer.compact_file_frames == Some(true)).then_some(true),
                }),
            };
            send_encrypted(transport, noise, route_id, &resp).await?;
        }
        operation @ (MessageBody::TransferResumableOffer(_) | MessageBody::TransferResume(_)) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)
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
            let (offer, resuming) = match operation {
                MessageBody::TransferResumableOffer(offer) => (offer, false),
                MessageBody::TransferResume(offer) => (offer, true),
                _ => {
                    let err = DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid resumable file operation",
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
            let (Some(mgr), Some(journal), Some(scope)) = (
                services.transfer_manager.as_ref(),
                services.transfer_journal.as_ref(),
                services.file_scope.as_ref(),
            ) else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "private resumable file journal is not configured",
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
            if !mgr.supports_durable_resume() || offer.preview_only {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "durable resumable file writes unavailable",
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
            let directory = match session_transfers.check_root(scope, &offer.root_id) {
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
            let root_hash = root_digest(scope);
            let proposal = TransferOffer {
                transfer_id: offer.transfer_id,
                relative_path: offer.relative_path.clone(),
                expected_size: offer.size_bytes,
                expected_sha256: offer.sha256.clone(),
            };
            let unavailable = || {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable transfer unavailable for this authenticated grant",
                )
            };
            // Resolve private owner binding before reading any shared metadata or
            // showing any destination details. Exact prior request only.
            let prior = if resuming {
                let store = journal.clone();
                let id = offer.transfer_id;
                let binding = task_binding.clone();
                let root = root_hash.clone();
                match crate::file_io::run(move || {
                    store.lookup_resume_grant(id, controller_device_id, &binding, &root)
                })
                .await
                {
                    Ok(Some(g))
                        if g.root_id == offer.root_id
                            && g.relative_path == offer.relative_path
                            && g.expected_size == offer.size_bytes
                            && g.expected_sha256 == offer.sha256 =>
                    {
                        Some(g)
                    }
                    Ok(_) => {
                        send_error(
                            transport,
                            noise,
                            route_id,
                            msg.session_id,
                            msg.request_id,
                            seq,
                            &unavailable(),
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
            } else {
                None
            };
            if session_transfers.resources.contains_key(&offer.transfer_id) {
                send_error(
                    transport,
                    noise,
                    route_id,
                    msg.session_id,
                    msg.request_id,
                    seq,
                    &unavailable(),
                )
                .await;
                return Ok(());
            }
            let manager = mgr.clone();
            let proposed = proposal.clone();
            let id = offer.transfer_id;
            let snapshot = crate::file_io::run(move || {
                if resuming {
                    if manager.is_directory_transfer(id)? != directory {
                        return Err(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "transfer entry kind mismatch",
                        ));
                    }
                    manager
                        .verified_resume_snapshot(id)
                        .map(|(c, p)| (Some(c), p))
                } else if directory {
                    manager.preview_directory(&proposed).map(|p| (None, p))
                } else {
                    manager.preview(&proposed).map(|p| (None, p))
                }
            })
            .await;
            let (checkpoint, preview) = match snapshot {
                Ok((Some(c), p))
                    if prior.as_ref().is_some_and(|g| {
                        c.relative_path == g.relative_path
                            && c.expected_sha256 == g.expected_sha256
                            && c.expected_size == g.expected_size
                            && c.existing_sha256 == g.existing_sha256
                            && p.existing_sha256 == g.existing_sha256
                    }) =>
                {
                    (Some(c), p)
                }
                Ok((None, p)) if prior.is_none() => (None, p),
                result => {
                    let err = if resuming {
                        unavailable()
                    } else {
                        result.err().unwrap_or_else(unavailable)
                    };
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
            let confirmed_offset = checkpoint.as_ref().map_or(0, |c| c.confirmed_offset);
            let prefix_sha256 = checkpoint.as_ref().map_or_else(
                || hex::encode(Sha256::digest([])),
                |c| c.prefix_sha256.clone(),
            );
            let pending_write = PendingResumableWrite {
                peer: controller_device_id,
                session: msg.session_id,
                root_id: offer.root_id.clone(),
                transfer_id: offer.transfer_id,
                preview: preview.clone(),
                confirmed_offset,
                prefix_sha256: prefix_sha256.clone(),
                resuming,
            };
            // Disk verification may outlive a pause, revocation or lease. Do not
            // record a session-approved decision or show a prompt after it ended.
            let approved = !*local_revoke_rx.borrow()
                && still_admitted()
                && authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                    .is_ok()
                && ((!directory || session_transfers.write_consent == FileWriteConsent::Scoped)
                    && session_transfers.authorizes_file_write(
                        &preview,
                        msg.session_id,
                        msg.request_id,
                        resuming,
                    )?
                    || tokio::select! {
                        biased;
                        _=local_revoke_rx.changed()=>false,
                        value=tokio::time::timeout((expires_at-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)),prompt.approve_resumable_write(&pending_write))=>value.unwrap_or(false),
                    });
            if !approved
                || *local_revoke_rx.borrow()
                || !still_admitted()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                    .is_err()
            {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable write denied by target owner",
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
            // Recheck the approved snapshot and its exact prefix after UI latency.
            let grant = if let Some(previous) = prior {
                let manager = mgr.clone();
                let snapshot =
                    crate::file_io::run(move || manager.verified_resume_snapshot(id)).await;
                if !snapshot.is_ok_and(|(c, p)| Some(&c) == checkpoint.as_ref() && p == preview) {
                    let err = DomainError::new(
                        ErrorCode::RequestConflict,
                        "staging or destination changed after resume approval",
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
                if *local_revoke_rx.borrow()
                    || !still_admitted()
                    || authority
                        .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                        .is_err()
                {
                    let err = DomainError::new(
                        ErrorCode::PermissionDenied,
                        "resume approval no longer active",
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
                match journal.adopt_transfer_grant(&previous, task_binding) {
                    Ok(g) => g,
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
                let prepared = match crate::file_io::PreparedOffer::new_kind(
                    mgr.clone(),
                    proposal,
                    local_revoke_rx.clone(),
                    directory,
                )
                .await
                {
                    Ok(current) if current.preview == preview => current,
                    Ok(current) => {
                        let err = current.discard().await.err().unwrap_or_else(|| {
                            DomainError::new(
                                ErrorCode::RequestConflict,
                                "destination changed after resumable write approval",
                            )
                        });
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
                };
                if *local_revoke_rx.borrow()
                    || !still_admitted()
                    || authority
                        .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                        .is_err()
                {
                    let err = prepared.discard().await.err().unwrap_or_else(|| {
                        DomainError::new(
                            ErrorCode::PermissionDenied,
                            "resumable approval no longer active",
                        )
                    });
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
                let new = TransferGrant {
                    transfer_id: offer.transfer_id,
                    peer_id: controller_device_id,
                    binding: task_binding.clone(),
                    root_sha256: root_hash,
                    root_id: offer.root_id,
                    relative_path: offer.relative_path,
                    expected_size: offer.size_bytes,
                    expected_sha256: offer.sha256,
                    existing_sha256: preview.existing_sha256.clone(),
                    state: TransferGrantState::Staged,
                    revision: 1,
                    expires_at_epoch: Utc::now().timestamp() + 24 * 60 * 60,
                };
                if let Err(err) = journal.register_transfer_grant(&new) {
                    let err = prepared.discard().await.err().unwrap_or(err);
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
                prepared.adopt();
                new
            };
            session_transfers
                .resources
                .insert(grant.transfer_id, OwnedTransfer::Durable(grant));
            if let Some(cap) =
                accepted_window(offer.upload_window_chunks, transport.file_window_cap())
            {
                session_transfers
                    .upload_windows
                    .insert(offer.transfer_id, (cap, confirmed_offset));
            }
            if *local_revoke_rx.borrow()
                || !still_admitted()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                    .is_err()
            {
                let _ = session_transfers
                    .stop_one(offer.transfer_id, TransferRetention::Discard)
                    .await;
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable approval no longer active",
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
            let resp = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::TransferResumeAck(TransferResumeAckBody {
                    offer: TransferOfferAckBody {
                        transfer_id: offer.transfer_id,
                        target_exists: preview.target_exists,
                        existing_size: preview.existing_size,
                        existing_sha256: preview.existing_sha256,
                        confirmed_offset,
                        upload_window_chunks: session_transfers
                            .upload_windows
                            .get(&offer.transfer_id)
                            .map(|(cap, _)| *cap),
                        compact_file_frames: (offer.compact_file_frames == Some(true))
                            .then_some(true),
                    },
                    prefix_sha256,
                }),
            };
            send_encrypted(transport, noise, route_id, &resp).await?;
        }
        MessageBody::TransferSuspend(suspend) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)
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
            if !session_transfers
                .resources
                .get(&suspend.transfer_id)
                .is_some_and(|resource| resource.grant().is_some())
            {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "resumable transfer is not approved for this session",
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
            let Some(mgr) = services.transfer_manager.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "transfer manager unavailable",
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
            let manager = mgr.clone();
            let id = suspend.transfer_id;
            let c = match crate::file_io::run(move || manager.verified_checkpoint(id)).await {
                Ok(c) => c,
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
            if *local_revoke_rx.borrow()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                    .is_err()
                || !session_transfers
                    .resources
                    .get(&suspend.transfer_id)
                    .and_then(OwnedTransfer::grant)
                    .is_some_and(|g| g.expires_at_epoch > Utc::now().timestamp())
            {
                let _ = session_transfers
                    .stop_one(suspend.transfer_id, TransferRetention::Discard)
                    .await;
                let err = DomainError::new(
                    ErrorCode::SessionExpired,
                    "transfer retention or authorization expired",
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
            if let Err(err) = session_transfers
                .finish_one(suspend.transfer_id, TransferGrantState::Suspended)
                .await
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
            let resp = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::TransferSuspendAck(TransferSuspendAckBody {
                    transfer_id: suspend.transfer_id,
                    confirmed_offset: c.confirmed_offset,
                    prefix_sha256: c.prefix_sha256,
                }),
            };
            send_encrypted(transport, noise, route_id, &resp).await?;
        }
        MessageBody::TransferChunk(chunk) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)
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
            let Some(mgr) = services.transfer_manager.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no transfer manager configured",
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
            if !session_transfers.resources.contains_key(&chunk.transfer_id) {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "transfer is not approved for this session",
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
            let raw = chunk.data;
            // Already decoded at the protocol boundary; no application Base64 step.
            let decode_us = 0;
            let (live, offset, raw, decode_us, memory) = if let Some(part) = chunk.window {
                let (cap, durable_offset) = session_transfers
                    .upload_windows
                    .get(&chunk.transfer_id)
                    .copied()
                    .ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::ProtocolViolation,
                            "upload window was not negotiated",
                        )
                    })?;
                let confirmed = if session_transfers.pending_upload.is_none() {
                    Some(durable_offset)
                } else {
                    None
                };
                match upload_window::collect(
                    &mut session_transfers.pending_upload,
                    cap,
                    confirmed,
                    upload_window::WindowFragment {
                        request_id: msg.request_id,
                        transfer_id: chunk.transfer_id,
                        offset: chunk.offset,
                        seq: msg.seq,
                        part,
                        raw,
                        decode_us,
                    },
                )? {
                    Some(complete) => (
                        complete.live,
                        complete.offset,
                        complete.data,
                        complete.decode_us,
                        complete.memory,
                    ),
                    None => return Ok(()),
                }
            } else {
                let live = crate::transfer_memory_metrics::RecvLiveGuard::new(raw.len());
                let memory = crate::file_window_memory::reserve_target(raw.len())?;
                (live, chunk.offset, raw, decode_us, memory)
            };
            if *local_revoke_rx.borrow()
                || authority
                    .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                    .is_err()
            {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "upload revoked before durability checkpoint",
                ));
            }
            let manager = mgr.clone();
            let revoke = local_revoke_rx.clone();
            let auth = authority.clone();
            let id = chunk.transfer_id;
            let sid = msg.session_id;
            let outcome = crate::file_io::run(move || {
                let _live = live;
                let _memory = memory;
                manager.write_chunk_checked(id, offset, &raw, || {
                    if *revoke.borrow() || revoke.has_changed().is_err() {
                        return Err(DomainError::new(
                            ErrorCode::SessionRevoked,
                            "upload revoked during file I/O",
                        ));
                    }
                    auth.authorize(sid, controller_device_id, Capability::FileWrite)
                })
            })
            .await;
            match outcome {
                Ok((confirmed_offset, timing)) => {
                    if let Some((_, saved)) = session_transfers.upload_windows.get_mut(&id) {
                        *saved = confirmed_offset;
                    }
                    // Complete at most the already negotiated group if the
                    // lane died during delivery. No later group (even from a
                    // different approved transfer) may retain a wide cap.
                    let live_cap = transport.file_window_cap();
                    for (cap, _) in session_transfers.upload_windows.values_mut() {
                        *cap = (*cap).min(live_cap);
                    }
                    if *local_revoke_rx.borrow()
                        || authority
                            .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                            .is_err()
                    {
                        return Err(DomainError::new(
                            ErrorCode::SessionRevoked,
                            "upload revoked before cumulative confirmation",
                        ));
                    }
                    let resp = InnerMessage {
                        session_id: msg.session_id,
                        request_id: msg.request_id,
                        seq,
                        deadline: Utc::now() + Duration::seconds(60),
                        body: MessageBody::TransferChunkAck(TransferChunkAckBody {
                            transfer_id: chunk.transfer_id,
                            confirmed_offset,
                            timing: Some(agentlink_protocol::TransferChunkTiming {
                                decode_us,
                                validation_us: timing.validation_us,
                                data_write_sync_us: timing.data_write_sync_us,
                                prefix_hash_us: timing.prefix_hash_us,
                                checkpoint_sync_us: timing.checkpoint_sync_us,
                            }),
                        }),
                    };
                    send_encrypted(transport, noise, route_id, &resp).await?;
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
        MessageBody::TransferCommit(commit) => {
            if let Err(err) =
                authority.authorize(msg.session_id, controller_device_id, Capability::FileWrite)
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
            let Some(mgr) = services.transfer_manager.as_ref() else {
                let err = DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "target host has no transfer manager configured",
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
            if session_transfers
                .resources
                .get(&commit.transfer_id)
                .map(OwnedTransfer::expected_sha256)
                != Some(commit.sha256.as_str())
            {
                let err = DomainError::new(
                    ErrorCode::PermissionDenied,
                    "commit does not match an approved transfer",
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
            let committed_offer = session_transfers.resources.get(&commit.transfer_id).map(|owned| owned.binding().0);
            let commit_mgr = mgr.clone();
            let commit_auth = authority.clone();
            let revoke = local_revoke_rx.clone();
            let session_id = msg.session_id;
            let transfer_id = commit.transfer_id;
            let outcome = tokio::task::spawn_blocking(move || {
                commit_mgr.commit_checked(transfer_id, || {
                    if *revoke.borrow() || revoke.has_changed().is_err() {
                        return Err(DomainError::new(
                            ErrorCode::SessionRevoked,
                            "local owner stopped before file installation",
                        ));
                    }
                    commit_auth.authorize(session_id, controller_device_id, Capability::FileWrite)
                })
            })
            .await
            .unwrap_or_else(|_| {
                Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "commit worker outcome unconfirmed",
                ))
            });
            match outcome {
                Ok(sha256) => {
                    if let Err(err) = session_transfers
                        .finish_one(commit.transfer_id, TransferGrantState::Committed)
                        .await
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
                    if let Some(offer) = committed_offer {
                        crate::incoming_history::committed_file(msg.session_id, msg.request_id, &offer.relative_path, offer.expected_size);
                    }
                    let resp = InnerMessage {
                        session_id: msg.session_id,
                        request_id: msg.request_id,
                        seq,
                        deadline: Utc::now() + Duration::seconds(60),
                        body: MessageBody::TransferCommitAck(TransferCommitAckBody {
                            transfer_id: commit.transfer_id,
                            sha256,
                        }),
                    };
                    send_encrypted(transport, noise, route_id, &resp).await?;
                }
                Err(err) => {
                    let err = if session_transfers
                        .resources
                        .contains_key(&commit.transfer_id)
                    {
                        let state = if matches!(
                            err.code(),
                            ErrorCode::SessionRevoked
                                | ErrorCode::SessionExpired
                                | ErrorCode::PermissionDenied
                        ) {
                            TransferGrantState::Aborted
                        } else {
                            TransferGrantState::Unknown
                        };
                        // A failed CAS or uncertain staging teardown must never
                        // be masked by deleting the same ID without ownership proof.
                        match session_transfers.abort_one(commit.transfer_id, state).await {
                            Ok(()) => err,
                            Err(cleanup) => cleanup,
                        }
                    } else {
                        err
                    };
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
        MessageBody::TransferAbort(abort) => {
            if authority
                .authorize(msg.session_id, controller_device_id, Capability::FileWrite)
                .is_ok()
                && session_transfers.resources.contains_key(&abort.transfer_id)
            {
                let _ = session_transfers
                    .stop_one(abort.transfer_id, TransferRetention::Discard)
                    .await;
            }
        }
        _ => {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "non-file message routed to file dispatcher",
            ));
        }
    }
    Ok(())
}
