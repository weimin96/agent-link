//! Host invite, authenticated owner approval, dispatch, and cleanup.
use super::*;
mod info;
mod output_grant;
mod wire;
use crate::host_files::{SessionTransfers, TransferRetention};
use crate::host_rpc::HostRpcContext;
use session_confirmation::OWNER_APPROVAL_SECONDS;
use wire::pump_wire_during;

/// Every owner independently supplies its cleanup receipt. A session is not
/// successfully stopped while any resource has an unconfirmed outcome. Keep
/// the original single-resource error; when several fail, identify each owner
/// without exposing resource contents or substituting a success receipt.
fn resource_cleanup_result<const N: usize>(
    results: [(&'static str, Result<(), DomainError>); N],
) -> Result<(), DomainError> {
    let mut failures = results
        .into_iter()
        .filter_map(|(resource, result)| result.err().map(|error| (resource, error)));
    let Some((first, first_error)) = failures.next() else {
        return Ok(());
    };
    let Some((second, _)) = failures.next() else {
        return Err(first_error);
    };
    let mut owners = vec![first, second];
    owners.extend(failures.map(|(resource, _)| resource));
    Err(DomainError::new(
        ErrorCode::StateUnknown,
        format!("resource cleanup unconfirmed: {}", owners.join(", ")),
    ))
}

#[cfg(test)]
mod lifecycle_cleanup_tests {
    use super::*;
    #[test]
    fn cleanup_only_confirms_when_every_owner_has_confirmed() {
        assert!(resource_cleanup_result([("terminal", Ok(())), ("network", Ok(()))]).is_ok());
        let err = resource_cleanup_result([
            ("terminal", Ok(())),
            (
                "network",
                Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "worker cleanup unconfirmed",
                )),
            ),
        ])
        .expect_err("unknown owner cannot confirm overall stop");
        assert_eq!(err.code(), ErrorCode::StateUnknown);
        assert_eq!(err.message(), "worker cleanup unconfirmed");
    }
    #[test]
    fn multiple_unknown_owners_are_reported_without_claiming_success() {
        let err = resource_cleanup_result([
            (
                "terminal",
                Err(DomainError::new(ErrorCode::StateUnknown, "first")),
            ),
            ("transfer", Ok(())),
            (
                "browser",
                Err(DomainError::new(ErrorCode::StateUnknown, "second")),
            ),
        ])
        .expect_err("multiple unconfirmed owners");
        assert_eq!(err.code(), ErrorCode::StateUnknown);
        assert_eq!(
            err.message(),
            "resource cleanup unconfirmed: terminal, browser"
        );
    }
}

/// Publish only a public slot selector and independent route-management credential.
pub async fn prepare_host_invite(
    config: &HostSessionConfig,
    target_identity: &DeviceIdentity,
) -> Result<PreparedHostInvite, DomainError> {
    let code = generate_invite_code();
    prepare_code_invite(config, target_identity, code, PairingKind::Short).await
}
async fn prepare_code_invite(
    config: &HostSessionConfig,
    target_identity: &DeviceIdentity,
    invite_code: Redacted<String>,
    kind: PairingKind,
) -> Result<PreparedHostInvite, DomainError> {
    ensure_network_allowed(config.policy)?;
    let target = target_identity.device_id;
    let client = RelayHttpClient::new(&config.relay_url)?
        .with_stun_endpoint(config.stun_endpoint.clone())?
        .with_turn(config.turn_config.clone())?
        .with_pairing_metadata();
    let publisher = agentlink_identity::SqliteCredentialStore::generate_publisher()?;
    let created = client
        .arm_pake_invite(target, publisher.expose(), config.invite_ttl_seconds)
        .await?;
    let pairing_auth = Arc::new(PairingCredentials::new(target));
    let provision = async {
        pairing_auth
            .set(
                kind,
                invite_code.expose(),
                created.expires_at.min(
                    Utc::now()
                        + Duration::seconds(config.invite_ttl_seconds.unwrap_or(600).clamp(1, 600)),
                ),
            )
            .await?;
        client
            .set_invite_alias(
                target,
                created.route_id,
                publisher.expose(),
                kind == PairingKind::Long,
                Some(kind.tag()),
                None,
            )
            .await
    }
    .await;
    if let Err(error) = provision {
        let _ = client
            .disarm_remembered_invite(target, publisher.expose(), created.route_id)
            .await;
        return Err(error);
    }
    Ok(PreparedHostInvite {
        pairing_auth,
        mailbox: created.mailbox_credential,
        network_lane_credential: created.network_lane_credential,
        target_device_id: target,
        route_id: created.route_id,
        invite_code,
        local_fingerprint: target_identity.fingerprint(),
    })
}
/// 第二步：目标端在指定 `route_id` 上等待主控端握手、本地审批并响应已授权只读查询，
/// 直至收到本地撤销信号或主控端断开。所有等待阶段均响应本地撤销信号（P0-06）。
#[allow(clippy::too_many_arguments)]
pub async fn serve_host_session(
    config: &HostSessionConfig,
    target_identity: &DeviceIdentity,
    route: (
        RouteId,
        agentlink_transport::MailboxCredential,
        Arc<PairingCredentials>,
    ),
    prompt: &dyn ApprovalPrompt,
    clock: Arc<dyn Clock>,
    audit: Arc<dyn AuditSink>,
    local_revoke_rx: watch::Receiver<bool>,
) -> Result<(), DomainError> {
    serve_host_session_with_services(
        config,
        target_identity,
        (route.0, route.1),
        prompt,
        clock,
        audit,
        local_revoke_rx,
        HostServices {
            pairing_auth: Some(route.2),
            ..HostServices::default()
        },
    )
    .await
}

/// 完整版目标端服务入口：在只读诊断之上挂载任务编排器与单任务本地审批器（Phase 2）。
#[allow(clippy::too_many_arguments)]
pub async fn serve_host_session_with_services(
    config: &HostSessionConfig,
    target_identity: &DeviceIdentity,
    route: (RouteId, agentlink_transport::MailboxCredential),
    prompt: &dyn ApprovalPrompt,
    clock: Arc<dyn Clock>,
    audit: Arc<dyn AuditSink>,
    mut local_revoke_rx: watch::Receiver<bool>,
    services: HostServices,
) -> Result<(), DomainError> {
    ensure_network_allowed(config.policy)?;
    if *local_revoke_rx.borrow() {
        return Ok(());
    }
    let pairing_auth = services.pairing_auth.as_ref().ok_or_else(|| {
        DomainError::new(ErrorCode::Unauthenticated, "本次邀请没有端到端认证凭据")
    })?;
    let started_at = Instant::now();
    let (route_id, mailbox) = route;
    let client = RelayHttpClient::new(&config.relay_url)?
        .with_stun_endpoint(config.stun_endpoint.clone())?
        .with_turn(config.turn_config.clone())?
        .with_mailbox(mailbox);
    let authority = Arc::new(LocalSessionAuthority::new(clock, audit.clone()));

    // 初始等待主控端发来 Noise msg1（使用 HTTPS 或 WSS 接收首条消息并获知主控 DeviceId）
    // 注意：先以占位 peer 建立接收，收到 msg1 后再绑定真实的 controller_device_id 发送回包。
    let placeholder_peer = DeviceId::new();
    let (ingress, _) = connect_with_policy(
        &client,
        config.policy,
        config.preference,
        route_id,
        target_identity.device_id,
        placeholder_peer,
    )
    .await?;

    let Some(env1) = tokio::time::timeout(
        std::time::Duration::from_secs(
            u64::try_from(config.invite_ttl_seconds.unwrap_or(600).clamp(1, 600)).unwrap_or(600),
        ),
        recv_next_cancellable(&*ingress, &mut local_revoke_rx),
    )
    .await
    .unwrap_or(Ok(None))?
    else {
        let _ = ingress.close().await;
        return Ok(());
    };
    if let Some(claimed) = &services.invitation_claimed {
        claimed.store(true, std::sync::atomic::Ordering::Release);
        // Keep the pending status truthful before proof, without spending the
        // local password or making a target approval visible.
        prompt.invitation_consumed();
    }
    // 同步通过 HTTP 确认移除 env1，避免切换连接前 WS 异步 ack 尚未落盘导致重投
    let _ = client
        .ack_envelope(route_id, target_identity.device_id, env1.message_id)
        .await;
    let preauth_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    let raw1 = decode_payload(&env1)?;
    let mut responder = NoiseResponder::new(target_identity)?;
    let peer_id_bytes = responder.read_msg1(&raw1)?;
    let controller_device_id = pairing_metadata::parse_first_message(&peer_id_bytes)?;
    let _ = ingress.close().await;

    if *local_revoke_rx.borrow() {
        return Ok(());
    }

    // 绑定真实对端 DeviceId 建立双向传输；占位 ingress 不携带私有授权。
    let credential = if config.policy.allows_remote_tools()
        && config.preference != TransportPreference::HttpsOnly
        && config
            .allowed_capabilities
            .contains(&Capability::NetworkForward)
    {
        services.network_lane_credential.as_ref()
    } else {
        None
    };
    let client = client.with_network_lane_credential(credential);
    let (transport, _) = connect_with_policy(
        &client,
        config.policy,
        config.preference,
        route_id,
        target_identity.device_id,
        controller_device_id,
    )
    .await?;

    let m2 = responder.write_msg2(target_identity.device_id.to_string().as_bytes())?;
    transport.send(wrap_envelope(route_id, &m2)).await?;

    let Some(env3) = tokio::time::timeout_at(
        preauth_deadline,
        recv_next_cancellable(&*transport, &mut local_revoke_rx),
    )
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "连接认证超时"))??
    else {
        let _ = transport.close().await;
        return Ok(());
    };
    let raw3 = decode_payload(&env3)?;
    let (p3, noise) = responder.read_msg3_and_finish(&raw3)?;
    if !p3.is_empty() {
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "unexpected payload before code authentication",
        ));
    }
    if *local_revoke_rx.borrow() {
        let _ = transport.close().await;
        return Ok(());
    }
    let authenticated = tokio::select! {biased;
        _=wait_for_revoke(&mut local_revoke_rx)=>{let _=transport.close().await;return Ok(());}
        result=tokio::time::timeout_at(preauth_deadline,pairing_auth::owner(&*transport,&noise,route_id,controller_device_id,target_identity.device_id,pairing_auth))=>
            result.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::Timeout,"连接认证超时"))),
    };
    let proof = match authenticated {
        Ok(value) => value,
        Err(error) => {
            let _ = transport.close().await;
            return Err(error);
        }
    };
    let alias = prompt
        .current_device_alias()
        .and_then(|alias| agentlink_domain::device_name(&alias).ok())
        .unwrap_or_else(|| config.device_alias.clone());
    let mut peer_metadata = tokio::select! {biased;
        _=wait_for_revoke(&mut local_revoke_rx)=>{let _=transport.close().await;return Ok(());}
        data=tokio::time::timeout(std::time::Duration::from_secs(10),pairing_auth::metadata(
            &*transport,&noise,route_id,proof.kind(),false,target_identity.device_id,controller_device_id,&alias,None))=>
                data.map_err(|_|DomainError::new(ErrorCode::Timeout,"设备信息交换超时"))??,
    };
    if let Some(address) = peer_metadata.public_address {
        // The sender's authenticated assertion is not a relay directory proof.
        // Resolve the existing mapping, bounded separately, and display only on
        // an exact UUID match. No allocation or new network permission.
        if !tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.resolve_device_address(&address.to_string()),
        )
        .await
        .is_ok_and(|result| result.is_ok_and(|id| id == controller_device_id))
        {
            peer_metadata.public_address = None;
        }
    }

    let received = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        recv_encrypted_cancellable(&*transport, &noise, &mut local_revoke_rx),
    )
    .await;
    let Some(req_msg) = received.unwrap_or(Ok(None))? else {
        let _ = transport.close().await;
        return Ok(());
    };
    if matches!(&req_msg.body, MessageBody::SessionRevoke(_)) {
        let _ = transport.close().await;
        return Ok(());
    }
    let MessageBody::SessionRequest(req_body) = req_msg.body else {
        let _ = transport.close().await;
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "expected session.request after handshake",
        ));
    };

    if req_body.requester_device_id != controller_device_id {
        let _ = transport.close().await;
        return Err(DomainError::new(
            ErrorCode::IdentityChanged,
            "requester device ID changed after handshake",
        ));
    }
    let requester_alias = agentlink_domain::device_name(&req_body.requester_alias)
        .unwrap_or_else(|_| "未命名设备".to_owned());
    if peer_metadata
        .alias
        .as_ref()
        .is_some_and(|alias| alias != &requester_alias)
    {
        let _ = transport.close().await;
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "requester alias changed after handshake",
        ));
    }
    proof.claim(pairing_auth)?;
    if let Some(used) = &services.invitation_used {
        used.store(true, std::sync::atomic::Ordering::Release);
        prompt.invitation_consumed();
    }
    let mut allowed_here = config.allowed_capabilities.clone();
    if services.terminal_config.is_none()
        || services.terminal_audit.is_none()
        || !transport.capabilities().supports_pty
        || !transport.capabilities().supports_realtime_push
        || transport.capabilities().mode != TransportMode::Wss
    {
        allowed_here.remove(&Capability::FullTerminal);
    }
    if (services.browser.is_none() && services.browser_owner_factory.is_none())
        || !config.policy.allows_remote_tools()
    {
        allowed_here.remove(&Capability::Browser);
    }
    if (services.computer.is_none() && services.computer_owner_factory.is_none())
        || !config.policy.allows_remote_tools()
    {
        allowed_here.remove(&Capability::Computer);
    }
    if services.network_lane_credential.is_none()
        || !config.policy.allows_remote_tools()
        || transport.capabilities().mode != TransportMode::Wss
    {
        allowed_here.remove(&Capability::NetworkForward);
    }
    // A review handshake is not a NetworkForward grant. Only a target-local
    // policy supporting this lane and a bilateral negotiated request can expose
    // later exact-scope approval, after this session becomes active.
    let scoped_network_reviews =
        req_body.async_network_review && allowed_here.contains(&Capability::NetworkForward);
    let pending = PendingApproval {
        session_id: req_msg.session_id,
        peer_device_id: controller_device_id,
        peer_alias: requester_alias,
        peer_public_address: peer_metadata.public_address,
        peer_public_key: noise.remote_public_key(),
        peer_fingerprint: noise.remote_fingerprint(),
        local_fingerprint: target_identity.fingerprint(),
        verification_code: Redacted::new(noise.verification_code()),
        local_write_root: services
            .transfer_manager
            .as_ref()
            .map(|m| m.scope().canonical_root().to_path_buf()),
        requested_capabilities: intersect_capabilities(&[
            req_body.requested_capabilities.clone(),
            allowed_here.clone(),
        ]),
        supports_connected_lifetime: req_body.supports_connected_lifetime
            && transport.capabilities().mode == TransportMode::Wss
            && transport.loss_signal().is_some(),
        requested_ttl_seconds: req_body.requested_ttl_seconds.clamp(1, 1800),
        data_destination: req_body.data_destination,
    };

    let mut seq = 1u64;
    let approval_deadline = req_msg
        .deadline
        .min(Utc::now() + Duration::seconds(OWNER_APPROVAL_SECONDS));
    let owner_budget = (approval_deadline - Utc::now())
        .to_std()
        .unwrap_or_default();
    let owner_decision = tokio::select! {
        biased;
        _ = wait_for_revoke(&mut local_revoke_rx) => {
            let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
            let _ = transport.close().await;
            return Ok(());
        }
        incoming=recv_encrypted(&*transport,&noise)=>{
            let _=transport.close().await;
            match incoming {
                Ok(message) if message.session_id==req_msg.session_id && matches!(message.body,MessageBody::SessionRevoke(_))=>return Ok(()),
                Ok(_)=>return Err(DomainError::new(ErrorCode::ProtocolViolation,"operation received before local approval")),
                Err(error)=>return Err(error),
            }
        }
        decision = tokio::time::timeout(owner_budget, prompt.prompt_owner(&pending)) => decision.unwrap_or(OwnerDecision::Deny { reason: "approval_timeout".to_owned() }),
    };
    proof.validate(pairing_auth)?;
    let owner_decision = if Utc::now() >= approval_deadline {
        OwnerDecision::Deny {
            reason: "approval_timeout".into(),
        }
    } else {
        owner_decision
    };
    // A persistent listener does not need rotation when the owner edits the
    // display name. Snapshot it for this grant only, not for earlier grants.
    let grant_alias = prompt
        .current_device_alias()
        .and_then(|alias| agentlink_domain::device_name(&alias).ok())
        .unwrap_or_else(|| config.device_alias.clone());
    let local_options = owner_decision.local_options();
    let until_disconnect = local_options.until_disconnect;
    if until_disconnect && !pending.supports_connected_lifetime {
        return Err(DomainError::new(
            ErrorCode::UnsupportedVersion,
            "peer did not negotiate live WSS presence",
        ));
    }
    let mut challenge = until_disconnect.then(RequestId::new);
    let confirmation_challenge = req_body.supports_session_confirmation.then(RequestId::new);
    let mut legacy_first_message;
    let command_deadline = Utc::now() + Duration::seconds(pending.requested_ttl_seconds as i64);
    let mut direct_stream = None;
    let (negotiated_wide, negotiated_bursts);
    let negotiated_directories;
    let routed_private;
    let turn_relay;
    let (
        initial_expires_at,
        legacy_command_preauthorized,
        scoped_commands,
        scoped_reads,
        write_consent,
    ) = match owner_decision {
        OwnerDecision::Deny { reason } => {
            let deny = InnerMessage {
                session_id: req_msg.session_id,
                request_id: req_msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::SessionDecision(SessionDecisionBody {
                    target_paused: None,
                    target_alias: None,
                    target_os: None,
                    target_arch: None,
                    first_challenge: None,
                    confirmation_challenge: None,
                    lan_file_offer: None,
                    paged_file_list: false,
                    p2p_file_lane: false,
                    public_file_lane: false,
                    turn_relay: false,
                    routed_private_tcp: false,
                    async_network_review: false,
                    direct_wide_file_windows: false,
                    direct_file_bursts_v1: false,
                    directory_transfers_v1: false,
                    decision: ApprovalDecision::Denied,
                    granted_capabilities: BTreeSet::new(),
                    expires_at: None,
                    reason: Some(reason),
                }),
            };
            let _ = send_encrypted(&*transport, &noise, route_id, &deny).await;
            let _ = transport.close().await;
            return Ok(());
        }
        OwnerDecision::Approve {
            granted_capabilities,
        }
        | OwnerDecision::ApproveWithOptions {
            granted_capabilities,
            ..
        }
        | OwnerDecision::ApproveUntilDisconnect {
            granted_capabilities,
            ..
        }
        | OwnerDecision::ApproveCommands {
            granted_capabilities,
        } => {
            // 权限取设备允许策略 ∩ 用户批准 ∩ 请求能力的交集
            let effective = intersect_capabilities(&[
                allowed_here.clone(),
                granted_capabilities,
                req_body.requested_capabilities,
            ]);
            let commands_allowed = effective.contains(&Capability::FullTerminal)
                || effective.contains(&Capability::PredefinedAction);
            let scoped_commands =
                local_options.session_operations_preauthorized && commands_allowed;
            let command_preauthorized =
                !scoped_commands && local_options.command_preauthorized && commands_allowed;
            let scoped_reads = local_options.session_operations_preauthorized
                && effective.contains(&Capability::FileRead)
                && services.file_scope.is_some();
            let scoped_writes = local_options.session_operations_preauthorized
                && effective.contains(&Capability::FileWrite)
                && pending.local_write_root.is_some();
            let new_files_preauthorized = local_options.new_files_preauthorized
                && effective.contains(&Capability::FileWrite)
                && pending.local_write_root.is_some();
            let write_consent = if scoped_writes {
                host_files::FileWriteConsent::Scoped
            } else if new_files_preauthorized {
                host_files::FileWriteConsent::NewFiles
            } else {
                host_files::FileWriteConsent::PerOperation
            };
            if scoped_reads || scoped_writes {
                audit.record(AuditEvent {
                    event_id: MessageId::new().as_uuid(),
                    actor: "local-owner".into(),
                    action: "session.files.scope.approve".into(),
                    decision: "approved".into(),
                    result: format!(
                        "session={} read={} write_new_and_overwrite={}",
                        req_msg.session_id, scoped_reads, scoped_writes
                    ),
                    at: Utc::now(),
                })?;
            }
            if new_files_preauthorized && !scoped_writes {
                audit.record(AuditEvent {
                    event_id: MessageId::new().as_uuid(),
                    actor: "local-owner".into(),
                    action: "session.files.new.approve".into(),
                    decision: "approved".into(),
                    result: format!(
                        "session={} peer={} new_regular_files_in_shared_root_only",
                        req_msg.session_id, controller_device_id
                    ),
                    at: Utc::now(),
                })?;
            }
            if command_preauthorized || scoped_commands {
                audit.record(AuditEvent {
                    event_id: MessageId::new().as_uuid(),
                    actor: "local-owner".to_owned(),
                    action: "session.commands.approve".to_owned(),
                    decision: "approved".to_owned(),
                    result: if scoped_commands {
                        format!(
                            "session={} peer={} direct_commands_only; lifetime=session",
                            req_msg.session_id, controller_device_id
                        )
                    } else {
                        format!(
                            "session={} peer={} direct_commands_only; bounded_until={}",
                            req_msg.session_id, controller_device_id, command_deadline
                        )
                    },
                    at: Utc::now(),
                })?;
            }
            let ttl = i64::try_from(req_body.requested_ttl_seconds).unwrap_or(1800);
            let grant = if until_disconnect {
                authority.approve_connected_session(
                    req_msg.session_id,
                    controller_device_id,
                    noise.remote_public_key(),
                    effective.clone(),
                )?
            } else {
                authority.approve_session(
                    req_msg.session_id,
                    controller_device_id,
                    noise.remote_public_key(),
                    effective.clone(),
                    Some(ttl),
                )?
            };
            let p2p_allowed = config.policy.allows_p2p_direct()
                && req_body.allow_p2p_file_lane
                && (effective.contains(&Capability::FileRead)
                    || effective.contains(&Capability::FileWrite));
            let public_file_allowed = p2p_allowed && req_body.allow_public_file_lane;
            turn_relay = req_body.allow_turn_relay
                && config.policy.allows_p2p_direct()
                && client.turn_config().is_some()
                && (effective.contains(&Capability::FileRead)
                    || effective.contains(&Capability::FileWrite)
                    || effective.contains(&Capability::NetworkForward));
            routed_private = if req_body.routed_private_tcp
                && (effective.contains(&Capability::FileRead)
                    || effective.contains(&Capability::FileWrite)
                    || effective.contains(&Capability::NetworkForward))
            {
                public_file_lane::RoutedPrivateConfig::from_policy(config.policy)
            } else {
                None
            };
            // New peers can try TCP and IPv6 without STUN; defer health lookup
            // until the UDP stage so it cannot delay the approval receipt.
            let p2p_stun = if p2p_allowed && !public_file_allowed {
                client.stun_uri().await
            } else {
                None
            };
            let offered_lane = if config.policy.allows_lan_direct()
                && req_body.allow_lan_file_lane
                && (effective.contains(&Capability::FileRead)
                    || effective.contains(&Capability::FileWrite))
            {
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    direct_file_lane::OfferedLane::prepare(),
                )
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            negotiated_wide = req_body.direct_wide_file_windows
                && (offered_lane.is_some() || p2p_stun.is_some() || public_file_allowed);
            negotiated_bursts = negotiated_wide && req_body.direct_file_bursts_v1;
            negotiated_directories = req_body.directory_transfers_v1
                && services.file_scope.as_ref().is_some_and(|scope| {
                    scope.allows_directory_tree_transfers() && scope.root_id == "PROJECT"
                })
                && (effective.contains(&Capability::FileRead)
                    || effective.contains(&Capability::FileWrite));
            let approve = InnerMessage {
                session_id: req_msg.session_id,
                request_id: req_msg.request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::SessionDecision(SessionDecisionBody {
                    target_paused: Some(
                        prompt
                            .operation_gate()
                            .is_some_and(HostOperationGate::is_paused),
                    ),
                    target_alias: agentlink_domain::device_name(&grant_alias).ok(),
                    target_os: Some(std::env::consts::OS.to_owned()),
                    target_arch: Some(std::env::consts::ARCH.to_owned()),
                    first_challenge: challenge,
                    confirmation_challenge,
                    lan_file_offer: offered_lane.as_ref().map(|lane| lane.offer.clone()),
                    paged_file_list: true,
                    p2p_file_lane: p2p_stun.is_some() || public_file_allowed,
                    public_file_lane: public_file_allowed,
                    turn_relay,
                    routed_private_tcp: routed_private.is_some(),
                    async_network_review: scoped_network_reviews,
                    direct_wide_file_windows: negotiated_wide,
                    direct_file_bursts_v1: negotiated_bursts,
                    directory_transfers_v1: negotiated_directories,
                    decision: ApprovalDecision::Approved,
                    granted_capabilities: effective.clone(),
                    expires_at: Some(grant.expires_at),
                    reason: None,
                }),
            };
            send_encrypted(&*transport, &noise, route_id, &approve).await?;
            let direct_budget = direct_file_lane::DirectBudget::new();
            let mut direct_stages = Vec::new();
            if let Some(lane) = offered_lane {
                direct_stages.push(agentlink_transport::DirectFileKind::Lan);
                // Both peers explicitly configured LAN-direct, and the local
                // owner has approved file capabilities. No file data is sent
                // until independent identity/session authentication and a
                // correlated readiness receipt on the original Noise relay.
                let mut accept_revoke = local_revoke_rx.clone();
                let (stream,ready)=direct_file_lane::accept_while_ready(async {
                    tokio::select! {
                        biased;
                        _ = wait_for_revoke(&mut accept_revoke) => None,
                        stream = direct_budget.attempt(std::time::Duration::from_secs(4),lane.accept(target_identity, noise.remote_public_key(), req_msg.session_id, route_id)) => stream.flatten(),
                    }
                }, direct_budget.signal(recv_encrypted_cancellable(&*transport,&noise,&mut local_revoke_rx))).await?;
                if *local_revoke_rx.borrow() {
                    let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
                    let _ = transport.close().await;
                    return Ok(());
                }
                let Some(ready) = ready else {
                    let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
                    let _ = transport.close().await;
                    return Ok(());
                };
                if ready.session_id != req_msg.session_id {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "LAN file negotiation session mismatch",
                    ));
                }
                let MessageBody::FileLaneReady(peer_ready) = ready.body else {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "expected LAN file readiness",
                    ));
                };
                direct_stream = if peer_ready.ready { stream } else { None };
                seq += 1;
                let response = InnerMessage {
                    session_id: req_msg.session_id,
                    request_id: ready.request_id,
                    seq,
                    deadline: Utc::now() + Duration::seconds(20),
                    body: MessageBody::FileLaneReady(agentlink_protocol::FileLaneReadyBody {
                        ready: direct_stream.is_some(),
                    }),
                };
                direct_budget
                    .signal(send_encrypted(&*transport, &noise, route_id, &response))
                    .await?;
            }
            if direct_stream.is_none() && (public_file_allowed || p2p_stun.is_some()) {
                let ctx = direct_file_lane::Negotiation {
                    transport: &*transport,
                    noise: &noise,
                    route: route_id,
                    session: req_msg.session_id,
                    identity: target_identity,
                    budget: direct_budget,
                };
                let result = tokio::select! {
                    biased;
                    _ = wait_for_revoke(&mut local_revoke_rx) => {
                        let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
                        let _ = transport.close().await;
                        return Ok(());
                    }
                    result = Box::pin(async {
                        if public_file_allowed {
                            if routed_private.is_some() { direct_stages.push(agentlink_transport::DirectFileKind::RoutedPrivateTcp); }
                            direct_stages.push(agentlink_transport::DirectFileKind::PublicTcp);
                            if let Some(stream) = public_file_lane::host(&ctx, &mut seq, routed_private.as_ref()).await? {
                                return Ok(Some(stream));
                            }
                        }
                        // IPv6 host candidates do not need STUN; legacy
                        // IPv4-only peers retain the prior STUN condition.
                        direct_stages.push(agentlink_transport::DirectFileKind::P2p);
                        let stun=if public_file_allowed {direct_budget.attempt(std::time::Duration::from_secs(3),client.stun_uri()).await.flatten()}else{p2p_stun};
                        ctx.host_with_turn(stun.as_deref(), public_file_allowed, &mut seq,client.turn_config().filter(|_|turn_relay)).await
                    }) => result,
                };
                direct_stream = result?;
            }
            if let Some(report) = direct_budget.report(direct_stages, direct_stream.as_ref()) {
                // Only typed stages and timing; no addresses or ephemeral secrets.
                let _ = audit.record(AuditEvent {
                    event_id: MessageId::new().as_uuid(),
                    actor: "local-owner".into(),
                    action: "session.file_lane.negotiate".into(),
                    decision: if report.initial_path.is_some() {
                        "direct"
                    } else {
                        "relay"
                    }
                    .into(),
                    result: format!(
                        "session={} stages={:?} selected={:?} exhausted={} elapsed_ms={}",
                        req_msg.session_id,
                        report.stages,
                        report.initial_path,
                        report.budget_exhausted,
                        report.elapsed_ms
                    ),
                    at: Utc::now(),
                });
            }
            // No host Active state and no service loop until an authenticated
            // same-session controller has actually acknowledged this grant.
            legacy_first_message = match session_confirmation::host_confirm(
                &*transport,
                &noise,
                route_id,
                req_msg.session_id,
                confirmation_challenge,
                challenge,
                grant.expires_at,
                &mut seq,
                &mut local_revoke_rx,
            )
            .await
            {
                Ok(first) => first,
                Err(error) => {
                    let _ =
                        authority.revoke_session(req_msg.session_id, "grant_confirmation_failed");
                    return Err(error);
                }
            };
            prompt.session_started(
                &pending,
                &effective,
                grant.expires_at,
                if scoped_commands && !until_disconnect {
                    Some(grant.expires_at)
                } else {
                    command_preauthorized.then_some(command_deadline)
                },
                until_disconnect,
            );
            if scoped_commands && until_disconnect {
                prompt.session_commands_authorized(req_msg.session_id);
            }
            (
                grant.expires_at,
                command_preauthorized.then_some(command_deadline),
                scoped_commands,
                scoped_reads,
                write_consent,
            )
        }
    };

    // Use the decision we actually sent, not just the request's advertised flags.
    let transport = direct_file_lane::wrap_negotiated(
        transport,
        direct_stream,
        negotiated_wide,
        negotiated_bursts,
    );

    // The watchdog continues while the business loop is blocked on an owner
    // dialog or disk operation. Its signal is shared with existing PTY and
    // operation guards; it never reconnects or refreshes an unproved lease.
    // Keep the actual local-owner signal before consolidating transport loss,
    // expiry and remote cancellation into the dispatch cancellation watch.
    let owner_stop_rx = local_revoke_rx.clone();
    let wire_loss = until_disconnect.then(|| transport.loss_signal()).flatten();
    let watcher = if until_disconnect {
        let loss = transport.loss_signal().ok_or_else(|| {
            DomainError::new(ErrorCode::CapabilityUnavailable, "no live socket status")
        })?;
        let (watcher, rx) = crate::connection_watch::ConnectionWatch::start(
            local_revoke_rx.clone(),
            loss,
            initial_expires_at,
            authority.clone(),
            req_msg.session_id,
        );
        local_revoke_rx = rx;
        Some(watcher)
    } else {
        None
    };
    // Local owner stop, connection-watch expiry and remote SessionRevoke all
    // converge on one session-scoped watch. In-flight approvals and native
    // operations hold receiver clones, so a controller disconnect reaches them
    // even while the main dispatch loop is waiting on local confirmation.
    let (session_revoke_tx, mut local_revoke_rx, owner_forwarder) = {
        let mut owner = local_revoke_rx;
        let (tx, rx) = watch::channel(*owner.borrow());
        let forward_tx = tx.clone();
        let handle = tokio::spawn(async move {
            while !*owner.borrow() {
                if owner.changed().await.is_err() {
                    break;
                }
            }
            let _ = forward_tx.send(true);
        });
        (tx, rx, handle)
    };
    let _owner_forwarder = AbortOnDrop(owner_forwarder);
    let original_revoke = local_revoke_rx.clone();
    let task_binding = TaskBinding {
        peer_key_sha256: hex::encode(Sha256::digest(noise.remote_public_key())),
        grant_epoch: SessionId::new(),
    };
    let mut output_grant = if let Some(orch) = &services.task_orchestrator {
        Some(
            output_grant::OutputGrant::begin(
                orch.store().clone(),
                task_binding.grant_epoch,
                authority.session_deadline(req_msg.session_id)?,
                local_revoke_rx.clone(),
            )
            .await?,
        )
    } else {
        None
    };
    let mut approved_history = BTreeSet::new();
    let mut baseline_alias = crate::diagnostics::history::SessionProjectAlias::default();
    let mut workflow_grants: HashMap<RequestId, crate::workflow::WorkflowGrant> = HashMap::new();
    let mut active_task_cancels: HashMap<agentlink_domain::TaskId, watch::Sender<bool>> =
        HashMap::new();

    let mut task_workers: HashMap<agentlink_domain::TaskId, tokio::task::JoinHandle<()>> =
        HashMap::new();
    let mut active_pull = None;
    let mut active_resumable_pull: Option<pull::PullReader> = None;
    let mut session_transfers = SessionTransfers::new(
        services.transfer_manager.clone(),
        services.transfer_journal.clone(),
        write_consent,
        scoped_reads,
        audit.clone(),
    )
    .with_directory_transfers(negotiated_directories);
    let mut computer = computer::SessionComputer::new(
        services.computer.clone(),
        audit.clone(),
        req_msg.session_id,
        controller_device_id,
    )
    .with_owner_factory(services.computer_owner_factory.clone());
    let mut session_terminal = terminal::host::SessionTerminal::new(
        services.terminal_config.clone(),
        services
            .terminal_audit
            .clone()
            .map(|store| store as Arc<dyn AuditSink>)
            .unwrap_or_else(|| audit.clone()),
        controller_device_id,
        req_msg.session_id,
    );

    let mut browser = browser::SessionBrowser::new(
        services.browser.clone(),
        services.browser_selection.as_ref().map(|s| s.subscribe()),
        audit.clone(),
        req_msg.session_id,
        controller_device_id,
    )
    .with_owner_factory(services.browser_owner_factory.clone());

    // While an admitted request waits for local approval or runs bounded
    // native work, keep reading encrypted wire frames. A controller
    // SessionRevoke, socket loss or local stop flips the shared session watch,
    // which cancels the exact in-flight future through its receiver clone.
    let mut terminal_notice_sent = false;
    macro_rules! pump_operation {
        (|$revoke:ident| $body:expr) => {{
            let mut $revoke = local_revoke_rx.clone();
            let outcome = pump_wire_during(
                &*transport,
                &noise,
                route_id,
                &mut seq,
                &authority,
                req_msg.session_id,
                controller_device_id,
                &local_revoke_rx,
                &session_revoke_tx,
                &owner_stop_rx,
                &mut terminal_notice_sent,
                &mut challenge,
                &watcher,
                prompt,
                $body,
            )
            .await?;
            outcome
        }};
    }

    use crate::workspace_explore::{Grant, ReadOperation};
    let mut project_grant: Option<Grant> = None;
    let mut network_reviews = network_tunnel::review::HostReviews::default();
    let mut network_jobs = network_tunnel::HostNetworkJobs::default();
    // 主服务循环：响应已授权请求，或监听本地立即撤销
    let service_result: Result<(), DomainError> = incoming_history::scope(audit.clone(), req_msg.session_id, controller_device_id, pending.peer_alias.clone(), async {
    'host_loop: loop {
        browser.settle_live_on_pause(prompt.operation_gate().is_some_and(|g|g.is_paused())).await?;
        reap_task_workers(&mut task_workers,&mut active_task_cancels,services.task_orchestrator.as_ref()).await?;
        let live_until = authority.session_deadline(req_msg.session_id)?;
        let expires_at = if until_disconnect { live_until } else { initial_expires_at };
        // Ordinary direct task approval follows this exact live session. Legacy
        // approvals retain their original independent bounded command deadline.
        let command_preauthorized = if scoped_commands { Some(live_until.min(expires_at)) } else { legacy_command_preauthorized };
        let elapsed = || DomainError::new(ErrorCode::SessionExpired, if until_disconnect { "peer presence expired; start a new approved session" } else if live_until < expires_at {
            "target idle authorization expired; start a new approved session"
        } else {
            "target session authorization expired; start a new approved session"
        });
        if Utc::now() >= live_until { return Err(elapsed()); }
        if let Some(grant)=&mut output_grant { grant.refresh(live_until).await?; }
        if *local_revoke_rx.borrow() || local_revoke_rx.has_changed().is_err() {
            let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
            for tx in active_task_cancels.values() {
                let _ = tx.send(true);
            }
            break;
        }

        let review_waiting=network_reviews.waiting();
        tokio::select! {
            _=network_reviews.drive(), if review_waiting => {continue;}

            _=tokio::time::sleep(std::time::Duration::from_secs(1)), if browser.has_live()=>{continue;}
            _ = tokio::time::sleep((live_until - Utc::now()).to_std().unwrap_or_default()) => { return Err(elapsed()); }
            changed = local_revoke_rx.changed() => {
                if changed.is_err() || *local_revoke_rx.borrow() {
                    let _ = authority.revoke_session(req_msg.session_id, "local_owner_stop");
                    for tx in active_task_cancels.values() {
                        let _ = tx.send(true);
                    }
                    break;
                }
            }
            incoming = async {if let Some(first)=legacy_first_message.take(){Ok(first)}else{recv_encrypted(&*transport,&noise).await}} => {
                let msg=incoming?;
                reap_task_workers(&mut task_workers,&mut active_task_cancels,services.task_orchestrator.as_ref()).await?;
                seq += 1;
                session_transfers.check_window_frame(&msg,req_msg.session_id)?;
                if msg.session_id != req_msg.session_id {
                    let err=DomainError::new(ErrorCode::Unauthenticated,"request is not bound to the granted session");
                    send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;
                    continue;
                }
                // Admission is target-local and independent of the authority's
                // lifetime/capability rules. Existing transfer continuations,
                // task status/logs/cancel and revoke remain usable while paused.
                let new_operation=matches!(&msg.body,MessageBody::NetworkOpen(_)|MessageBody::InfoRequest(_)|MessageBody::ActionListRequest(_)|MessageBody::TaskSubmit(_)|MessageBody::TaskHistoryRequest(_)|MessageBody::TaskHistoryByRequest(_)|MessageBody::FileListRequest(_)|MessageBody::WorkspaceRequest(_)|MessageBody::TransferOffer(_)|MessageBody::TransferResumableOffer(_)|MessageBody::TransferResume(_)|MessageBody::FilePullOpen(_)|MessageBody::ChangeContextRequest(_)|MessageBody::BrowserNavigate(_)|MessageBody::BrowserFormCheck(_)|MessageBody::BrowserRead(_)|MessageBody::ComputerOperate(_)|MessageBody::TerminalOpen(_)|MessageBody::TerminalInput(_)|MessageBody::TerminalInputEnd(_)|MessageBody::ChangePropose(_)|MessageBody::ChangeRecover(_)|MessageBody::ChangeApply(_)|MessageBody::ChangeRestore(_)|MessageBody::ChangeDiscard(_)|MessageBody::ChangeValidate(_))
                    || matches!(&msg.body,MessageBody::FilePullRequest(request) if request.offset==0)
                    || matches!(&msg.body,MessageBody::BrowserOperate(op) if !matches!(op,agentlink_protocol::BrowserOperation::Close {}));
                let review_admission=matches!(&msg.body, MessageBody::NetworkReview(r) if matches!(&r.operation,
                    agentlink_protocol::NetworkReviewAction::Submit{..}|agentlink_protocol::NetworkReviewAction::Activate));
                incoming_history::begin(&msg);
                let admission=if new_operation || review_admission {
                    if let Some(gate)=prompt.operation_gate(){
                        let Some(ticket)=gate.admit() else {
                            let err=DomainError::new(ErrorCode::PermissionDenied,"target owner paused new operations");
                            send_error_with_admission(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err,Some(true)).await;
                            continue;
                        };
                        Some((gate,ticket))
                    } else {None}
                } else {None};
                let owner_busy=network_reviews.waiting();
                if owner_busy && !network_tunnel::review::permitted_during_review(&msg.body) {
                    let inherited=matches!(&msg.body,MessageBody::WorkspaceRequest(r)
                        if project_grant.as_ref().is_some_and(|g|g.permits(r,admission.map(|(_,ticket)|ticket))));
                    if !inherited {
                        let err=DomainError::new(ErrorCode::RequestConflict,"目标端正在审批网络服务，请稍后再提交此操作");
                        send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;
                        continue;
                    }
                }
                let still_admitted=|| Utc::now()<msg.deadline && !*original_revoke.borrow() && original_revoke.has_changed().is_ok()
                    && !wire_loss.as_ref().is_some_and(|rx|*rx.borrow()||rx.has_changed().is_err())
                    && admission.is_none_or(|(gate,ticket)|gate.still_admitted(ticket));
                match msg.body {
                    op @ (MessageBody::NetworkOpen(_)|MessageBody::NetworkReview(_)) => {
                        let scoped = scoped_network_reviews && matches!(&op, MessageBody::NetworkReview(_));
                        let authorized=if scoped {
                            authority.verify_live_peer_for_network_review(msg.session_id,controller_device_id,noise.remote_public_key())
                        } else {
                            authority.authorize(msg.session_id,controller_device_id,Capability::NetworkForward)
                        };
                        if let Err(err)=authorized{
                            send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                        }
                        let Some(credential)=services.network_lane_credential.clone() else {
                            let err=DomainError::new(ErrorCode::CapabilityUnavailable,"authenticated network lane unavailable");
                            send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                        };
                        let async_review=scoped_network_reviews;
                        let (request,approved,gate)=match op{
                            MessageBody::NetworkReview(review) if async_review => {
                                let result=network_reviews.receive(review,msg.seq,msg.session_id,controller_device_id,prompt,
                                    admission.map(|(g,t)|(g.clone(),t)),network_jobs.available());
                                match result{
                                    Ok(network_tunnel::review::ReviewResult::Receipt(receipt))=>{
                                        let reply=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline:msg.deadline,body:MessageBody::NetworkReviewReceipt(receipt)};
                                        send_encrypted(&*transport,&noise,route_id,&reply).await?;
                                        continue;
                                    }
                                    Ok(network_tunnel::review::ReviewResult::Activate(request,scope,gate)) if still_admitted()=>(request,scope,gate),
                                    Ok(_) => {let err=DomainError::new(ErrorCode::PermissionDenied,"network approval no longer current");send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                                    Err(err)=>{send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                                }
                            }
                            MessageBody::NetworkOpen(request) if !async_review => {
                                if !network_jobs.available() {
                                    let err=DomainError::new(ErrorCode::RateLimited,"too many network forwarding rules");
                                    send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                                }
                                let scope=match network_tunnel::checked_scope(&request){
                                    Ok(scope)=>scope,Err(err)=>{send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                                };
                                let (approved,peer_revoked)=pump_operation!(|revoke| async{
                                    tokio::select!{
                                        biased;
                                        _=wait_for_revoke(&mut revoke)=>Err(DomainError::new(ErrorCode::SessionRevoked,"network approval cancelled")),
                                        r=tokio::time::timeout((live_until-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)),network_tunnel::approve_scope(&request,&scope,msg.session_id,controller_device_id,false,prompt))=>r.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::Timeout,"network approval timed out"))),
                                    }
                                });
                                if peer_revoked{break 'host_loop;}
                                let approved=match approved {
                                    Ok(approved) if still_admitted()&&!*local_revoke_rx.borrow()&&authority.authorize(msg.session_id,controller_device_id,Capability::NetworkForward).is_ok()=>approved,
                                    _=>{
                                        let err=DomainError::new(ErrorCode::PermissionDenied,"network destination not approved or session expired");
                                        send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                                    }
                                };
                                (request,approved,admission.map(|(g,t)|(g.clone(),t)))
                            }
                            _=>{let err=DomainError::new(ErrorCode::UnsupportedVersion,"network approval mode not negotiated");send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                        };
                        let context=network_tunnel::NetworkContext{client:client.clone(),turn_relay,policy:config.policy,identity:target_identity.clone(),credential,routed_private:routed_private.clone(),async_review};
                        let host=network_tunnel::HostNetwork{context,transport:&*transport,noise:&noise,route:route_id,session:msg.session_id,peer:controller_device_id,seq:&mut seq,authority:authority.clone(),gate,stop:local_revoke_rx.clone(),audit:audit.clone()};
                        host.start(msg.request_id,request,approved,&mut network_jobs).await?;
                    }
                    MessageBody::SessionPresence(proof) if challenge == Some(proof) => {
                        let live_until=authority.confirm_connected_peer(msg.session_id,controller_device_id,noise.remote_public_key())?;
                        let next=RequestId::new();
                        let acknowledgement=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline:msg.deadline,
                          body:MessageBody::SessionPresenceAck(agentlink_protocol::PresenceAck { target_paused:Some(prompt.operation_gate().is_some_and(HostOperationGate::is_paused)),next_challenge:next,live_until })};
                        send_encrypted(&*transport,&noise,route_id,&acknowledgement).await?;
                        challenge=Some(next);
                        if let Some(watcher)=&watcher{ watcher.proved(live_until); }
                        prompt.connection_proved(msg.session_id,live_until);
                    }
                    MessageBody::SessionPresence(_) => return Err(DomainError::new(ErrorCode::PermissionDenied,"invalid or stale peer presence proof")),
                    MessageBody::SessionRevoke(rev) => {
                        let _ = authority.revoke_session(msg.session_id, &rev.reason);
                        let _ = session_revoke_tx.send(true);
                        for tx in active_task_cancels.values() {
                            let _ = tx.send(true);
                        }
                        break;
                    }
                    MessageBody::InfoRequest(info_req) => {
                        if let Err(err) = authority.authorize(
                            msg.session_id,
                            controller_device_id,
                            Capability::Diagnostics,
                        ) {
                            send_error(&*transport, &noise, route_id, msg.session_id, msg.request_id, seq, &err).await;
                            if err.code() == ErrorCode::SessionRevoked {
                                break;
                            }
                            continue;
                        }

                        let info = InfoResponseBody {
                            target_paused: Some(false), // admission rechecked before reply
                            device_id:target_identity.device_id,device_alias:grant_alias.clone(),
                            os:std::env::consts::OS.to_owned(),arch:std::env::consts::ARCH.to_owned(),app_version:env!("CARGO_PKG_VERSION").to_owned(),
                            uptime_seconds:started_at.elapsed().as_secs(),environment:None,baseline_approval:None,workflow_review:None,
                        };
                        let handler=info::InfoHost{session:msg.session_id,peer:controller_device_id,services:&services,authority:&authority,prompt,live_until,binding:&task_binding,admitted:&still_admitted};
                        let (result,peer_revoked)=pump_operation!(|revoke| async {
                            handler.inspect(info_req,info,&mut workflow_grants,&mut baseline_alias,&mut revoke).await
                        });
                        if peer_revoked {break 'host_loop;}
                        let info=match result {
                            Ok(info) if still_admitted() && !*local_revoke_rx.borrow() && local_revoke_rx.has_changed().is_ok() => info,
                            Ok(_) => continue,
                            Err(err)=>{send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                        };
                        let resp = InnerMessage {
                            session_id: msg.session_id,
                            request_id: msg.request_id,
                            seq,
                            deadline: Utc::now() + Duration::seconds(30),
                            body: MessageBody::InfoResponse(info),
                        };
                        send_rpc_reply(&*transport, &noise, route_id, &resp).await?;
                    }
                    body @ (MessageBody::ActionListRequest(_)|MessageBody::TaskSubmit(_)|MessageBody::TaskHistoryRequest(_)|MessageBody::TaskHistoryByRequest(_)|MessageBody::TaskStatusRequest(_)|MessageBody::TaskLogsRequest(_)|MessageBody::TaskCancel(_)) => {
                        if let MessageBody::TaskSubmit(submit)=&body {
                            let verified=if let Some(ctx)=&submit.workflow{
                                workflow_grants.get(&ctx.plan_id).zip(services.task_orchestrator.as_ref())
                                    .ok_or_else(||DomainError::new(ErrorCode::PermissionDenied,"workflow plan not approved in this session"))
                                    .and_then(|(grant,orch)|grant.verify_step(orch,controller_device_id,msg.session_id,msg.request_id,submit,&task_binding))
                            }else if workflow_grants.values().any(|grant|grant.plan.steps.iter().any(|s|s.request_id==msg.request_id)){
                                Err(DomainError::new(ErrorCode::PermissionDenied,"approved workflow step requires exact workflow context"))
                            }else{Ok(())};
                            if let Err(err)=verified{
                                send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                            }
                        }
                        let rpc_seq=seq;
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            host_tasks::dispatch(
                                InnerMessage{body,..msg},
                                HostRpcContext{transport:&*transport,noise:&noise,route_id,seq:rpc_seq,authority:&authority,controller_device_id,services:&services,prompt,expires_at,peer_fingerprint:&pending.peer_fingerprint,task_binding:&task_binding,local_revoke_rx:&mut revoke,still_admitted:&still_admitted,command_preauthorized},
                                host_tasks::TaskRuntime{approved_history:&mut approved_history,task_workers:&mut task_workers,active_task_cancels:&mut active_task_cancels},
                            ).await
                        });
                        if peer_revoked { break 'host_loop; }
                        result?;
                    }
                    body @ MessageBody::FileListRequest(_) => {
                        let rpc_seq=seq;
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            host_files::dispatch(InnerMessage{body,..msg},HostRpcContext{transport:&*transport,noise:&noise,route_id,seq:rpc_seq,authority:&authority,controller_device_id,services:&services,prompt,expires_at,peer_fingerprint:&pending.peer_fingerprint,task_binding:&task_binding,local_revoke_rx:&mut revoke,still_admitted:&still_admitted,command_preauthorized},host_files::FileRuntime{active_pull:&mut active_pull,active_resumable_pull:&mut active_resumable_pull,session_transfers:&mut session_transfers}).await
                        });
                        if peer_revoked { break 'host_loop; }
                        result?;
                    }
                    body @ (MessageBody::BrowserNavigate(_)|MessageBody::BrowserFormCheck(_)|MessageBody::BrowserRead(_)|MessageBody::BrowserOperate(_)) => {
                        let operation=match body {MessageBody::BrowserNavigate(r)=>browser::Operation::Navigate(r),MessageBody::BrowserRead(r)=>browser::Operation::Read(r),MessageBody::BrowserOperate(op)=>browser::Operation::Live(op),_=>browser::Operation::FormCheck};
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            browser.execute(msg.request_id,operation,prompt,&authority,expires_at,&mut revoke,&still_admitted).await
                        });
                        if peer_revoked { break 'host_loop; }
                        match result {
                            Ok(receipt) => {
                                if *local_revoke_rx.borrow() || !still_admitted() || authority.authorize(msg.session_id,controller_device_id,Capability::Browser).is_err() { continue; }
                                let response=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline:Utc::now()+Duration::seconds(30),body:receipt};
                                send_rpc_reply(&*transport,&noise,route_id,&response).await?;
                            }
                            Err(error) => send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&error).await,
                        }
                    }
                    MessageBody::ComputerOperate(operation) => {
                        let deadline = authority.session_deadline(msg.session_id)?.min(expires_at).min(msg.deadline);
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            computer.perform(msg.request_id,operation,prompt,&authority,deadline,&mut revoke,&still_admitted).await
                        });
                        if peer_revoked { break 'host_loop; }
                        match result {
                            Ok(receipt) => {
                                if *local_revoke_rx.borrow() || local_revoke_rx.has_changed().is_err() || !still_admitted()
                                    || Utc::now() >= deadline || authority.authorize(msg.session_id,controller_device_id,Capability::Computer).is_err() { continue; }
                                let response = InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline,body:MessageBody::ComputerObserved(receipt)};
                                send_rpc_reply(&*transport,&noise,route_id,&response).await?;
                            }
                            Err(err) => send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await,
                        }
                    }
                    body @ (MessageBody::TerminalOpen(_)|MessageBody::TerminalInput(_)|MessageBody::TerminalInputEnd(_)|MessageBody::TerminalRead(_)|MessageBody::TerminalResize(_)|MessageBody::TerminalClose(_))=>{
                        // The PTY owns an independent, finite authorization. Ordinary
                        // session presence is never terminal activity and cannot renew it.
                        let preauthorized=legacy_command_preauthorized.filter(|end| *end>Utc::now());
                        let terminal_deadline=if until_disconnect { Utc::now()+Duration::minutes(10) } else {expires_at};
                        let terminal_deadline=preauthorized.map_or(terminal_deadline, |end| end.min(terminal_deadline));
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            session_terminal.dispatch(body,prompt,&authority,transport.capabilities(),terminal_deadline,&mut revoke,&still_admitted,scoped_commands||preauthorized.is_some()).await
                        });
                        if peer_revoked { break 'host_loop; }
                        match result{
                            Ok(body)=>{
                                if *local_revoke_rx.borrow()||authority.authorize(msg.session_id,controller_device_id,Capability::FullTerminal).is_err(){
                                    let _=session_terminal.stop().await;
                                    continue;
                                }
                                let resp=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline:Utc::now()+Duration::seconds(30),body};
                                send_rpc_reply(&*transport,&noise,route_id,&resp).await?;
                            }
                            Err(err)=>send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await,
                        }
                    }
                    MessageBody::WorkspaceRequest(request)=>{
                        let generation=admission.map(|(_,ticket)|ticket);
                        let kind=request.query.kind();
                        let record_workspace=|decision:&str,result:&str|audit.record_request(AuditEvent{
                            event_id:MessageId::new().as_uuid(),actor:"local-owner".into(),action:kind.into(),decision:decision.into(),
                            result:format!("session={} peer={} request={} {result}",msg.session_id,controller_device_id,msg.request_id),at:Utc::now(),
                        },msg.session_id,msg.request_id);
                        let deadline=authority.session_deadline(msg.session_id)?.min(expires_at).min(msg.deadline);
                        let allowed=||still_admitted() && Utc::now()<deadline && authority.authorize(msg.session_id,controller_device_id,Capability::FileRead).is_ok();
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            ReadOperation{peer:controller_device_id,session:msg.session_id,scope:services.file_scope.clone(),prompt,deadline,generation,allow_owner_prompt:!owner_busy,session_read_preauthorized:scoped_reads}
                                .run(&request,&mut project_grant,&mut revoke,&allowed,&record_workspace).await
                        });
                        if peer_revoked { break 'host_loop; }
                        match result{
                            Ok(page) if allowed() && project_grant.as_ref().is_none_or(|g|g.live(generation)) && !*local_revoke_rx.borrow() && local_revoke_rx.has_changed().is_ok()=>{
                                if let Err(err)=record_workspace("completed",&format!("entries={} incomplete={}",page.entries.len(),page.incomplete)){project_grant=None;send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;}
                                if !allowed()||*local_revoke_rx.borrow()||project_grant.as_ref().is_some_and(|g|!g.live(generation)){
                                    project_grant=None;
                                    let err=DomainError::new(ErrorCode::PermissionDenied,"project read expired before release");
                                    send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;
                                    continue;
                                }
                                if let Some(grant)=&mut project_grant {grant.consume(request,&page);}
                                let reply=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline,body:MessageBody::WorkspacePage(page)};
                                send_rpc_reply(&*transport,&noise,route_id,&reply).await?;
                            }
                            Ok(_)=>{project_grant=None;let _=record_workspace("stopped","no result released");let err=DomainError::new(ErrorCode::PermissionDenied,"project read no longer authorized");send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;}
                            Err(err)=>{project_grant=None;let _=record_workspace("stopped","no result released");send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;},
                        }
                    }
                    body @ (MessageBody::ChangeContextRequest(_)|MessageBody::ChangePropose(_)|MessageBody::ChangeRecover(_)|MessageBody::ChangeStatusRequest(_)|MessageBody::ChangeApply(_)|MessageBody::ChangeRestore(_)|MessageBody::ChangeDiscard(_)|MessageBody::ChangeValidate(_)) => {
                        let Some(manager)=services.change_workspaces.as_ref() else {
                            let err=DomainError::new(ErrorCode::CapabilityUnavailable,"reviewed changes require a Git project and private journal");
                            send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                        };
                        let change_host=change_workspace::host::ChangeHost{manager:manager.clone(),prompt,authority:authority.clone(),peer:change_workspace::ChangePeer{device:controller_device_id,key_sha256:task_binding.peer_key_sha256.clone()},session:msg.session_id,expires:expires_at,admitted:&still_admitted};
                        let observe_scope=matches!(&body,MessageBody::ChangeStatusRequest(_));
                        let approved_scope_before=if observe_scope && authority.authorize(msg.session_id,controller_device_id,Capability::FileRead).is_ok()
                            && authority.authorize(msg.session_id,controller_device_id,Capability::Diagnostics).is_ok(){
                            baseline_alias.current_approved(&services).await
                        }else{None};
                        let (response, peer_revoked)=pump_operation!(|revoke| async {
                            if let MessageBody::ChangeValidate(request)=body{
                                if let Some(orch)=services.task_orchestrator.as_ref(){
                                    match change_host.launch_validation(msg.request_id,request,&mut revoke,orch.clone(),&task_binding,task_workers.len()<16).await{
                                        Ok(launch)=>{
                                            if let Some((cancel,worker))=launch.worker{
                                                active_task_cancels.insert(launch.task.id,cancel);
                                                task_workers.insert(launch.task.id,worker);
                                            }
                                            Ok(MessageBody::TaskAccepted(TaskAcceptedBody{task_id:launch.task.id,state:launch.task.state}))
                                        }
                                        Err(err)=>Err(err),
                                    }
                                }else{Err(DomainError::new(ErrorCode::CapabilityUnavailable,"no local fixed validation actions configured"))}
                            }else{
                                change_host.dispatch(body,&mut revoke).await
                            }
                        });
                        if peer_revoked { break 'host_loop; }
                        match response{
                            Ok(mut body)=>{
                                // The identifier is already disclosed by a separate, explicitly
                                // approved retention request, never minted by ordinary status.
                                if observe_scope && authority.authorize(msg.session_id,controller_device_id,Capability::FileRead).is_ok()
                                    && authority.authorize(msg.session_id,controller_device_id,Capability::Diagnostics).is_ok(){
                                    if let MessageBody::ChangeStatus(status)=&mut body{
                                        let after=baseline_alias.current_approved(&services).await;
                                        status.baseline_scope_id=approved_scope_before.filter(|id|after==Some(*id));
                                    }
                                }
                                if !still_admitted()||*local_revoke_rx.borrow(){
                                    let err=DomainError::new(ErrorCode::SessionRevoked,"change status no longer authorized");
                                    send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await;continue;
                                }
                                let response=InnerMessage{session_id:msg.session_id,request_id:msg.request_id,seq,deadline:Utc::now()+Duration::seconds(30),body};
                                send_rpc_reply(&*transport,&noise,route_id,&response).await?;
                            }
                            Err(err)=>send_error(&*transport,&noise,route_id,msg.session_id,msg.request_id,seq,&err).await,
                        }
                    }
                    body @ (MessageBody::FilePullOpen(_)|MessageBody::FilePullRequest(_)|MessageBody::FilePullRead(_)|MessageBody::TransferOffer(_)|MessageBody::TransferResumableOffer(_)|MessageBody::TransferResume(_)|MessageBody::TransferSuspend(_)|MessageBody::TransferChunk(_)|MessageBody::TransferCommit(_)|MessageBody::TransferAbort(_)) => {
                        let rpc_seq=seq;
                        // Reserve distinct sequence numbers for all correlated pull
                        // frames, including negotiated eight-frame direct windows.
                        if let MessageBody::FilePullRequest(request) | MessageBody::FilePullRead(request) = &body {
                            seq += u64::from(request.pull_window_chunks.unwrap_or(1).clamp(1, transport.file_window_cap()) - 1);
                        }
                        let (result, peer_revoked)=pump_operation!(|revoke| async {
                            host_files::dispatch(InnerMessage{body,..msg},HostRpcContext{transport:&*transport,noise:&noise,route_id,seq:rpc_seq,authority:&authority,controller_device_id,services:&services,prompt,expires_at,peer_fingerprint:&pending.peer_fingerprint,task_binding:&task_binding,local_revoke_rx:&mut revoke,still_admitted:&still_admitted,command_preauthorized},host_files::FileRuntime{active_pull:&mut active_pull,active_resumable_pull:&mut active_resumable_pull,session_transfers:&mut session_transfers}).await
                        });
                        if peer_revoked { break 'host_loop; }
                        result?;
                    }
                    _ => {
                        let err = DomainError::new(
                            ErrorCode::CapabilityUnavailable,
                            "operation not supported by this host",
                        );
                        send_error(&*transport, &noise, route_id, msg.session_id, msg.request_id, seq, &err).await;
                    }
                }
            }
        }
    }

    Ok(())
    }).await;
    let service_result = watcher
        .as_ref()
        .and_then(|w| w.failure())
        .map_or(service_result, Err);
    // Send one authenticated terminal notification before potentially slow
    // resource settlement, including cancellation during an in-flight RPC.
    // Relay/socket loss is *not* evidence that either human chose Stop.
    let terminal_reason = if *owner_stop_rx.borrow() {
        Some("local_owner_stop")
    } else if service_result
        .as_ref()
        .err()
        .is_some_and(|e| e.code() == ErrorCode::SessionExpired)
    {
        Some("target_authorization_expired")
    } else {
        None
    };
    if let Some(reason) = terminal_reason {
        let _ = authority.revoke_session(req_msg.session_id, reason);
        terminal_notice(
            &*transport,
            &noise,
            route_id,
            req_msg.session_id,
            &mut seq,
            &mut terminal_notice_sent,
            reason,
        )
        .await;
    }
    network_jobs.stop_all();
    for tx in active_task_cancels.values() {
        let _ = tx.send(true);
    }
    // Transport loss is not an authorization to keep live processes or
    // listeners; only exact staged transfer checkpoints may survive and must
    // undergo a fresh local grant on resume. Owner stop/expiry never retain.
    let retention = TransferRetention::after_session(
        service_result.as_ref().err().map(DomainError::code),
        !*local_revoke_rx.borrow() && local_revoke_rx.has_changed().is_ok(),
        if until_disconnect {
            watcher
                .as_ref()
                .is_some_and(|watch| watch.before_deadline())
        } else {
            Utc::now() < initial_expires_at
        },
    );
    if until_disconnect && service_result.is_err() && !*local_revoke_rx.borrow() {
        let _ = authority.revoke_session(req_msg.session_id, "connection_grant_ended");
    }
    // Each owner controls its resource and may have independent slow I/O.
    // Begin cleanup together: a browser or disk wait must not postpone a
    // terminal close or network worker settlement. The stop signals above
    // already fence new work. Keep the mandatory disk cleanup off the runtime.
    let output_cleanup = async {
        if let Some(grant) = output_grant {
            grant.close().await
        } else {
            Ok(())
        }
    };
    let transfer_owner_stop = local_revoke_rx.clone();
    let transfer_cleanup = async {
        tokio::task::spawn_blocking(move || {
            // A local stop may arrive while the disk worker is queued.
            let retention =
                if *transfer_owner_stop.borrow() || transfer_owner_stop.has_changed().is_err() {
                    TransferRetention::Discard
                } else {
                    retention
                };
            session_transfers.finish(retention)
        })
        .await
        .unwrap_or_else(|_| {
            Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer cleanup outcome unconfirmed",
            ))
        })
    };
    let task_cleanup = async {
        // One shared bound, not a fresh timeout for each task. A failed audit
        // must not prevent settling the other workers.
        let settle_by = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut unsettled = false;
        for (id, mut worker) in task_workers {
            if !matches!(
                tokio::time::timeout_at(settle_by, &mut worker).await,
                Ok(Ok(()))
            ) {
                worker.abort();
                if let Some(orch) = &services.task_orchestrator {
                    let _ = orch.note_unconfirmed(id);
                }
                unsettled = true;
            }
        }
        if unsettled {
            Err(DomainError::new(
                ErrorCode::StateUnknown,
                "task cancellation did not settle; verify target process",
            ))
        } else {
            Ok(())
        }
    };
    let resources_and_transport = async {
        let receipts = tokio::join!(
            output_cleanup,
            browser.shutdown(),
            computer.stop(),
            session_terminal.stop(),
            network_jobs.settle(),
            transfer_cleanup
        );
        let _ = transport.close().await;
        receipts
    };
    // Closing the control route must not wait for a process-group worker's
    // entire settlement budget. Both teardown paths run independently.
    let (
        (
            output_cleanup,
            browser_cleanup,
            computer_cleanup,
            terminal_cleanup,
            network_cleanup,
            transfer_cleanup,
        ),
        task_cleanup,
    ) = tokio::join!(resources_and_transport, task_cleanup);
    resource_cleanup_result([
        ("task-output", output_cleanup),
        ("browser", browser_cleanup),
        ("selected-window", computer_cleanup),
        ("terminal", terminal_cleanup),
        ("network-forward", network_cleanup),
        ("transfer", transfer_cleanup),
        ("task", task_cleanup),
    ])?;
    service_result
}

/// Exactly one terminal notice attempt using the same ordered encrypted
/// stream. The target gate is already closed; delivery is best effort.
async fn terminal_notice(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    session_id: SessionId,
    seq: &mut u64,
    sent: &mut bool,
    reason: &'static str,
) {
    if *sent {
        return;
    }
    *sent = true;
    *seq += 1;
    let message = InnerMessage {
        session_id,
        request_id: RequestId::new(),
        seq: *seq,
        deadline: Utc::now() + Duration::seconds(10),
        body: MessageBody::SessionRevoke(SessionRevokeBody {
            reason: reason.into(),
        }),
    };
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send_encrypted(transport, noise, route_id, &message),
    )
    .await;
}

// Leave room for Noise AEAD overhead, metadata, and encoding changes. Keep a
// contiguous event prefix so after_seq can resume at the last delivered event.
async fn reap_task_workers(
    workers: &mut HashMap<agentlink_domain::TaskId, tokio::task::JoinHandle<()>>,
    cancels: &mut HashMap<agentlink_domain::TaskId, watch::Sender<bool>>,
    orchestrator: Option<&Arc<TaskOrchestrator>>,
) -> Result<(), DomainError> {
    let finished = workers
        .iter()
        .filter(|(_, worker)| worker.is_finished())
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    for id in finished {
        cancels.remove(&id);
        if let Some(worker) = workers.remove(&id) {
            if worker.await.is_err() {
                if let Some(orch) = orchestrator {
                    orch.note_unconfirmed(id)?;
                }
            }
        }
    }
    Ok(())
}
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
