//! Owner-initiated connection into the same authenticated CLI daemon. The
//! explicit attempt ID fences cancellation before/after target approval.
use super::*;
use agentlink_session_core::shared_daemon::{SharedConnectOptions, SharedDaemonClient};

type Busy = Arc<StateCell<Option<watch::Sender<bool>>>>;
type Attempt = Arc<StateCell<Option<RequestId>>>;
type ConnectionError = Arc<StateCell<Option<String>>>;

fn finish(
    busy: &Busy,
    attempt: &Attempt,
    id: RequestId,
    error: &ConnectionError,
    result: Option<String>,
) {
    if let (Ok(mut busy), Ok(mut current)) = (busy.lock(), attempt.lock()) {
        if *current == Some(id) {
            *current = None;
            *busy = None;
            if let Ok(mut value) = error.lock() {
                *value = result;
            }
        }
    }
}
async fn cancel_confirmed(
    client: SharedDaemonClient,
    busy: Busy,
    attempt: Attempt,
    error: ConnectionError,
    id: RequestId,
) {
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(5), client.cancel_connect(id)).await;
    match result {
        Ok(Ok(_)) => finish(&busy, &attempt, id, &error, None),
        _ => {
            if attempt.lock().is_ok_and(|current| *current == Some(id)) {
                if let Ok(mut value) = error.lock() {
                    *value = Some("共享核心停止未确认，请重试停止。".into());
                }
            }
        }
    }
}
async fn ensure_daemon(client: &SharedDaemonClient, allow_spawn: bool) -> Result<(), DomainError> {
    agentlink_session_core::daemon_start::ensure_local_daemon(
        client,
        allow_spawn,
        ["--shared-core-daemon".into()],
    )
    .await
}

pub(super) struct ContactExpectation {
    pub relay: String,
    pub peer: Option<(DeviceId, String)>,
    pub require_bound: bool,
    pub verified_address: Option<u32>,
}

impl DesktopAppCore {
    // Explicit local management action: this starts only the same-user IPC
    // daemon, not a remote connection or any target authorization.
    pub async fn start_device_management(&self, caller: &str) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        ensure_daemon(&self.shared_daemon, self.shared_daemon_spawn_allowed).await
    }

    pub async fn start_shared_connect(
        &self,
        caller: &str,
        target_device_id: DeviceId,
        invite_code: String,
        request_full_terminal: bool,
    ) -> Result<(), DomainError> {
        self.start_shared_connect_with_tools(
            caller,
            target_device_id,
            invite_code,
            request_full_terminal,
            BTreeSet::new(),
        )
        .await
    }

    pub async fn start_shared_connect_with_tools(
        &self,
        caller: &str,
        target_device_id: impl ToString,
        invite_code: String,
        request_full_terminal: bool,
        requested_tools: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.start_checked_connect_with_tools(
            caller,
            target_device_id,
            invite_code,
            request_full_terminal,
            None,
            requested_tools,
        )
        .await
    }

    pub(super) async fn start_checked_connect_with_tools(
        &self,
        caller: &str,
        target_device_id: impl ToString,
        invite_code: String,
        request_full_terminal: bool,
        expectation: Option<ContactExpectation>,
        requested_tools: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let epoch = self.host_invite_epoch.load(Ordering::Acquire);
        let target_address = target_device_id.to_string();
        if requested_tools.iter().any(|cap| {
            !matches!(
                cap,
                Capability::Browser | Capability::Computer | Capability::NetworkForward
            )
        }) {
            return Err(DomainError::invalid_argument(
                "unsupported optional desktop tool",
            ));
        }
        let cfg = self.current_config()?;
        if expectation
            .as_ref()
            .is_some_and(|e| e.relay != cfg.relay_url)
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继配置已改变，请重试",
            ));
        }
        ensure_network_allowed(cfg.network_policy)?;
        let turn_config = self.load_turn_config(&cfg).await?;
        let trimmed = invite_code.trim().to_owned();
        if trimmed.is_empty() {
            return Err(DomainError::invalid_argument("empty invite code"));
        }
        let (tx, mut revoke) = watch::channel(false);
        self.reserve_connection(tx)?;
        if let Ok(mut slot) = self.favorite_session_code.lock() {
            *slot = None;
        }
        if self.host_invite_epoch.load(Ordering::Acquire) != epoch {
            self.finish_connection();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "connection cancelled",
            ));
        }
        let id = RequestId::new();
        match self.shared_connect_attempt.lock() {
            Ok(mut slot) => *slot = Some(id),
            Err(_) => {
                self.finish_connection();
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "shared attempt unavailable",
                ));
            }
        }
        let client = self.shared_daemon.clone();
        let allow_spawn = self.shared_daemon_spawn_allowed;
        #[cfg(debug_assertions)]
        let fixture = self.shared_fixture_identity;
        #[cfg(not(debug_assertions))]
        let fixture = false;
        let busy = self.host_revoke_tx.clone();
        let attempt = self.shared_connect_attempt.clone();
        let selected = self.preferred_shared_session.clone();
        let error = self.connection_error.clone();
        let fp_slot = self.pending_fingerprint.clone();
        let audit = self.audit.clone();
        let device_id = self.identity.device_id;
        let favorite_slot = self.favorite_session_code.clone();
        let favorite_code = agentlink_protocol::rendezvous::normalize(&trimmed)
            .map(agentlink_domain::Redacted::new);
        let favorite_relay = cfg.relay_url.clone();
        let verified_address = expectation.as_ref().and_then(|e| e.verified_address);
        let require_bound = expectation.as_ref().is_some_and(|e| e.require_bound);
        let expected = expectation.and_then(|e| e.peer.map(|(id, pin)| (id, pin, e.relay)));
        tokio::spawn(async move {
            // Address resolution is past the local cancellation fence. A stop
            // during a slow relay lookup must never launch a later connection.
            let target_device_id = tokio::select! {biased;
                _=revoke.changed()=>{finish(&busy,&attempt,id,&error,None);return;}
                result=async {agentlink_transport::RelayHttpClient::new(&cfg.relay_url)?.resolve_device_address(&target_address).await} => match result {Ok(id)=>id,Err(e)=>{finish(&busy,&attempt,id,&error,Some(e.to_string()));return;}}
            };
            let readiness = tokio::select! {biased;
                _=revoke.changed()=>{finish(&busy,&attempt,id,&error,None);return;}
                result=tokio::time::timeout(std::time::Duration::from_secs(12),ensure_daemon(&client,allow_spawn))=>result.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::Timeout,"shared daemon startup timeout"))),
            };
            if let Err(e) = readiness {
                finish(&busy, &attempt, id, &error, Some(e.to_string()));
                return;
            }
            let remember = Arc::new(AtomicBool::new(false));
            let verifier = super::remembered::VerifiedContact {
                ordinary: DesktopFingerprintVerifier {
                    resolved_address: agentlink_transport::relay_client::numeric_device_address(
                        &target_address,
                    )
                    .or(verified_address)
                    .map(|address| (target_device_id, address)),
                    slot: fp_slot.clone(),
                    remember: Some(remember.clone()),
                    revoke: revoke.clone(),
                },
                directory: client.clone(),
                expected,
                require_bound,
            };
            let mut caps = BTreeSet::from([
                Capability::Diagnostics,
                Capability::FileRead,
                Capability::FileWrite,
                Capability::PredefinedAction,
            ]);
            if request_full_terminal {
                caps.insert(Capability::FullTerminal);
            }
            caps.extend(requested_tools);
            let result = tokio::select! {biased;
                _=revoke.changed()=>Err(DomainError::new(ErrorCode::SessionRevoked,"shared connect cancelled")),
                result=client.connect(SharedConnectOptions{request_id:id,relay_url:cfg.relay_url,stun_endpoint:cfg.stun_endpoint,turn_config,policy:cfg.network_policy,alias:cfg.alias,profile:cfg.profile,device_id,target_device_id,invite_code:trimmed,capabilities:caps,ephemeral_test:fixture},&verifier)=>result,
            };
            if let Ok(mut slot) = fp_slot.lock() {
                *slot = None;
            }
            let mut published = false;
            if let Ok(summary) = &result {
                // Target approval may arrive after the GUI stop. Serialize its
                // UI publication with the cancellation signal.
                if let (Ok(mut busy_guard), Ok(mut current)) = (busy.lock(), attempt.lock()) {
                    if *current == Some(id) && !*revoke.borrow() {
                        if let Ok(mut selected) = selected.lock() {
                            *selected = Some(summary.session_id);
                            if let Ok(mut slot) = favorite_slot.lock() {
                                *slot = Some(super::favorites::FavoriteSessionCode {
                                    session: summary.session_id,
                                    device: summary.target_device_id,
                                    relay: favorite_relay,
                                    address:
                                        agentlink_transport::relay_client::numeric_device_address(
                                            &target_address,
                                        )
                                        .or(verified_address),
                                    code: favorite_code,
                                });
                            }
                            *current = None;
                            *busy_guard = None;
                            published = true;
                        }
                    }
                }
                if published {
                    if remember.load(Ordering::Acquire) && !*revoke.borrow() {
                        let remembered = client.bind_device(summary.session_id, None).await.is_ok()
                            && client.devices().await.is_ok_and(|directory| {
                                directory.manager_running
                                    && directory.devices.iter().any(|row| {
                                        row.device_id == summary.target_device_id
                                            && row.bound
                                            && row.fingerprint == summary.target_fingerprint
                                    })
                            });
                        if !remembered
                            && !*revoke.borrow()
                            && selected
                                .lock()
                                .is_ok_and(|s| *s == Some(summary.session_id))
                        {
                            if let Ok(mut slot) = error.lock() {
                                *slot = Some("本次连接已批准，但记住设备身份未确认。".into());
                            }
                        }
                    }
                    let _ = audit.record(AuditEvent {
                        event_id: Uuid::new_v4(),
                        actor: "local-controller".into(),
                        action: "shared_session.connect".into(),
                        decision: "approved".into(),
                        result: summary.session_id.to_string(),
                        at: Utc::now(),
                    });
                    return;
                }
            }
            // Even a lost Connect reply can hide a published session: fence
            // the exact attempt before reporting that connection has stopped.
            let message = result.err().map(|err| err.to_string());
            if let Ok(Ok(_)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), client.cancel_connect(id))
                    .await
            {
                finish(
                    &busy,
                    &attempt,
                    id,
                    &error,
                    if *revoke.borrow() { None } else { message },
                );
            } else if attempt.lock().is_ok_and(|current| *current == Some(id)) {
                if let Ok(mut value) = error.lock() {
                    *value = Some("共享连接结果未确认，请重试停止。".into());
                }
            }
        });
        Ok(())
    }

    pub fn clear_preferred_shared(&self, caller: &str, id: SessionId) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let mut preferred = self.preferred_shared_session.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "shared selection unavailable")
        })?;
        if *preferred == Some(id) {
            *preferred = None;
        }
        if let Ok(mut slot) = self.favorite_session_code.lock() {
            if slot.as_ref().is_some_and(|code| code.session == id) {
                *slot = None;
            }
        }
        Ok(())
    }

    pub(super) fn cancel_shared_connect_if_pending(
        &self,
        caller: &str,
        reason: &str,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        if let Ok(mut slot) = self.favorite_session_code.lock() {
            *slot = None;
        }
        let pending = *self
            .shared_connect_attempt
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "shared attempt unavailable"))?;
        if let Some(id) = pending {
            let client = self.shared_daemon.clone();
            let busy = self.host_revoke_tx.clone();
            let attempt = self.shared_connect_attempt.clone();
            let error = self.connection_error.clone();
            tokio::runtime::Handle::try_current()
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "shared stop runtime unavailable")
                })?
                .spawn(cancel_confirmed(client, busy, attempt, error, id));
        } else if matches!(reason, "immediate_disconnect" | "policy_offline") {
            let busy = self.host_revoke_tx.clone();
            let target = self.shared_stop_target.clone();
            let selected = self.preferred_shared_session.clone();
            let error = self.connection_error.clone();
            let client = self.shared_daemon.clone();
            let id = {
                let mut busy_guard = busy.lock().map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "connection lock poisoned")
                })?;
                let mut stopping = target.lock().map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "shared stop lock poisoned")
                })?;
                if stopping.is_none()
                    && busy_guard.is_none()
                    && self
                        .active_session
                        .lock()
                        .map_err(|_| {
                            DomainError::new(ErrorCode::StateUnknown, "session lock poisoned")
                        })?
                        .is_none()
                {
                    *stopping = *selected.lock().map_err(|_| {
                        DomainError::new(ErrorCode::StateUnknown, "shared selection lock poisoned")
                    })?;
                    if stopping.is_some() {
                        *busy_guard = Some(watch::channel(true).0);
                    }
                }
                *stopping
            };
            if let Some(id) = id {
                tokio::runtime::Handle::try_current()
                    .map_err(|_| {
                        DomainError::new(ErrorCode::StateUnknown, "shared stop runtime unavailable")
                    })?
                    .spawn(async move {
                        if let Ok(Ok(_)) = tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            client.stop(id),
                        )
                        .await
                        {
                            if let (Ok(mut busy), Ok(mut target)) = (busy.lock(), target.lock()) {
                                if *target == Some(id) {
                                    *target = None;
                                    *busy = None;
                                    if let Ok(mut preferred) = selected.lock() {
                                        if *preferred == Some(id) {
                                            *preferred = None;
                                        }
                                    }
                                    if let Ok(mut value) = error.lock() {
                                        *value = None;
                                    }
                                }
                            }
                        } else if target.lock().is_ok_and(|current| *current == Some(id)) {
                            if let Ok(mut value) = error.lock() {
                                *value = Some("共享会话停止未确认，请重试。".into());
                            }
                        }
                    });
            }
        }
        Ok(())
    }
}
