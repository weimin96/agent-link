//! Session admission, immutable owner review and ephemeral listener lifecycle.
use super::{
    connection,
    http_proxy::ProxyFrontend,
    local_rules::{narrow_requested_scope, LocalProxyRules, ProxyBinding},
    mux,
    scope::{ApprovedScope, Destination, Scope},
    socks::LocalAuth,
    *,
};
use crate::{
    direct_file_lane::{self, DirectBudget, DirectStream, Negotiation},
    public_file_lane, recv_encrypted_cancellable, send_encrypted, wait_for_revoke, ApprovalPrompt,
    ControllerSession, HostOperationGate, PendingReceipt,
};
use agentlink_domain::{Capability, MessageId};
use agentlink_identity::{AuditEvent, AuditSink, LocalSessionAuthority, NoiseChannel};
use agentlink_protocol::{
    InnerMessage, MessageBody, NetworkOpenBody, NetworkOpenedBody, NetworkReadyBody,
    NetworkReviewAction, NetworkReviewRequest,
};
use agentlink_transport::{network_lane::NetworkLane, Transport};
use chrono::{Duration as ChronoDuration, Utc};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};

pub(super) const MAX_RULES: usize = 8;
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
async fn wait_invalid(live: &(dyn Fn() -> bool + Send + Sync)) {
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    while live() {
        interval.tick().await;
    }
}
fn scope_for(targets: &[NetworkRule]) -> Result<Scope, DomainError> {
    let destinations = targets
        .iter()
        .map(|r| Destination::new(&r.host, r.port))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("invalid exact network destination"))?;
    Scope::new(destinations).map_err(|_| invalid("invalid exact network destination list"))
}
fn wire_targets(scope: &Scope) -> Vec<NetworkRule> {
    scope
        .rules()
        .iter()
        .map(|d| NetworkRule {
            host: d.host.clone(),
            port: d.port,
        })
        .collect()
}
fn path_name(stream: &Option<DirectStream>) -> String {
    match stream.as_ref().map(|s| s.kind) {
        Some(agentlink_transport::DirectFileKind::Lan) => "lan",
        Some(agentlink_transport::DirectFileKind::PublicTcp) => "public_tcp",
        Some(agentlink_transport::DirectFileKind::RoutedPrivateTcp) => "routed_private_tcp",
        Some(agentlink_transport::DirectFileKind::P2p) => "p2p",
        Some(agentlink_transport::DirectFileKind::TurnRelay) => "turn",
        None => "relay",
    }
    .into()
}
async fn lane(
    context: &NetworkContext,
    route: RouteId,
    session: SessionId,
    peer: DeviceId,
    grant: RequestId,
    direct: Option<DirectStream>,
) -> Result<Arc<dyn direct_file_lane::FrameIo>, DomainError> {
    if let Some(stream) = direct {
        return Ok(connection::direct_io(stream));
    }
    let lane = NetworkLane::connect(
        &context.client,
        context.policy,
        route,
        session,
        context.identity.device_id,
        peer,
        grant,
        &context.credential,
    )
    .await?;
    Ok(connection::relay_io(lane))
}

impl NetworkRegistry {
    async fn check_capacity(&self) -> Result<(), DomainError> {
        let mut registry = self.0.lock().await;
        if registry.values().any(|r| r.cleanup_unknown()) {
            return Err(cleanup_unconfirmed());
        }
        registry.retain(|_, r| !(r.worker.is_finished() && r.metrics.ended.get().is_some()));
        if registry.len() >= MAX_RULES {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "too many active network rules",
            ));
        }
        Ok(())
    }
    async fn stop(
        &self,
        id: RequestId,
        budget: Duration,
    ) -> Result<NetworkStopReason, DomainError> {
        let running = self
            .0
            .lock()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(|| invalid("unknown local forwarding rule"))?;
        let reason = running.stop_and_join(budget).await?;
        let mut registry = self.0.lock().await;
        if registry.get(&id).is_some_and(|r| Arc::ptr_eq(r, &running)) {
            registry.remove(&id);
        }
        Ok(reason)
    }
}

impl ControllerSession {
    /// Capability to request per-rule approval, not permission to forward.
    #[must_use]
    pub fn network_requests_available(&self) -> bool {
        self.network_context.as_ref().is_some_and(|ctx| {
            ctx.async_review
                || self
                    .granted_capabilities
                    .contains(&Capability::NetworkForward)
        }) && !self.is_closed()
    }

    pub async fn network_start(
        &self,
        request: NetworkRequest,
    ) -> Result<NetworkStatus, DomainError> {
        self.network_start_local(request, false)
            .await
            .map(|(status, _)| status)
    }
    /// Desktop integration only. The existing explicit local-client approval
    /// remains the wire contract; there is no new remote network permission.
    pub async fn prepare_system_proxy(
        &self,
        request: NetworkRequest,
    ) -> Result<PreparedSystemProxy, DomainError> {
        if request.mode != NetworkMode::BrowserSocks5 {
            return Err(invalid("系统代理须明确申请本机兼容代理"));
        }
        let (_, prepared) = self.network_start_local(request, true).await?;
        prepared.ok_or_else(disconnected)
    }
    /// Select an exact local destination subset BEFORE a new target approval.
    /// Old bookmarks or broad requests never implicitly permit another route.
    /// Omitted destinations remain DIRECT; a different selection must use a
    /// separate explicitly approved grant and its own local lease.
    pub async fn prepare_system_proxy_with_destinations(
        &self,
        mut request: NetworkRequest,
        selected: Vec<NetworkRule>,
    ) -> Result<PreparedSystemProxy, DomainError> {
        let original = scope_for(&request.targets)?;
        let selected = narrow_requested_scope(&original, scope_for(&selected)?)
            .map_err(|_| invalid("代理服务超出本次指定范围"))?;
        request.targets = wire_targets(&selected);
        self.prepare_system_proxy(request).await
    }
    async fn network_start_local(
        &self,
        request: NetworkRequest,
        scoped_http: bool,
    ) -> Result<(NetworkStatus, Option<PreparedSystemProxy>), DomainError> {
        let context = self.network_context.as_ref().ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "双方未启用网络转发或中继未开放实时网络通道",
            )
        })?;
        // A cached pause is advisory; live target admission rejects new
        // operations and distinguishes a current pause from a completed resume.
        if !self.network_requests_available() {
            return Err(unauthorized());
        }
        let local_port = request.local_port;
        let scope = scope_for(&request.targets)?;
        let request = NetworkOpenBody {
            mode: request.mode,
            targets: wire_targets(&scope),
            allow_lan: context.policy.allows_lan_direct(),
            allow_public: context.policy.allows_p2p_direct(),
        };
        request.validate()?;
        self.network_start_inner(request, scope, context, local_port, scoped_http)
            .await
    }
    async fn network_start_inner(
        &self,
        request: NetworkOpenBody,
        scope: Scope,
        context: &NetworkContext,
        local_port: u16,
        scoped_http: bool,
    ) -> Result<(NetworkStatus, Option<PreparedSystemProxy>), DomainError> {
        // Older peers use the original synchronous approved-open exchange.
        // New peers hold the ordered RPC only for bounded review interactions
        // and final activation/path negotiation (no concurrent cipher reads).
        self.network_registry.check_capacity().await?;
        let mut review = if context.async_review {
            Some(self.request_network_review(&request).await?)
        } else {
            None
        };
        // New peers must be explicitly approved before a local port is bound.
        // If binding fails, ReviewLease withdraws the unused approval.
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, local_port))
            .await
            .map_err(|_| invalid("本地端口不可用"))?;
        let port = listener.local_addr().map_err(|_| disconnected())?.port();
        let (frontend, pac_url) = if scoped_http {
            let prepared =
                ProxyFrontend::prepare(listener, scope.clone()).map_err(|_| disconnected())?;
            let url = prepared.pac_url();
            (mux::ControllerFrontend::Http(prepared), Some(url))
        } else {
            (mux::ControllerFrontend::Socket(listener), None)
        };
        let auth = if request.mode == NetworkMode::Socks5 {
            Some(Arc::new(LocalAuth::generate().map_err(|_| disconnected())?))
        } else {
            None
        };
        let _rpc = self.begin_rpc().await?;
        self.network_registry.check_capacity().await?;
        let id = RequestId::new();
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + ChronoDuration::seconds(120),
            body: match &review {
                Some(lease) => MessageBody::NetworkReview(NetworkReviewRequest {
                    ticket: lease.ticket,
                    operation: NetworkReviewAction::Activate,
                }),
                None => MessageBody::NetworkOpen(request.clone()),
            },
        };
        let mut receipt = PendingReceipt::new(&self.closing);
        self.send_request(&msg, &mut receipt).await?;
        let response = self.recv_response_for(id, msg.deadline).await?;
        let opened = match response.body {
            MessageBody::NetworkOpened(opened) if opened.request == request => {
                if let Some(lease) = &mut review {
                    lease.consume();
                }
                opened
            }
            MessageBody::SessionRevoke(_) => {
                receipt.confirm();
                return Err(unauthorized());
            }
            MessageBody::Error(err) => {
                receipt.confirm();
                return Err(DomainError::new(err.code, err.message));
            }
            _ => return Err(invalid("network approval response mismatch")),
        };
        // Do not release the ordered control RPC until every path negotiation
        // frame has been reconciled. Any missing receipt closes the session.
        if self
            .network_registry
            .0
            .lock()
            .await
            .contains_key(&opened.grant_id)
        {
            return Err(invalid("network approval reused a registered grant"));
        }
        let close_signal = self.closing.subscribe();
        let deadline_signal = self.live_until.subscribe();
        let loss_signal = self.transport_loss.clone();
        let setup_live = move || {
            !*close_signal.borrow()
                && close_signal.has_changed().is_ok()
                && Utc::now() < *deadline_signal.borrow()
                && !loss_signal
                    .as_ref()
                    .is_some_and(|rx| *rx.borrow() || rx.has_changed().is_err())
        };
        let direct = tokio::select! {
            biased;
            _=wait_invalid(&setup_live)=>return Err(unauthorized()),
            r=self.controller_direct(context,&opened)=>r?,
        };
        receipt.confirm();
        let path = path_name(&direct);
        let binding =
            connection::binding(self.session_id, self.route_id, opened.grant_id, &request)?;
        let mut closing = self.closing.subscribe();
        let io_and_noise = tokio::select! {
            biased;
            _=wait_for_revoke(&mut closing)=>return Err(unauthorized()),
            _=wait_invalid(&setup_live)=>return Err(unauthorized()),
            r=timeout(SETUP_TIMEOUT,async {
                let io=lane(context,self.route_id,self.session_id,self.target_device_id,opened.grant_id,direct).await?;
                let noise=connection::authenticate(&*io,&context.identity,self.authenticated_target_key(),&binding,true).await?;
                Ok::<_,DomainError>((io,noise))
            })=>r.map_err(|_|disconnected())??,
        };
        if self.is_closed() {
            return Err(unauthorized());
        }
        let status = NetworkStatus {
            id: opened.grant_id,
            mode: request.mode,
            targets: request.targets,
            local_port: port,
            path,
            active_connections: 0,
            bytes_sent: 0,
            bytes_received: 0,
            state: "active".into(),
            stop_reason: None,
            socks_username: auth.as_ref().map(|a| a.username().to_owned()),
            socks_password: auth
                .as_ref()
                .map(|a| Redacted::new(a.password().to_owned())),
        };
        let metrics = Arc::new(Metrics::default());
        let (stop, stop_rx) = watch::channel(false);
        let closing = self.closing.subscribe();
        let deadline = self.live_until.subscribe();
        let loss = self.transport_loss.clone();
        let reason = Arc::new(move || {
            if Utc::now() >= *deadline.borrow() {
                Some(NetworkStopReason::AuthorizationExpired)
            } else if loss
                .as_ref()
                .is_some_and(|rx| *rx.borrow() || rx.has_changed().is_err())
            {
                Some(NetworkStopReason::TransportLost)
            } else if *closing.borrow() || closing.has_changed().is_err() {
                Some(NetworkStopReason::SessionEnded)
            } else {
                None
            }
        });
        let live_check = reason.clone();
        let live: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || live_check().is_none());
        let proxy_binding = ProxyBinding {
            session: self.session_id,
            grant: opened.grant_id,
        };
        let local_rules = scoped_http.then(|| LocalProxyRules::for_grant(proxy_binding, &scope));
        let prepared_rules = local_rules.clone();
        let prepared_scope = scope.clone();
        let prepared_live = live.clone();
        let worker_metrics = metrics.clone();
        let stopped_locally = stop_rx.clone();
        // Even a cancelled/aborted worker must wake the native PAC lease
        // owner. Metrics and reason are set before the normal terminal signal.
        struct SignalEnded(watch::Sender<bool>);
        impl Drop for SignalEnded {
            fn drop(&mut self) {
                self.0.send_replace(true);
            }
        }
        let worker_lifecycle = SignalEnded(stop.clone());
        let worker = tokio::spawn(async move {
            let _lifecycle = worker_lifecycle;
            let result = mux::controller(
                io_and_noise.0,
                io_and_noise.1,
                mux::ControllerEndpoint {
                    frontend,
                    scope,
                    mode: request.mode,
                    auth,
                    proxy_binding,
                    local_rules,
                },
                stop_rx,
                live,
                worker_metrics.clone(),
            )
            .await;
            let ended = if *stopped_locally.borrow() {
                NetworkStopReason::LocalStop
            } else {
                reason().unwrap_or_else(|| NetworkStopReason::from_worker(result))
            };
            let _ = worker_metrics.ended.set(ended);
        });
        let prepared = pac_url
            .zip(prepared_rules)
            .map(|(pac_url, rules)| PreparedSystemProxy {
                status: status.clone(),
                binding: proxy_binding,
                scope: prepared_scope,
                rules,
                live: prepared_live,
                pac_url,
                stop: stop.clone(),
            });
        let mut stored = status.clone();
        stored.socks_password = None;
        stored.socks_username = None;
        self.network_registry.0.lock().await.insert(
            status.id,
            Arc::new(Running::new(stored, metrics, stop, worker)),
        );
        Ok((status, prepared))
    }
    pub async fn network_list(&self) -> Vec<NetworkStatus> {
        let registry = self.network_registry.0.lock().await;
        let mut statuses: Vec<_> = registry.values().map(|r| r.snapshot()).collect();
        statuses.sort_by_key(|s| s.id.to_string());
        statuses
    }
    pub async fn network_stop(&self, id: RequestId) -> Result<NetworkStopReason, DomainError> {
        self.network_registry.stop(id, NETWORK_SETTLE_BUDGET).await
    }
    async fn controller_direct(
        &self,
        ctx: &NetworkContext,
        opened: &NetworkOpenedBody,
    ) -> Result<Option<DirectStream>, DomainError> {
        let budget = DirectBudget::new();
        let mut stream = None;
        if let Some(offer) = &opened.lan_offer {
            if !ctx.policy.allows_lan_direct() {
                return Err(unauthorized());
            }
            stream = budget
                .attempt(
                    Duration::from_secs(4),
                    direct_file_lane::connect(
                        offer,
                        &ctx.identity,
                        self.authenticated_target_key(),
                        self.session_id,
                        self.route_id,
                    ),
                )
                .await
                .flatten();
            let ready = InnerMessage {
                session_id: self.session_id,
                request_id: RequestId::new(),
                seq: self.seq.fetch_add(1, Ordering::AcqRel),
                deadline: Utc::now() + ChronoDuration::seconds(20),
                body: MessageBody::NetworkReady(NetworkReadyBody {
                    grant_id: opened.grant_id,
                    ready: stream.is_some(),
                }),
            };
            let mut receipt = PendingReceipt::new(&self.closing);
            self.send_request(&ready, &mut receipt).await?;
            let response = self
                .recv_response_for(ready.request_id, ready.deadline)
                .await?;
            match response.body {
                MessageBody::NetworkReady(r)
                    if r.grant_id == opened.grant_id && (!r.ready || stream.is_some()) =>
                {
                    if !r.ready {
                        stream = None
                    }
                }
                _ => return Err(invalid("network path readiness mismatch")),
            }
            receipt.confirm();
        }
        if stream.is_none() && opened.allow_public {
            if !ctx.policy.allows_p2p_direct() {
                return Err(unauthorized());
            }
            let negotiation = Negotiation {
                transport: &*self.transport,
                noise: &self.noise,
                route: self.route_id,
                session: self.session_id,
                identity: &ctx.identity,
                budget,
            };
            let mut next_seq = self.seq.load(Ordering::Acquire);
            let mut closing = self.closing.subscribe();
            stream = tokio::select! {
                biased;
                _=wait_for_revoke(&mut closing)=>return Err(unauthorized()),
                r=async {
                    if let Some(s)=public_file_lane::controller(&negotiation,&mut next_seq,ctx.routed_private.as_ref()).await?{return Ok(Some(s))}
                    let stun=budget.attempt(Duration::from_secs(3),ctx.client.stun_uri()).await.flatten();
                    negotiation.controller_with_turn(stun,true,&mut next_seq,ctx.client.turn_config().filter(|_|ctx.turn_relay)).await
                }=>r?,
            };
            self.seq.store(next_seq, Ordering::Release);
        }
        Ok(stream)
    }
}
pub(crate) struct HostNetwork<'a> {
    pub context: NetworkContext,
    pub transport: &'a dyn Transport,
    pub noise: &'a NoiseChannel,
    pub route: RouteId,
    pub session: SessionId,
    pub peer: DeviceId,
    pub seq: &'a mut u64,
    pub authority: Arc<LocalSessionAuthority>,
    pub gate: Option<(HostOperationGate, u64)>,
    pub stop: watch::Receiver<bool>,
    pub audit: Arc<dyn AuditSink>,
}
pub(crate) fn checked_scope(request: &NetworkOpenBody) -> Result<Scope, DomainError> {
    request.validate()?;
    let scope = scope_for(&request.targets)?;
    if wire_targets(&scope) != request.targets {
        return Err(invalid("network targets must be normalized"));
    }
    Ok(scope)
}
pub(crate) async fn approve_scope(
    request: &NetworkOpenBody,
    scope: &Scope,
    session: SessionId,
    peer: DeviceId,
    scoped_review: bool,
    prompt: &dyn ApprovalPrompt,
) -> Result<ApprovedScope, DomainError> {
    let pending = PendingNetworkApproval {
        session_id: session,
        peer_device_id: peer,
        scoped_review,
        mode: request.mode,
        targets: request.targets.clone(),
    };
    if !prompt.approve_network(&pending).await {
        return Err(unauthorized());
    }
    scope.pin().await.map_err(|_| unauthorized())
}
// Negotiation may have already created a direct data lane before the final
// admission check. Rejecting the worker must close that lane, not just drop
// an RTC handle whose destructor can finish asynchronously.
async fn reject_prepared_lane(
    prepared: Option<Arc<dyn direct_file_lane::FrameIo>>,
    error: DomainError,
) -> Result<(), DomainError> {
    if let Some(io) = prepared {
        timeout(NETWORK_SETTLE_BUDGET, io.close())
            .await
            .map_err(|_| cleanup_unconfirmed())?;
    }
    Err(error)
}

impl HostNetwork<'_> {
    pub(crate) async fn start(
        self,
        request_id: RequestId,
        request: NetworkOpenBody,
        approved: ApprovedScope,
        jobs: &mut HostNetworkJobs,
    ) -> Result<(), DomainError> {
        let grant = RequestId::new();
        let binding = connection::binding(self.session, self.route, grant, &request)?;
        let gate = self.gate.clone();
        let stop = self.stop.clone();
        let stopping = jobs.shutdown_signal();
        let job_stop = stopping.subscribe();
        let authority = self.authority.clone();
        let session = self.session;
        let peer = self.peer;
        let peer_key = self.noise.remote_public_key();
        let loss = self.transport.loss_signal();
        let live: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            !*job_stop.borrow()
                && !*stop.borrow()
                && stop.has_changed().is_ok()
                && !loss
                    .as_ref()
                    .is_some_and(|rx| *rx.borrow() || rx.has_changed().is_err())
                && gate.as_ref().is_none_or(|(g, t)| g.still_admitted(*t))
                && authority
                    .verify_live_peer_for_network_review(session, peer, peer_key)
                    .is_ok()
        });
        if !live() || !jobs.admits(session, peer) {
            return Err(unauthorized());
        }
        if self.context.async_review {
            self.authority.verify_live_peer_for_network_review(
                self.session,
                self.peer,
                peer_key,
            )?;
        } else {
            self.authority
                .authorize(self.session, self.peer, Capability::NetworkForward)?;
        }
        self.audit.record(AuditEvent {
            event_id: MessageId::new().as_uuid(),
            actor: "local-owner".into(),
            action: "network.forward.approve".into(),
            decision: "approved".into(),
            result: format!(
                "session={} grant={} mode={:?} targets={}",
                self.session,
                grant,
                request.mode,
                request.targets.len()
            ),
            at: Utc::now(),
        })?;
        let offered = if request.allow_lan && self.context.policy.allows_lan_direct() {
            tokio::select! {
                biased;
                _=wait_invalid(&*live)=>return Err(unauthorized()),
                r=timeout(Duration::from_secs(2),direct_file_lane::OfferedLane::prepare())=>r.ok().flatten(),
            }
        } else {
            None
        };
        let allow_public = request.allow_public && self.context.policy.allows_p2p_direct();
        let opened = NetworkOpenedBody {
            grant_id: grant,
            request: request.clone(),
            lan_offer: offered.as_ref().map(|o| o.offer.clone()),
            allow_public,
        };
        let reply = InnerMessage {
            session_id: self.session,
            request_id,
            seq: *self.seq,
            deadline: Utc::now() + ChronoDuration::seconds(30),
            body: MessageBody::NetworkOpened(opened),
        };
        if !live() {
            return Err(unauthorized());
        }
        let history = crate::incoming_history::capture(
            self.session,
            request_id,
            agentlink_identity::IncomingAction::NetworkForward,
        );
        send_encrypted(self.transport, self.noise, self.route, &reply).await?;
        let budget = DirectBudget::new();
        let mut direct = None;
        if let Some(offered) = offered {
            let mut stop = self.stop.clone();
            let (stream, receipt) = tokio::select! {
                biased;
                _=wait_invalid(&*live)=>return Err(unauthorized()),
                r=direct_file_lane::accept_while_ready(
                async {
                    budget
                        .attempt(
                            Duration::from_secs(4),
                            offered.accept(
                                &self.context.identity,
                                self.noise.remote_public_key(),
                                self.session,
                                self.route,
                            ),
                        )
                        .await
                        .flatten()
                },
                budget.signal(recv_encrypted_cancellable(
                    self.transport,
                    self.noise,
                    &mut stop,
                )),
            )=>r?,
            };
            let Some(receipt) = receipt else {
                return Err(unauthorized());
            };
            if receipt.session_id != self.session {
                return Err(unauthorized());
            }
            let MessageBody::NetworkReady(ready) = receipt.body else {
                return Err(invalid("expected network path readiness"));
            };
            if ready.grant_id != grant {
                return Err(unauthorized());
            }
            direct = if ready.ready { stream } else { None };
            *self.seq += 1;
            let response = InnerMessage {
                session_id: self.session,
                request_id: receipt.request_id,
                seq: *self.seq,
                deadline: receipt.deadline,
                body: MessageBody::NetworkReady(NetworkReadyBody {
                    grant_id: grant,
                    ready: direct.is_some(),
                }),
            };
            budget
                .signal(send_encrypted(
                    self.transport,
                    self.noise,
                    self.route,
                    &response,
                ))
                .await?;
        }
        if direct.is_none() && allow_public {
            let ctx = Negotiation {
                transport: self.transport,
                noise: self.noise,
                route: self.route,
                session: self.session,
                identity: &self.context.identity,
                budget,
            };
            let mut stop = self.stop.clone();
            direct = tokio::select! {
                biased;
                _=wait_for_revoke(&mut stop)=>return Err(unauthorized()),
                _=wait_invalid(&*live)=>return Err(unauthorized()),
                result=async {
                    if let Some(s)=public_file_lane::host(&ctx,self.seq,self.context.routed_private.as_ref()).await?{return Ok(Some(s))}
                    let stun=budget.attempt(Duration::from_secs(3),self.context.client.stun_uri()).await.flatten();
                    ctx.host_with_turn(stun.as_deref(),true,self.seq,self.context.client.turn_config().filter(|_|self.context.turn_relay)).await
                }=>result?,
            };
        }
        let prepared = direct.map(connection::direct_io);
        if !live() {
            return reject_prepared_lane(prepared, unauthorized()).await;
        }
        let peer_key = self.noise.remote_public_key();
        let route = self.route;
        let session = self.session;
        let peer = self.peer;
        let mut stop = self.stop;
        let context = self.context;
        let audit = self.audit.clone();
        let mut acquired = prepared.clone();
        let started = jobs.spawn(ProxyBinding { session, grant }, peer, async move {
            let mut job_stop = stopping.subscribe();
            // Keep ownership outside the cancellable setup future: if authentication
            // is interrupted, explicitly close the acquired lane before reporting done.
            let setup = async {
                let io = match &mut acquired {
                    Some(io) => io,
                    slot @ None => {
                        slot.insert(lane(&context, route, session, peer, grant, None).await?)
                    }
                };
                let noise =
                    connection::authenticate(&**io, &context.identity, peer_key, &binding, false)
                        .await?;
                Ok::<_, DomainError>((io.clone(), noise))
            };
            let pair = tokio::select! {
                biased;
                _=wait_for_revoke(&mut job_stop)=>None,
                _=wait_for_revoke(&mut stop)=>None,
                _=wait_invalid(&*live)=>None,
                r=timeout(SETUP_TIMEOUT,setup)=>r.ok().and_then(Result::ok),
            };
            let state = if let Some((io, noise)) = pair {
                if live() {
                    if let Some(history) = history {
                        history.finish(agentlink_identity::IncomingOutcome::Confirmed);
                    }
                    let metrics = Arc::new(Metrics::default());
                    drop(acquired.take()); // The mux now owns explicit lane closure.
                    let work = mux::target(io, noise, approved, job_stop, live, metrics);
                    tokio::pin!(work);
                    let result = tokio::select! {
                        biased;
                        _ = wait_for_revoke(&mut stop) => {
                            // Session revoke wakes all grants immediately; still join
                            // this grant's mux rather than dropping its cleanup future.
                            stopping.send_replace(true);
                            work.await
                        },
                        result = &mut work => result,
                    };
                    if result.is_ok() {
                        "closed"
                    } else {
                        "disconnected"
                    }
                } else {
                    if let Some(history) = history {
                        history.finish(agentlink_identity::IncomingOutcome::Unconfirmed);
                    }
                    "cancelled"
                }
            } else {
                if let Some(history) = history {
                    history.finish(agentlink_identity::IncomingOutcome::Unconfirmed);
                }
                "setup_cancelled_or_unavailable"
            };
            if let Some(io) = acquired {
                io.close().await;
            }
            let _ = audit.record(AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: "network.forward.close".into(),
                decision: state.into(),
                result: format!("session={session} grant={grant}"),
                at: Utc::now(),
            });
        });
        match started {
            Ok(()) => Ok(()),
            Err(error) => reject_prepared_lane(prepared, error).await,
        }
    }
}

#[cfg(test)]
mod local_stop_tests {
    use super::*;
    use tokio::sync::oneshot;
    fn status(id: RequestId) -> NetworkStatus {
        NetworkStatus {
            id,
            mode: NetworkMode::Socks5,
            targets: vec![],
            local_port: 0,
            path: "local-fixture".into(),
            active_connections: 0,
            bytes_sent: 0,
            bytes_received: 0,
            state: "active".into(),
            stop_reason: None,
            socks_username: None,
            socks_password: None,
        }
    }
    #[tokio::test]
    async fn cancelled_stop_waiter_preserves_listener_owner_and_confirmed_retry(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let registry = Arc::new(NetworkRegistry::default());
        let id = RequestId::new();
        let (stop, mut stop_rx) = watch::channel(false);
        let metrics = Arc::new(Metrics::default());
        let ended = metrics.clone();
        let (seen, stop_seen) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let worker = tokio::spawn(async move {
            wait_for_revoke(&mut stop_rx).await;
            let _ = seen.send(());
            let _ = released.await;
            let _ = ended.ended.set(NetworkStopReason::LocalStop);
        });
        registry.0.lock().await.insert(
            id,
            Arc::new(Running::new(status(id), metrics, stop, worker)),
        );
        let reg = registry.clone();
        let waiter = tokio::spawn(async move { reg.stop(id, NETWORK_SETTLE_BUDGET).await });
        stop_seen.await?;
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(registry.0.lock().await[&id].snapshot().state, "stopping");
        let _ = release.send(());
        assert_eq!(
            registry.stop(id, NETWORK_SETTLE_BUDGET).await?,
            NetworkStopReason::LocalStop
        );
        assert!(!registry.0.lock().await.contains_key(&id));
        Ok(())
    }
    #[tokio::test]
    async fn unconfirmed_stop_retains_exact_rule_and_blocks_new_grants() {
        let registry = NetworkRegistry::default();
        let id = RequestId::new();
        let worker = tokio::spawn(std::future::pending());
        let rule = Running::new(
            status(id),
            Arc::new(Metrics::default()),
            watch::channel(false).0,
            worker,
        );
        registry.0.lock().await.insert(id, Arc::new(rule));
        let error = registry
            .stop(id, Duration::from_millis(20))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::StateUnknown);
        let s = registry.0.lock().await[&id].snapshot();
        assert_eq!(s.state, "cleanup_unknown");
        assert_eq!(s.stop_reason, Some(NetworkStopReason::Unknown));
        assert_eq!(
            registry.check_capacity().await.unwrap_err().code(),
            ErrorCode::StateUnknown
        );
        assert_eq!(
            registry
                .stop(id, NETWORK_SETTLE_BUDGET)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::StateUnknown
        );
    }
}
