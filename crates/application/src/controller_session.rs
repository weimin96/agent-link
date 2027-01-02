//! Controller connection, ordered RPC admission, and local stop.
use super::*;
use rpc_queue::RpcKind;
use session_confirmation::{DECISION_DELIVERY_GRACE_SECONDS, OWNER_APPROVAL_SECONDS};

// Tolerate ordinary delivery delay but never accept a peer-proposed infinite lease.
fn valid_live_until(until: chrono::DateTime<Utc>) -> bool {
    let now = Utc::now();
    until > now
        && until
            <= now + Duration::seconds(agentlink_identity::authority::CONNECTED_LEASE_SECONDS + 5)
}
fn matches_target_id(id: DeviceId, peer_id: &[u8]) -> bool {
    peer_id == id.to_string().as_bytes()
}
/// Confirmed peer termination and interruption are distinct local observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndReason {
    RemoteRevoked,
    ConnectionLost,
    Expired,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionEnd {
    pub session_id: SessionId,
    pub reason: SessionEndReason,
}
#[derive(Clone, Copy)]
pub(super) enum CloseCause {
    LocalStop,
    Observed(SessionEndReason),
}

/// Only a local projection invalidation; never conveys a grant or opens a
/// remote operation. Receivers follow this exact controller connection.
pub struct ControllerStateSubscription {
    closing: watch::Receiver<bool>,
    live_until: watch::Receiver<chrono::DateTime<Utc>>,
    admission: watch::Receiver<()>,
    queue: watch::Receiver<()>,
}
impl ControllerStateSubscription {
    /// true denotes a critical lifetime/admission transition, false metrics.
    pub async fn changed(&mut self) -> bool {
        tokio::select! { biased;
            _ = self.closing.changed() => true,
            _ = self.live_until.changed() => true,
            _ = self.admission.changed() => true,
            _ = self.queue.changed() => false,
        }
    }
}
fn valid_platform_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl ControllerSession {
    /// Only this task may read/decrypt frames after connection establishment.
    /// RPCs keep the existing ordered gate and consume correlated receipts from
    /// a small bounded inbox. No extra poll/heartbeat on a live WSS connection.
    fn start_receiver(&self, tx: tokio::sync::mpsc::Sender<InnerMessage>) {
        let transport = self.transport.clone();
        let noise = self.noise.clone();
        let weak = Arc::downgrade(&self.inner);
        let mut stop = self.closing.subscribe();
        let mut lifetime = self.live_until.subscribe();
        let session_id = self.session_id;
        tokio::spawn(async move {
            // A renewal must never cancel a receive half-way through consuming
            // an envelope/ACK. Only a terminal deadline may interrupt it.
            let expiry = async {
                loop {
                    let remaining = (*lifetime.borrow() - Utc::now())
                        .to_std()
                        .unwrap_or_default();
                    tokio::select! {
                        _=tokio::time::sleep(remaining)=>if Utc::now()>=*lifetime.borrow(){return;},
                        c=lifetime.changed()=>if c.is_err(){return;},
                    }
                }
            };
            tokio::pin!(expiry);
            loop {
                let cause = tokio::select! {biased;
                    _=wait_for_revoke(&mut stop)=>break,
                    _=&mut expiry=>SessionEndReason::Expired,
                    result=recv_encrypted(&*transport,&noise)=>{
                        match result{
                            Ok(message) if message.session_id==session_id=>{
                                if let MessageBody::SessionRevoke(revoke)=&message.body {
                                    if revoke.reason=="local_owner_stop"{SessionEndReason::RemoteRevoked}
                                    else if revoke.reason=="target_authorization_expired"{SessionEndReason::Expired}
                                    else{SessionEndReason::RemoteRevoked}
                                }else{
                                    // Correlation remains in recv_response_for; only the
                                    // active, ordered RPC may accept this receipt.
                                    if !weak.upgrade().is_some_and(|s|s.rpc_stats.snapshot().active>0){
                                        SessionEndReason::ConnectionLost
                                    }else{
                                        tokio::select!{biased;
                                            _=wait_for_revoke(&mut stop)=>break,
                                            sent=tx.send(message)=>{if sent.is_err(){break;}continue;}
                                        }
                                    }
                                }
                            }
                            _=>SessionEndReason::ConnectionLost,
                        }
                    }
                };
                if let Some(inner) = weak.upgrade() {
                    let s = Self { inner };
                    // First terminal observation wins; a simultaneous local
                    // Stop is never rewritten into a second "peer stopped".
                    if s.close_once(CloseCause::Observed(cause)) {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(1),
                            transport.close(),
                        )
                        .await;
                    }
                }
                break;
            }
        });
    }
    fn close_once(&self, cause: CloseCause) -> bool {
        self.closing.send_if_modified(|closed| {
            if *closed {
                return false;
            }
            let _ = self.end_reason.set(cause);
            *closed = true;
            true
        })
    }
    pub fn end_observation(&self) -> Option<SessionEnd> {
        let reason = match self.end_reason.get() {
            Some(CloseCause::LocalStop) => return None,
            Some(CloseCause::Observed(reason)) => *reason,
            None if Utc::now() >= self.live_until() => SessionEndReason::Expired,
            None if *self.closing.borrow() => SessionEndReason::ConnectionLost,
            None => return None,
        };
        Some(SessionEnd {
            session_id: self.session_id,
            reason,
        })
    }
    pub async fn wait_for_end(&self) {
        let mut stop = self.closing.subscribe();
        let mut live = self.live_until.subscribe();
        loop {
            if self.is_closed() {
                return;
            }
            let remaining = (*live.borrow() - Utc::now()).to_std().unwrap_or_default();
            tokio::select! {
                _=wait_for_revoke(&mut stop)=>return,
                _=tokio::time::sleep(remaining)=>if Utc::now()>=self.live_until(){return;},
                c=live.changed()=>if c.is_err(){return;},
            }
        }
    }
    pub fn subscribe_state_changes(&self) -> ControllerStateSubscription {
        ControllerStateSubscription {
            closing: self.closing.subscribe(),
            live_until: self.live_until.subscribe(),
            admission: self.peer_admission.subscribe(),
            queue: self.rpc_stats.subscribe(),
        }
    }
    /// Convert the monotonic freshness budget into the desktop's UTC
    /// deadline solely for projection scheduling. Admission itself remains
    /// controlled by the original monotonic observation.
    pub fn admission_projection_deadline(&self) -> Option<chrono::DateTime<Utc>> {
        self.peer_admission
            .remaining()
            .and_then(|remaining| chrono::Duration::from_std(remaining).ok())
            .map(|remaining| Utc::now() + remaining)
    }
    pub fn direct_file_kind(&self) -> Option<agentlink_transport::DirectFileKind> {
        self.transport.direct_file_kind()
    }
    pub fn has_direct_file_lane(&self) -> bool {
        self.transport.has_direct_file_lane()
    }
    pub fn direct_file_lane_available(&self) -> bool {
        self.transport.direct_file_lane_available()
    }
    /// Advisory only; a live target always retains the final gate.
    pub fn directory_transfers_available(&self) -> bool {
        self.directory_transfers_v1
    }
    pub(crate) fn check_directory_negotiated(&self, root: &str) -> Result<(), DomainError> {
        if root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT
            && !self.directory_transfers_available()
        {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "peer does not support verified directory transfers",
            ));
        }
        Ok(())
    }
    pub fn target_admission(&self) -> agentlink_domain::readiness::Admission {
        if self.is_closed() {
            agentlink_domain::readiness::Admission::Unknown
        } else {
            self.peer_admission.state()
        }
    }
    pub fn live_until(&self) -> chrono::DateTime<Utc> {
        *self.live_until.borrow()
    }
    fn watch_presence(weak: std::sync::Weak<ControllerConnection>, mut challenge: RequestId) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let s = Self { inner };
                if s.is_closed() {
                    break;
                }
                let remaining = (s.live_until() - Utc::now()).to_std().unwrap_or_default();
                match tokio::time::timeout(remaining, s.prove_presence(challenge)).await {
                    Ok(Ok(next)) => challenge = next,
                    _ => {
                        s.close_once(CloseCause::Observed(SessionEndReason::ConnectionLost));
                        let _ = s.transport.close().await;
                        break;
                    }
                }
            }
        });
    }
    async fn prove_presence(&self, proof: RequestId) -> Result<RequestId, DomainError> {
        // One wire, no consuming another RPC's receipt or interleaving an unacked window.
        let _wire = self.begin_control_rpc().await?;
        let mut pending = PendingReceipt::new(&self.closing);
        let req = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + Duration::seconds(10),
            body: MessageBody::SessionPresence(proof),
        };
        self.send_request(&req, &mut pending).await?;
        let reply = self.recv_response_for(req.request_id, req.deadline).await?;
        if let MessageBody::SessionPresenceAck(ack) = reply.body {
            if reply.session_id == self.session_id
                && reply.request_id == req.request_id
                && ack.next_challenge != proof
                && valid_live_until(ack.live_until)
                && !self.is_closed()
            {
                self.live_until.send_replace(ack.live_until);
                self.peer_admission.observe(ack.target_paused);
                pending.confirm();
                return Ok(ack.next_challenge);
            }
        }
        Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "connection presence acknowledgement missing or invalid",
        ))
    }

    /// Public static key of this authenticated Noise peer. Not a private key
    /// or a session grant; the owner may explicitly pin this exact identity.
    #[must_use]
    pub fn authenticated_target_key(&self) -> [u8; 32] {
        self.noise.remote_public_key()
    }

    /// 主控端通过邀请码连接目标端、完成 Noise XX 握手、核验双方指纹并请求只读协助审批。
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_with_invite(
        relay_url: &str,
        policy: NetworkPolicy,
        preference: TransportPreference,
        controller_identity: &DeviceIdentity,
        controller_alias: &str,
        target_device_id: DeviceId,
        invite_code: &str,
        requested_capabilities: BTreeSet<Capability>,
        peer_registry: &PeerRegistry,
        verifier: &dyn FingerprintVerifier,
    ) -> Result<Self, DomainError> {
        Self::connect_with_invite_stun(
            relay_url,
            policy,
            preference,
            controller_identity,
            controller_alias,
            target_device_id,
            invite_code,
            requested_capabilities,
            peer_registry,
            verifier,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn connect_with_invite_stun(
        relay_url: &str,
        policy: NetworkPolicy,
        preference: TransportPreference,
        controller_identity: &DeviceIdentity,
        controller_alias: &str,
        target_device_id: DeviceId,
        invite_code: &str,
        requested_capabilities: BTreeSet<Capability>,
        peer_registry: &PeerRegistry,
        verifier: &dyn FingerprintVerifier,
        stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    ) -> Result<Self, DomainError> {
        Self::connect_with_invite_ice(
            relay_url,
            policy,
            preference,
            controller_identity,
            controller_alias,
            target_device_id,
            invite_code,
            requested_capabilities,
            peer_registry,
            verifier,
            stun_endpoint,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn connect_with_invite_ice(
        relay_url: &str,
        policy: NetworkPolicy,
        preference: TransportPreference,
        controller_identity: &DeviceIdentity,
        controller_alias: &str,
        target_device_id: DeviceId,
        invite_code: &str,
        requested_capabilities: BTreeSet<Capability>,
        peer_registry: &PeerRegistry,
        verifier: &dyn FingerprintVerifier,
        stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
        turn_config: Option<agentlink_transport::relay_client::TurnConfig>,
    ) -> Result<Self, DomainError> {
        ensure_network_allowed(policy)?;
        let client = RelayHttpClient::new(relay_url)?
            .with_stun_endpoint(stun_endpoint)?
            .with_turn(if policy.allows_p2p_direct() {
                turn_config
            } else {
                None
            })?;
        let (kind, password) = PairingKind::parse(invite_code)?;
        let claimed = client
            .claim_pake_invite(controller_identity.device_id, target_device_id, kind.tag())
            .await?;
        // Role-specific bearer is only attached to the actual paired WSS,
        // never inferred from public route/device IDs.
        let credential =
            if policy.allows_remote_tools() && preference != TransportPreference::HttpsOnly {
                claimed.network_lane_credential.as_ref()
            } else {
                None
            };
        let client = client
            .with_mailbox(claimed.mailbox_credential.clone())
            .with_network_lane_credential(credential);

        let (transport, fallback_reason) = connect_with_policy(
            &client,
            policy,
            preference,
            claimed.route_id,
            controller_identity.device_id,
            claimed.target_device_id,
        )
        .await?;
        let transport_mode = transport.capabilities().mode;

        // 执行 Noise XX 3 步握手（在 payload 1 携带主控 DeviceId 供目标端路由识别）
        let mut initiator = NoiseInitiator::new(controller_identity)?;
        let m1 = initiator.write_msg1(&pairing_metadata::first_message(
            controller_identity.device_id,
        ))?;
        transport.send(wrap_envelope(claimed.route_id, &m1)).await?;

        let env2 =
            match tokio::time::timeout(std::time::Duration::from_secs(30), recv_next(&*transport))
                .await
            {
                Ok(result) => result?,
                Err(_) => {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::Timeout,
                        "peer handshake timed out",
                    ));
                }
            };
        let raw2 = decode_payload(&env2)?;
        // Match the host's authenticated Noise handshake identity, not just the relay receipt.
        let peer_id = initiator.read_msg2(&raw2)?;
        if !matches_target_id(target_device_id, &peer_id) {
            let _ = transport.close().await;
            return Err(DomainError::new(
                ErrorCode::IdentityChanged,
                "对端设备 ID 与指定目标不一致，连接已停止。",
            ));
        }
        let (m3, noise) = initiator.write_msg3_and_finish(&[])?;
        transport.send(wrap_envelope(claimed.route_id, &m3)).await?;

        // A remembered full key mismatch is never replaced by a new code.
        let remote_pub = noise.remote_public_key();
        let already_pinned = peer_registry.verify_peer_key(target_device_id, &remote_pub)?;
        let target_fingerprint = noise.remote_fingerprint();
        let authenticated = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            pairing_auth::controller(
                &*transport,
                &noise,
                claimed.route_id,
                controller_identity.device_id,
                target_device_id,
                kind,
                password,
            ),
        )
        .await;
        if let Err(error) = authenticated
            .unwrap_or_else(|_| Err(DomainError::new(ErrorCode::Timeout, "协助码认证超时")))
        {
            let _ = transport.close().await;
            return Err(error);
        }
        let mut metadata = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            pairing_auth::metadata(
                &*transport,
                &noise,
                claimed.route_id,
                kind,
                true,
                controller_identity.device_id,
                target_device_id,
                controller_alias,
                claimed.controller_public_address,
            ),
        )
        .await
        .map_err(|_| DomainError::new(ErrorCode::Timeout, "设备信息交换超时"))??;
        // The relay's exact UUID->address mapping supplies display only, never identity.
        metadata.public_address = claimed.target_public_address;
        if !tokio::time::timeout(
            std::time::Duration::from_secs(10),
            verifier.verify_authenticated_peer(
                target_device_id,
                &target_fingerprint,
                already_pinned,
                &metadata,
            ),
        )
        .await
        .unwrap_or(false)
        {
            let _ = transport.close().await;
            return Err(DomainError::new(
                ErrorCode::IdentityChanged,
                "设备身份与本地记录不符，已停止连接。",
            ));
        }

        // 发送加密后的 session.request，等待目标端用户本地审批
        let session_id = SessionId::new();
        let requested_files = requested_capabilities.contains(&Capability::FileRead)
            || requested_capabilities.contains(&Capability::FileWrite);
        // Negotiation is only transport readiness. The target will still review
        // each exact service scope and may decline after connection.
        let request_network_reviews = credential.is_some() && transport_mode == TransportMode::Wss;
        let requested_routed =
            if requested_files || requested_capabilities.contains(&Capability::NetworkForward) {
                public_file_lane::RoutedPrivateConfig::from_policy(policy)
            } else {
                None
            };
        let requested_turn = client.turn_config().is_some()
            && (requested_files || requested_capabilities.contains(&Capability::NetworkForward));
        let req_msg = InnerMessage {
            session_id,
            request_id: RequestId::new(),
            seq: 1,
            deadline: Utc::now() + Duration::seconds(OWNER_APPROVAL_SECONDS),
            body: MessageBody::SessionRequest(SessionRequestBody {
                requester_device_id: controller_identity.device_id,
                requester_alias: controller_alias.to_owned(),
                requested_capabilities,
                requested_ttl_seconds: 1800,
                supports_session_confirmation: true,
                supports_connected_lifetime: transport_mode == TransportMode::Wss
                    && transport.loss_signal().is_some(),
                allow_lan_file_lane: requested_files && policy.allows_lan_direct(),
                allow_p2p_file_lane: requested_files && policy.allows_p2p_direct(),
                allow_public_file_lane: requested_files && policy.allows_p2p_direct(),
                allow_turn_relay: requested_turn,
                routed_private_tcp: requested_routed.is_some(),
                async_network_review: request_network_reviews,
                direct_wide_file_windows: requested_files && policy.allows_lan_direct(),
                direct_file_bursts_v1: requested_files && policy.allows_lan_direct(),
                directory_transfers_v1: requested_files,
                data_destination: "controller-device; downstream AI/data use unknown".to_owned(),
            }),
        };
        send_encrypted(&*transport, &noise, claimed.route_id, &req_msg).await?;

        let remaining = (req_msg.deadline + Duration::seconds(DECISION_DELIVERY_GRACE_SECONDS)
            - Utc::now())
        .to_std()
        .unwrap_or_default();
        let decision_msg =
            match tokio::time::timeout(remaining, recv_encrypted(&*transport, &noise)).await {
                Ok(result) => result?,
                Err(_) => {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::Timeout,
                        "target session approval timed out",
                    ));
                }
            };
        if decision_msg.session_id != session_id || decision_msg.request_id != req_msg.request_id {
            let _ = transport.close().await;
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "session decision does not match request",
            ));
        }
        match decision_msg.body {
            MessageBody::SessionDecision(SessionDecisionBody {
                target_paused,
                decision: ApprovalDecision::Approved,
                granted_capabilities,
                expires_at: Some(expires_at),
                target_alias,
                target_os,
                target_arch,
                first_challenge,
                confirmation_challenge,
                lan_file_offer,
                p2p_file_lane,
                public_file_lane,
                turn_relay,
                routed_private_tcp,
                paged_file_list,
                async_network_review,
                direct_wide_file_windows,
                direct_file_bursts_v1,
                directory_transfers_v1,
                ..
            }) if expires_at > Utc::now() => {
                if turn_relay && !requested_turn {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "unrequested TURN relay",
                    ));
                }
                let peer_admission = host_admission::PeerAdmission::default();
                peer_admission.observe(target_paused);
                if routed_private_tcp
                    && (requested_routed.is_none()
                        || !(granted_capabilities.contains(&Capability::FileRead)
                            || granted_capabilities.contains(&Capability::FileWrite)
                            || granted_capabilities.contains(&Capability::NetworkForward)))
                {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "unrequested routed private TCP",
                    ));
                }
                let routed_private = routed_private_tcp.then_some(requested_routed).flatten();
                if first_challenge.is_some()
                    && (transport_mode != TransportMode::Wss
                        || transport.loss_signal().is_none()
                        || !valid_live_until(expires_at))
                {
                    let _ = transport.close().await;
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid connection-bound decision",
                    ));
                }
                if let Err(error) =
                    peer_registry.pin_verified_peer(claimed.target_device_id, remote_pub)
                {
                    let revoke = InnerMessage {
                        session_id,
                        request_id: RequestId::new(),
                        seq: 2,
                        deadline: Utc::now() + Duration::seconds(30),
                        body: MessageBody::SessionRevoke(SessionRevokeBody {
                            reason: "peer_identity_conflict".into(),
                        }),
                    };
                    let _ = send_encrypted(&*transport, &noise, claimed.route_id, &revoke).await;
                    let _ = transport.close().await;
                    return Err(error);
                }
                let direct_budget = direct_file_lane::DirectBudget::new();
                let mut direct_stages = Vec::new();
                let (mut direct_stream, mut next_seq) = if let Some(offer) = lan_file_offer {
                    if !requested_files
                        || !policy.allows_lan_direct()
                        || !(granted_capabilities.contains(&Capability::FileRead)
                            || granted_capabilities.contains(&Capability::FileWrite))
                    {
                        let _ = transport.close().await;
                        return Err(DomainError::new(
                            ErrorCode::ProtocolViolation,
                            "unrequested LAN file lane",
                        ));
                    }
                    direct_stages.push(agentlink_transport::DirectFileKind::Lan);
                    let stream = direct_budget
                        .attempt(
                            std::time::Duration::from_secs(4),
                            direct_file_lane::connect(
                                &offer,
                                controller_identity,
                                remote_pub,
                                session_id,
                                claimed.route_id,
                            ),
                        )
                        .await
                        .flatten();
                    let ready = InnerMessage {
                        session_id,
                        request_id: RequestId::new(),
                        seq: 2,
                        deadline: Utc::now() + Duration::seconds(20),
                        body: MessageBody::FileLaneReady(agentlink_protocol::FileLaneReadyBody {
                            ready: stream.is_some(),
                        }),
                    };
                    direct_budget
                        .signal(send_encrypted(
                            &*transport,
                            &noise,
                            claimed.route_id,
                            &ready,
                        ))
                        .await?;
                    let result = direct_budget
                        .signal(recv_encrypted(&*transport, &noise))
                        .await?;
                    if result.session_id != session_id || result.request_id != ready.request_id {
                        let _ = transport.close().await;
                        return Err(DomainError::new(
                            ErrorCode::ProtocolViolation,
                            "LAN file negotiation receipt mismatch",
                        ));
                    }
                    let stream = match result.body {
                        MessageBody::FileLaneReady(agentlink_protocol::FileLaneReadyBody {
                            ready: true,
                        }) if stream.is_some() => stream,
                        MessageBody::FileLaneReady(agentlink_protocol::FileLaneReadyBody {
                            ready: false,
                        }) => None,
                        _ => {
                            let _ = transport.close().await;
                            return Err(DomainError::new(
                                ErrorCode::ProtocolViolation,
                                "LAN file negotiation receipt invalid",
                            ));
                        }
                    };
                    (stream, 3)
                } else {
                    (None, 2)
                };
                if direct_stream.is_none() && (p2p_file_lane || public_file_lane) {
                    if !requested_files
                        || !policy.allows_p2p_direct()
                        || !(granted_capabilities.contains(&Capability::FileRead)
                            || granted_capabilities.contains(&Capability::FileWrite))
                    {
                        let _ = transport.close().await;
                        return Err(DomainError::new(
                            ErrorCode::ProtocolViolation,
                            "unrequested P2P file lane",
                        ));
                    }
                    let ctx = direct_file_lane::Negotiation {
                        transport: &*transport,
                        noise: &noise,
                        route: claimed.route_id,
                        session: session_id,
                        identity: controller_identity,
                        budget: direct_budget,
                    };
                    if public_file_lane {
                        if routed_private.is_some() {
                            direct_stages
                                .push(agentlink_transport::DirectFileKind::RoutedPrivateTcp);
                        }
                        direct_stages.push(agentlink_transport::DirectFileKind::PublicTcp);
                        direct_stream = Box::pin(public_file_lane::controller(
                            &ctx,
                            &mut next_seq,
                            routed_private.as_ref(),
                        ))
                        .await?;
                    }
                    if direct_stream.is_none() && p2p_file_lane {
                        direct_stages.push(agentlink_transport::DirectFileKind::P2p);
                        direct_stream = Box::pin(
                            ctx.controller_with_turn(
                                direct_budget
                                    .attempt(std::time::Duration::from_secs(3), client.stun_uri())
                                    .await
                                    .flatten(),
                                public_file_lane,
                                &mut next_seq,
                                client.turn_config().filter(|_| turn_relay),
                            ),
                        )
                        .await?;
                    }
                }
                if let Some(challenge) = confirmation_challenge {
                    session_confirmation::controller_confirm(
                        &*transport,
                        &noise,
                        claimed.route_id,
                        session_id,
                        challenge,
                        &mut next_seq,
                    )
                    .await?;
                }
                let direct_file_negotiation =
                    direct_budget.report(direct_stages, direct_stream.as_ref());
                let transport = direct_file_lane::wrap_negotiated(
                    transport,
                    direct_stream,
                    direct_wide_file_windows && requested_files && policy.allows_lan_direct(),
                    direct_file_bursts_v1 && requested_files && policy.allows_lan_direct(),
                );
                let (wire_tx, wire_rx) = tokio::sync::mpsc::channel(2);
                let inner = Arc::new(ControllerConnection {
                    session_id,
                    route_id: claimed.route_id,
                    target_device_id: claimed.target_device_id,
                    target_public_address: metadata.public_address,
                    target_os: target_os.filter(|v| valid_platform_token(v)),
                    target_arch: target_arch.filter(|v| valid_platform_token(v)),
                    target_fingerprint,
                    target_alias: target_alias
                        .as_deref()
                        .and_then(|s| agentlink_domain::device_name(s).ok()),
                    connected_at: Utc::now(),
                    transport_mode,
                    fallback_reason,
                    direct_file_negotiation,
                    granted_capabilities: granted_capabilities.clone(),
                    paged_file_list,
                    directory_transfers_v1: directory_transfers_v1 && requested_files,
                    live_until: watch::channel(expires_at).0,
                    peer_admission,
                    transport_loss: transport.loss_signal(),
                    until_disconnect: first_challenge.is_some(),
                    transport: Arc::from(transport),
                    noise: Arc::new(noise),
                    inbox: tokio::sync::Mutex::new(wire_rx),
                    end_reason: std::sync::OnceLock::new(),
                    seq: AtomicU64::new(next_seq),
                    rpc_gate: tokio::sync::Mutex::new(()),
                    normal_operation_gate: tokio::sync::Mutex::new(()),
                    rpc_stats: rpc_queue::RpcQueueStats::default(),
                    closing: watch::channel(false).0,
                    network_registry: network_tunnel::NetworkRegistry::default(),
                    network_context: if (granted_capabilities.contains(&Capability::NetworkForward)
                        || (request_network_reviews && async_network_review))
                        && policy.allows_remote_tools()
                        && transport_mode == TransportMode::Wss
                    {
                        claimed.network_lane_credential.clone().map(|credential| {
                            network_tunnel::NetworkContext {
                                client: client.clone(),
                                turn_relay,
                                policy,
                                identity: controller_identity.clone(),
                                credential,
                                routed_private: routed_private.clone(),
                                async_review: request_network_reviews && async_network_review,
                            }
                        })
                    } else {
                        None
                    },
                });
                let session = Self { inner };
                session.start_receiver(wire_tx);
                if let Some(proof) = first_challenge {
                    // Establish the initial live proof now, not after the first
                    // periodic 20s tick. Publication requires an actual ACK.
                    let result = tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        session.prove_presence(proof),
                    )
                    .await;
                    let next = match result {
                        Ok(Ok(next)) => next,
                        Ok(Err(error)) => {
                            session.request_local_stop();
                            let _ = session.transport.close().await;
                            return Err(error);
                        }
                        Err(_) => {
                            session.request_local_stop();
                            let _ = session.transport.close().await;
                            return Err(DomainError::new(
                                ErrorCode::Timeout,
                                "initial session presence not confirmed",
                            ));
                        }
                    };
                    Self::watch_presence(Arc::downgrade(&session.inner), next);
                }
                Ok(session)
            }
            MessageBody::SessionDecision(SessionDecisionBody {
                decision: ApprovalDecision::Denied,
                reason,
                ..
            }) => {
                let _ = transport.close().await;
                let reason =
                    reason.unwrap_or_else(|| "target owner denied session request".to_owned());
                Err(DomainError::new(
                    if reason == "approval_timeout" {
                        ErrorCode::Timeout
                    } else {
                        ErrorCode::PermissionDenied
                    },
                    reason,
                ))
            }
            MessageBody::Error(err) => {
                let _ = transport.close().await;
                Err(DomainError::new(err.code, err.message))
            }
            _ => {
                let _ = transport.close().await;
                Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "unexpected response to session.request",
                ))
            }
        }
    }

    // A Noise channel has one ordered response stream. CLI processes and GUI
    // callers may be concurrent, but RPCs must not consume each other's frames.
    pub(super) async fn begin_rpc(&self) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        self.begin_scheduled_rpc(RpcKind::Operation).await
    }

    pub(super) async fn begin_observation(&self) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        self.begin_scheduled_rpc(RpcKind::Observation).await
    }

    /// Bounded I/O for an already approved PTY. Opening the terminal still
    /// needs the normal operation gate; stop always has reserved priority.
    pub(super) async fn begin_terminal_activity(
        &self,
    ) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        self.begin_scheduled_rpc(RpcKind::TerminalActivity).await
    }

    pub(super) async fn begin_control_rpc(&self) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        self.begin_scheduled_rpc(RpcKind::Control).await
    }
    pub(super) async fn begin_transfer_frame(
        &self,
    ) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        self.begin_scheduled_rpc(RpcKind::TransferFrame).await
    }
    pub(super) async fn begin_bulk_transfer(
        &self,
    ) -> Result<rpc_queue::BulkPermit<'_>, DomainError> {
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session locally closed",
            ));
        }
        let ticket = self.rpc_stats.wait(RpcKind::Operation)?;
        let guard = self
            .wait_scheduled_lock(&self.normal_operation_gate)
            .await?;
        Ok(ticket.acquire_bulk(guard))
    }
    async fn wait_scheduled_lock<'a>(
        &self,
        gate: &'a tokio::sync::Mutex<()>,
    ) -> Result<tokio::sync::MutexGuard<'a, ()>, DomainError> {
        let mut closing = self.closing.subscribe();
        let remaining = (self.live_until() - Utc::now())
            .to_std()
            .unwrap_or_default();
        let guard = tokio::select! {
            biased;
            _=wait_for_revoke(&mut closing)=>return Err(DomainError::new(ErrorCode::SessionRevoked,"session locally closed while queued")),
            _=tokio::time::sleep(remaining)=>return Err(DomainError::new(ErrorCode::SessionExpired,"session expired while queued")),
            gate=gate.lock()=>gate,
        };
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session locally closed",
            ));
        }
        Ok(guard)
    }
    async fn begin_scheduled_rpc(
        &self,
        kind: RpcKind,
    ) -> Result<rpc_queue::RpcPermit<'_>, DomainError> {
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session locally closed",
            ));
        }
        let ticket = self.rpc_stats.wait(kind)?;
        // New operations and approval-bearing RPCs retain whole-file exclusion.
        // Read-only status and existing approved PTY I/O may use the bounded
        // FIFO wire between durable groups, behind any queued urgent controls.
        let normal = if kind == RpcKind::Operation {
            Some(
                self.wait_scheduled_lock(&self.normal_operation_gate)
                    .await?,
            )
        } else {
            None
        };
        let wire = loop {
            let guard = self.wait_scheduled_lock(&self.rpc_gate).await?;
            if kind == RpcKind::Control || !self.rpc_stats.has_control_waiters() {
                break guard;
            }
            drop(guard);
            let mut closing = self.closing.subscribe();
            let remaining = (self.live_until() - Utc::now())
                .to_std()
                .unwrap_or_default();
            tokio::select! {
                biased;
                _=wait_for_revoke(&mut closing)=>return Err(DomainError::new(ErrorCode::SessionRevoked,"session locally closed while queued")),
                _=tokio::time::sleep(remaining)=>return Err(DomainError::new(ErrorCode::SessionExpired,"session expired while queued")),
                _=self.rpc_stats.wait_for_controls()=>{},
            }
        };
        Ok(ticket.acquire(wire, normal))
    }

    #[must_use]
    pub fn rpc_queue(&self) -> RpcQueueSnapshot {
        self.rpc_stats.snapshot()
    }

    /// A locally rejected, unsent request has no remote side effects and cannot
    /// desynchronize the ordered channel. Once encryption succeeds an ambiguous
    /// send/receive must never be replayed on this channel.
    pub(super) async fn send_request(
        &self,
        msg: &InnerMessage,
        receipt: &mut PendingReceipt<'_>,
    ) -> Result<(), DomainError> {
        let plaintext = match msg.encode() {
            Ok(plain) => plain,
            Err(err) => {
                receipt.confirm();
                return Err(err);
            }
        };
        // Noise's size check runs before the stateful write (see encrypt).
        // Other encryption failures cannot certify an unused nonce.
        let bytes = match self.noise.encrypt(&plaintext) {
            Ok(bytes) => bytes,
            Err(err) if err.code() == ErrorCode::MessageTooLarge => {
                receipt.confirm();
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        self.rpc_io(
            msg.deadline,
            "sending request",
            self.transport.send(wrap_envelope(self.route_id, &bytes)),
        )
        .await
    }
    pub(super) async fn rpc_io<T>(
        &self,
        deadline: chrono::DateTime<Utc>,
        phase: &'static str,
        io: impl std::future::Future<Output = Result<T, DomainError>>,
    ) -> Result<T, DomainError> {
        let live_until = self.live_until();
        let budget = rpc_remaining(deadline, live_until, Utc::now());
        let expired = || {
            if live_until <= deadline {
                DomainError::new(
                    ErrorCode::SessionExpired,
                    format!("session expired while {phase}; reconnect required"),
                )
            } else {
                DomainError::new(
                    ErrorCode::Timeout,
                    format!("RPC deadline elapsed while {phase}; reconnect required"),
                )
            }
        };
        let mut closing = self.closing.subscribe();
        let result = if budget.is_zero() {
            Err(expired())
        } else {
            tokio::select! {
                biased;
                _ = wait_for_revoke(&mut closing) => return Err(DomainError::new(ErrorCode::SessionRevoked,"session locally closed")),
                _ = tokio::time::sleep(budget) => Err(expired()),
                v = io => v,
            }
        };
        if let Err(error) = &result {
            self.close_once(CloseCause::Observed(
                if error.code() == ErrorCode::SessionExpired {
                    SessionEndReason::Expired
                } else {
                    SessionEndReason::ConnectionLost
                },
            ));
            let _ = self.transport.close().await;
        }
        result
    }
    pub(super) async fn recv_response_for(
        &self,
        request: RequestId,
        deadline: chrono::DateTime<Utc>,
    ) -> Result<InnerMessage, DomainError> {
        let message = self
            .rpc_io(deadline, "waiting for receipt", async {
                self.inbox.lock().await.recv().await.ok_or_else(|| {
                    DomainError::new(ErrorCode::SessionRevoked, "session receive stream ended")
                })
            })
            .await?;
        if message.session_id != self.session_id
            || (!matches!(&message.body, MessageBody::SessionRevoke(_))
                && message.request_id != request)
            || matches!(&message.body,MessageBody::Error(e) if e.request_id!=request)
        {
            self.closing.send_replace(true);
            let _ = self.transport.close().await;
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "uncorrelated response; reconnect required",
            ));
        }
        if let MessageBody::SessionRevoke(revoke) = &message.body {
            self.closing.send_replace(true);
            let reason: String = revoke
                .reason
                .chars()
                .filter(|c| !c.is_control())
                .take(240)
                .collect();
            let _ = self.transport.close().await;
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                format!("target revoked session: {reason}"),
            ));
        }
        if matches!(&message.body,MessageBody::Error(e) if matches!(e.code, ErrorCode::SessionExpired | ErrorCode::SessionRevoked))
        {
            self.closing.send_replace(true);
        }
        if matches!(&message.body, MessageBody::Error(err) if err.code == ErrorCode::PermissionDenied && err.target_paused == Some(true))
        {
            self.peer_admission.observe(Some(true));
        }
        Ok(message)
    }

    /// 执行已授权的只读设备信息查询（`agentlink info`）。
    pub async fn query_info(&self) -> Result<InfoResponseBody, DomainError> {
        self.query_info_extended(None, None, false).await
    }
    pub async fn query_environment(
        &self,
        request: agentlink_protocol::EnvironmentRequest,
    ) -> Result<crate::diagnostics::DiagnosticBundle, DomainError> {
        Ok(self.query_bound_environment(request, false).await?.0)
    }
    pub(crate) async fn query_bound_environment(
        &self,
        request: agentlink_protocol::EnvironmentRequest,
        retain: bool,
    ) -> Result<
        (
            crate::diagnostics::DiagnosticBundle,
            Option<agentlink_protocol::BaselineApproval>,
        ),
        DomainError,
    > {
        request.validate()?;
        let response = self
            .query_info_extended(Some(request.clone()), None, retain)
            .await?;
        let value = response.environment.ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "peer does not support environment snapshots",
            )
        })?;
        let bundle: crate::diagnostics::DiagnosticBundle =
            serde_json::from_value(value).map_err(|_| {
                DomainError::new(ErrorCode::ProtocolViolation, "invalid environment snapshot")
            })?;
        bundle.validate()?;
        if bundle.content.platform != response.os
            || bundle.content.architecture != response.arch
            || bundle.content.app_version != response.app_version
            || bundle.content.project_markers.is_some() != request.include_project
            || bundle.content.project_facts.is_some() != request.include_project
            || bundle
                .content
                .loopback_ports
                .as_ref()
                .map(|m| m.keys().copied().collect::<std::collections::BTreeSet<_>>())
                .unwrap_or_default()
                != request.loopback_ports.iter().copied().collect()
            || (!request.probe_tools
                && bundle
                    .content
                    .tool_versions
                    .values()
                    .any(|probe| !matches!(probe, crate::diagnostics::ToolProbe::NotRequested)))
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "environment snapshot exceeds approved scope",
            ));
        }
        if retain != response.baseline_approval.is_some()
            || (!request.include_project
                && response
                    .baseline_approval
                    .as_ref()
                    .is_some_and(|s| s.project_scope_id.is_some()))
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "peer did not confirm the requested baseline retention",
            ));
        }
        Ok((bundle, response.baseline_approval))
    }
    pub async fn review_workflow(
        &self,
        plan: agentlink_protocol::WorkflowPlan,
    ) -> Result<agentlink_protocol::WorkflowReviewReceipt, DomainError> {
        let digest = plan.digest()?;
        let response = self
            .query_info_extended(None, Some(plan.clone()), false)
            .await?;
        let receipt = response.workflow_review.ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "peer does not support workflow review",
            )
        })?;
        if receipt.session_id != self.session_id
            || receipt.plan_id != plan.plan_id
            || receipt.plan_sha256 != digest
            || receipt.steps.len() != plan.steps.len()
            || receipt.steps.iter().zip(&plan.steps).any(|(r, s)| {
                r.request_id != s.request_id
                    || r.action_name != s.action_name
                    || r.definition_sha256.len() != 64
            })
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "workflow review receipt identity mismatch",
            ));
        }
        Ok(receipt)
    }
    async fn query_info_extended(
        &self,
        diagnostics: Option<agentlink_protocol::EnvironmentRequest>,
        workflow: Option<agentlink_protocol::WorkflowPlan>,
        retain_environment_baseline: bool,
    ) -> Result<InfoResponseBody, DomainError> {
        let request = InfoRequestBody {
            include_runtime_summary: true,
            retain_environment_baseline,
            diagnostics,
            workflow,
        };
        let kind = info_rpc_kind(&request);
        let _rpc = self.begin_scheduled_rpc(kind).await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        // A plain, already-authorized info query has no human approval to
        // wait for. Its response budget must match the declared wire deadline.
        // Keep the longer wait for environment and workflow review requests.
        let budget = info_response_budget(kind == RpcKind::Operation);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now()
                + Duration::from_std(budget)
                    .map_err(|_| DomainError::invalid_argument("invalid info response budget"))?,
            body: MessageBody::InfoRequest(request),
        };
        self.send_request(&msg, &mut receipt).await?;

        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::InfoResponse(info)
                if resp.session_id == self.session_id
                    && resp.request_id == msg.request_id
                    && info.device_id == self.target_device_id =>
            {
                receipt.confirm();
                self.peer_admission.observe(info.target_paused);
                Ok(info)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                receipt.confirm();
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked by target: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to info.request",
            )),
        }
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.closing.borrow() || Utc::now() >= self.live_until()
    }

    /// Synchronously prevent new local operations and interrupt pending RPCs.
    /// The caller receiving true owns the best-effort notification attempt.
    pub fn request_local_stop(&self) -> bool {
        self.close_once(CloseCause::LocalStop)
    }

    /// 主动断开并通知目标端撤销会话。
    pub async fn disconnect(&self, reason: &str) -> Result<(), DomainError> {
        if !self.request_local_stop() {
            return self.transport.close().await;
        }
        self.notify_after_local_stop(reason).await
    }

    /// Network notification is separate from the owner's local stop decision.
    /// Only call after successfully claiming the local stop.
    pub async fn notify_after_local_stop(&self, reason: &str) -> Result<(), DomainError> {
        if !*self.closing.borrow() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "local stop required before notifying",
            ));
        }
        let _rpc = self.rpc_gate.lock().await;
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::SessionRevoke(SessionRevokeBody {
                reason: reason.to_owned(),
            }),
        };
        let _ = send_encrypted(&*self.transport, &self.noise, self.route_id, &msg).await;
        self.transport.close().await
    }
}

fn rpc_remaining(
    deadline: chrono::DateTime<Utc>,
    live_until: chrono::DateTime<Utc>,
    now: chrono::DateTime<Utc>,
) -> std::time::Duration {
    (deadline.min(live_until) - now)
        .to_std()
        .unwrap_or_default()
}

fn info_response_budget(requires_owner_review: bool) -> std::time::Duration {
    std::time::Duration::from_secs(if requires_owner_review { 120 } else { 30 })
}

// Only the plain device snapshot may share the bounded wire between file
// windows. New request fields must be classified explicitly here.
fn info_rpc_kind(request: &InfoRequestBody) -> RpcKind {
    match request {
        InfoRequestBody {
            diagnostics: None,
            workflow: None,
            retain_environment_baseline: false,
            include_runtime_summary: _,
        } => RpcKind::Observation,
        _ => RpcKind::Operation,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn read_deadline_consumes_send_time_and_never_outlives_lease() {
        use super::*;
        let start = Utc::now();
        let deadline = start + Duration::seconds(30);
        assert_eq!(
            rpc_remaining(
                deadline,
                start + Duration::hours(1),
                start + Duration::seconds(7)
            )
            .as_secs(),
            23
        );
        assert_eq!(
            rpc_remaining(
                deadline,
                start + Duration::seconds(11),
                start + Duration::seconds(7)
            )
            .as_secs(),
            4
        );
        assert!(rpc_remaining(
            deadline,
            start + Duration::hours(1),
            deadline + Duration::seconds(1)
        )
        .is_zero());
    }
    #[test]
    fn basic_info_deadline_does_not_inherit_owner_approval_wait() {
        assert_eq!(super::info_response_budget(false).as_secs(), 30);
        assert_eq!(super::info_response_budget(true).as_secs(), 120);
    }
    #[test]
    fn only_plain_info_can_interleave_with_bulk() {
        use super::*;
        let plain = InfoRequestBody {
            include_runtime_summary: true,
            retain_environment_baseline: false,
            diagnostics: None,
            workflow: None,
        };
        assert!(info_rpc_kind(&plain) == RpcKind::Observation);
        for request in [
            InfoRequestBody {
                retain_environment_baseline: true,
                ..plain.clone()
            },
            InfoRequestBody {
                diagnostics: Some(agentlink_protocol::EnvironmentRequest {
                    probe_tools: false,
                    include_project: false,
                    loopback_ports: vec![],
                }),
                ..plain.clone()
            },
            InfoRequestBody {
                workflow: Some(agentlink_protocol::WorkflowPlan {
                    plan_id: RequestId::new(),
                    title: "review".into(),
                    steps: vec![],
                }),
                ..plain
            },
        ] {
            assert!(info_rpc_kind(&request) == RpcKind::Operation);
        }
    }
}

#[cfg(test)]
mod target_id_tests {
    use super::*;
    #[test]
    fn handshake_identity_must_equal_the_requested_device() {
        let expected = DeviceId::new();
        assert!(matches_target_id(expected, expected.to_string().as_bytes()));
        assert!(!matches_target_id(
            expected,
            DeviceId::new().to_string().as_bytes()
        ));
        assert!(!matches_target_id(expected, b""));
    }
}

#[cfg(test)]
mod termination_tests {
    use super::*;
    use agentlink_transport::InMemoryTransport;

    fn connected_fixture(
    ) -> Result<(ControllerSession, InMemoryTransport, NoiseChannel), DomainError> {
        let origin = DeviceIdentity::generate()?;
        let target = DeviceIdentity::generate()?;
        let mut a = NoiseInitiator::new(&origin)?;
        let mut b = NoiseResponder::new(&target)?;
        b.read_msg1(&a.write_msg1(b"fixture")?)?;
        a.read_msg2(&b.write_msg2(b"fixture")?)?;
        let (m3, noise) = a.write_msg3_and_finish(b"fixture")?;
        let (_, peer_noise) = b.read_msg3_and_finish(&m3)?;
        let (wire, peer) = InMemoryTransport::pair(8, Default::default(), Default::default());
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let s = ControllerSession {
            inner: Arc::new(ControllerConnection {
                paged_file_list: false,
                directory_transfers_v1: false,
                session_id: SessionId::new(),
                route_id: RouteId::new(),
                target_device_id: target.device_id,
                target_alias: None,
                target_public_address: None,
                target_os: None,
                target_arch: None,
                target_fingerprint: target.fingerprint(),
                connected_at: Utc::now(),
                transport_mode: TransportMode::InMemory,
                fallback_reason: None,
                direct_file_negotiation: None,
                granted_capabilities: [Capability::Diagnostics].into_iter().collect(),
                until_disconnect: false,
                live_until: watch::channel(Utc::now() + Duration::minutes(1)).0,
                peer_admission: Default::default(),
                transport_loss: None,
                transport: Arc::new(wire),
                noise: Arc::new(noise),
                inbox: tokio::sync::Mutex::new(rx),
                end_reason: std::sync::OnceLock::new(),
                seq: AtomicU64::new(1),
                rpc_gate: Default::default(),
                normal_operation_gate: Default::default(),
                rpc_stats: Default::default(),
                closing: watch::channel(false).0,
                network_registry: Default::default(),
                network_context: None,
            }),
        };
        s.start_receiver(tx);
        Ok((s, peer, peer_noise))
    }

    async fn target_stop(
        s: &ControllerSession,
        peer: &dyn Transport,
        noise: &NoiseChannel,
        id: SessionId,
    ) -> Result<(), DomainError> {
        send_encrypted(
            peer,
            noise,
            s.route_id,
            &InnerMessage {
                session_id: id,
                request_id: RequestId::new(),
                seq: 1,
                deadline: Utc::now() + Duration::seconds(10),
                body: MessageBody::SessionRevoke(SessionRevokeBody {
                    reason: "local_owner_stop".into(),
                }),
            },
        )
        .await
    }

    #[tokio::test]
    async fn idle_revoke_wakes_once_and_prevents_new_rpc() -> Result<(), DomainError> {
        let (s, peer, noise) = connected_fixture()?;
        let registry = ControllerRegistry::new(1);
        let s = Arc::new(s);
        registry.publish(s.clone())?;
        target_stop(&s, &peer, &noise, s.session_id).await?;
        tokio::time::timeout(std::time::Duration::from_secs(1), s.wait_for_end())
            .await
            .map_err(|_| DomainError::new(ErrorCode::Timeout, "fixture end wait"))?;
        assert_eq!(
            s.end_observation(),
            Some(SessionEnd {
                session_id: s.session_id,
                reason: SessionEndReason::RemoteRevoked
            })
        );
        assert!(s.begin_rpc().await.is_err());
        assert!(!s.request_local_stop());
        let before = registry.snapshot()?;
        assert!(before.0.is_empty() && before.1.len() == 1);
        assert_eq!(registry.take_closed()?.len(), 1);
        assert_eq!(registry.take_closed()?.len(), 0);
        assert_eq!(registry.snapshot()?.1, before.1);
        Ok(())
    }

    #[tokio::test]
    async fn local_stop_and_wrong_session_revoke_cannot_fabricate_remote_disconnect(
    ) -> Result<(), DomainError> {
        let (s, peer, noise) = connected_fixture()?;
        assert!(s.request_local_stop());
        let _ = target_stop(&s, &peer, &noise, s.session_id).await;
        assert!(s.end_observation().is_none());

        let (s, peer, noise) = connected_fixture()?;
        target_stop(&s, &peer, &noise, SessionId::new()).await?;
        tokio::time::timeout(std::time::Duration::from_secs(1), s.wait_for_end())
            .await
            .map_err(|_| DomainError::new(ErrorCode::Timeout, "fixture end wait"))?;
        assert_eq!(
            s.end_observation().map(|e| e.reason),
            Some(SessionEndReason::ConnectionLost)
        );
        Ok(())
    }
}
