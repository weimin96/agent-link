//! Desktop host and controller session lifetime, owner approvals and stop.
use super::*;

impl DesktopAppCore {
    /// 向真实中继注册一次性邀请哈希，并在后台启动目标端等待握手与审批流程。
    pub async fn create_invite_online(
        &self,
        caller_user: &str,
    ) -> Result<DesktopInviteDto, DomainError> {
        self.create_temporary_invite(caller_user, None).await
    }
    pub async fn create_temporary_invite(
        &self,
        caller_user: &str,
        input: Option<String>,
    ) -> Result<DesktopInviteDto, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let epoch = self.host_invite_epoch.load(Ordering::Acquire);
        let _edit = self.remembered_change.lock().await;
        let choice = input
            .as_deref()
            .map(|v| host_invites::temporary_code(Some(v)))
            .transpose()?;
        self.create_invite_kind(
            caller_user,
            None,
            choice.as_ref().map(|c| c.expose().as_str()),
            epoch,
        )
        .await
    }

    pub(super) async fn create_invite_kind(
        &self,
        caller_user: &str,
        remembered: Option<LongCode>,
        short: Option<&str>,
        epoch: u64,
    ) -> Result<DesktopInviteDto, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let cfg = self.current_config()?;
        ensure_network_allowed(cfg.network_policy)?;
        let turn_config = self.load_turn_config(&cfg).await?;

        let client = agentlink_transport::RelayHttpClient::new(&cfg.relay_url)?;
        // New sessions must use password-authenticated routes; never fall back
        // to code-hash rendezvous or first-use human trust.
        client.ensure_remembered_transport()?;
        {
            let mut slot = self.live_invite.lock().await;
            if let Some(live) = slot.as_mut() {
                let enable = remembered.is_some();
                let code = live
                    .set(&client, self.identity.device_id, remembered, short)
                    .await?;
                if enable {
                    self.remembered_listening.store(true, Ordering::Release);
                }
                self.live_invite.changed();
                return Ok(DesktopInviteDto {
                    target_device_id: self.identity.device_id,
                    invite_code: code.expose().clone(),
                    local_fingerprint: self.identity.fingerprint(),
                    expires_at: live.view.expires_at,
                });
            }
        }
        let (revoke_tx, mut revoke_rx) = watch::channel(false);
        self.reserve_connection(revoke_tx)?;
        if self.host_invite_epoch.load(Ordering::Acquire) != epoch {
            self.finish_connection();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "本次等待已取消",
            ));
        }
        if let Err(error) = self.host_admission.set_paused(false) {
            self.finish_connection();
            return Err(error);
        }
        let resources = self
            .validate_resources(cfg.resources.clone())
            .and_then(load_local_host_resources);
        let (mut services, registry, allowed_capabilities) = match resources {
            Ok(r) => r,
            Err(e) => {
                self.finish_connection();
                return Err(e);
            }
        };
        let mut allowed_capabilities = allowed_capabilities;
        if cfg.network_policy.allows_remote_tools() {
            // Capability selection is still a separate session decision. Acquire
            // an enabled plugin only after its exact owner scope and runtime gate
            // are checked for the admitted operation. Static reads keep their review.
            services.browser_selection = Some(self.plugins.browser_page.clone());
            services.browser = Some(Arc::new(
                agentlink_application::browser::StaticDocumentReader,
            ));
            allowed_capabilities.insert(Capability::Browser);
            allowed_capabilities.insert(Capability::NetworkForward);
            #[cfg(any(
                all(target_os = "macos", target_arch = "aarch64"),
                all(windows, target_arch = "x86_64")
            ))]
            {
                let owner_plugins = Arc::new(self.plugins.clone());
                services.browser_owner_factory = Some(owner_plugins.clone());
                if self.plugins.computer_scope_supported() {
                    services.computer_owner_factory = Some(owner_plugins);
                    allowed_capabilities.insert(Capability::Computer);
                }
            }
        } else {
            self.plugins.computer_windows.clear();
        }
        let host_cfg = HostSessionConfig {
            turn_config,
            stun_endpoint: cfg.stun_endpoint,
            relay_url: cfg.relay_url.clone(),
            policy: cfg.network_policy,
            preference: TransportPreference::Auto,
            device_alias: cfg.alias.clone(),
            allowed_capabilities,
            invite_ttl_seconds: Some(600),
        };
        let prepare = async {
            let (mut live, code) = LiveInvite::open(
                &host_cfg,
                self.identity.device_id,
                remembered.clone(),
                short,
                revoke_rx.clone(),
            )
            .await?;
            let expires = live.view.expires_at;
            let route = (live.route, live.mailbox.clone());
            let credential = live.network_lane_credential.take();
            let pairing = live.pairing_auth.clone();
            self.live_invite
                .replace(&mut self.live_invite.lock().await, Some(live));
            Ok((route, code, expires, credential, pairing))
        };
        let cancelled = revoke_rx.clone();
        let prepared = tokio::select! {
            result=prepare=>result,
            _=async move{let mut r=cancelled;r.changed().await}=>Err(DomainError::new(ErrorCode::SessionRevoked,"invitation cancelled")),
        };
        let (mut route_id, invite_code, expires_at, mut network_lane_credential, mut pairing_auth) =
            match prepared {
                Ok(value) => value,
                Err(e) => {
                    self.finish_connection();
                    return Err(e);
                }
            };
        if let Ok(mut status) = self.relay_status.lock() {
            if !*revoke_rx.borrow() && *status != "offline" {
                *status = "connected".to_owned();
            }
        }
        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "invite.create".to_owned(),
            decision: "created".to_owned(),
            result: "ttl=600s".to_owned(),
            at: Utc::now(),
        });

        let identity = DeviceIdentity::from_parts(
            self.identity.device_id,
            self.identity.public_key,
            *self.identity.private_key_bytes(),
        );
        let live_slot = self.live_invite.clone();
        let listening = self.remembered_listening.clone();
        listening.store(remembered.is_some(), Ordering::Release);
        live_slot.changed();
        let approval_slot = Arc::clone(&self.pending_approval);
        let active_session = Arc::clone(&self.active_session);
        let host_revoke_tx = Arc::clone(&self.host_revoke_tx);
        let audit_clone = self.audit.clone();
        let operation = self.pending_operation.clone();
        let error = self.connection_error.clone();
        let relay_status = self.relay_status.clone();
        let prompt = Arc::new(DesktopApprovalPrompt {
            plugins: self.plugins.clone(),
            config: self.config.clone(),
            incoming_peers: self.incoming_peers.clone(),
            connection_error: self.connection_error.clone(),
            admission: self.host_admission.clone(),
            slot: approval_slot.clone(),
            pairing: self.pending_pairing.clone(),
            operation: operation.clone(),
            active: active_session.clone(),
            revoke: revoke_rx.clone(),
            directory: cfg.resources.project_root,
            registry,
        });
        if services.task_orchestrator.is_some() {
            services.task_approver = Some(prompt.clone());
        }
        let owner_plugins = self.plugins.clone();
        tokio::spawn(async move {
            // Never inherit a selected window from an earlier attempt, including
            // when a persistent invitation automatically registers a fresh route.
            let mut failed_rearms = 0usize;
            let result = loop {
                let mut round_services = services.clone();
                round_services.pairing_auth = Some(pairing_auth.clone());
                round_services.network_lane_credential = network_lane_credential.take();
                round_services.invitation_used = live_slot.observe().map(|view| view.used.clone());
                round_services.invitation_claimed =
                    live_slot.observe().map(|view| view.claimed.clone());
                let outcome = serve_host_session_with_services(
                    &host_cfg,
                    &identity,
                    route_id.clone(),
                    &*prompt,
                    Arc::new(SystemClock),
                    audit_clone.clone(),
                    revoke_rx.clone(),
                    round_services,
                )
                .await;
                // Even a persistent invite starts the next round without the prior page.
                owner_plugins.browser_page.send_replace(None);
                owner_plugins.computer_windows.clear();
                if let Ok(mut slot) = operation.lock() {
                    *slot = None;
                }
                if let Ok(mut slot) = approval_slot.lock() {
                    *slot = None;
                }
                if let Ok(mut slot) = active_session.lock() {
                    *slot = None;
                }
                let mut slot = live_slot.lock().await;
                // Keep the claimed view visible while replacing an unauthenticated
                // mailbox. Publication of the next route swaps the projection once.
                let previous = slot.take();
                let Some(live) = previous else { break outcome };
                let desired = live.long.clone();
                let authenticated = live.view.used.load(Ordering::Acquire);
                let original_expiry = live.view.expires_at;
                if relay_status.lock().is_ok_and(|s| *s != "offline") {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        live.retire(&client, identity.device_id),
                    )
                    .await;
                }
                if *revoke_rx.borrow() {
                    let _ = live.pairing_auth.revoke();
                    break outcome;
                }
                // Public routing tags may be claimed without knowing the code.
                // No unauthenticated request spends the owner's code; bounded
                // setup/PAKE failures re-arm the same record and original TTL.
                if !authenticated && Utc::now() < original_expiry {
                    if failed_rearms >= 4 || !live.pairing_auth.can_retry() {
                        let _ = live.pairing_auth.revoke();
                        break Err(DomainError::new(
                            ErrorCode::RateLimited,
                            "协助码认证尝试达到上限，请重新开启接收",
                        ));
                    }
                    failed_rearms += 1;
                    let next = tokio::select! {biased;
                        _=revoke_rx.changed()=>break Ok(()),
                        next=live.rearm_failed(&client, identity.device_id)=>next
                    };
                    match next {
                        Ok(mut live) => {
                            route_id = (live.route, live.mailbox.clone());
                            network_lane_credential = live.network_lane_credential.take();
                            pairing_auth = live.pairing_auth.clone();
                            live_slot.replace(&mut slot, Some(live));
                            continue;
                        }
                        Err(e) => break Err(e),
                    }
                }
                let _ = live.pairing_auth.revoke();
                let natural_invite_expiry = !authenticated && Utc::now() >= original_expiry;
                if !natural_invite_expiry
                    && outcome
                        .as_ref()
                        .err()
                        .is_some_and(|e| e.code() != ErrorCode::SessionExpired)
                {
                    break outcome;
                }
                let Some(long) = desired else { break outcome };
                // Long-code acceptance persists by owner choice; a normal
                // session or natural expiry creates a fresh invitation only.
                // Never reuse the prior grant or the one-time code.
                failed_rearms = 0;
                let stop = revoke_rx.clone();
                let next = tokio::select! {biased;
                    _=revoke_rx.changed()=>break Ok(()),
                    next=LiveInvite::open(&host_cfg,identity.device_id,Some(long),None,stop)=>next
                };
                match next {
                    Ok((mut live, _)) => {
                        route_id = (live.route, live.mailbox.clone());
                        network_lane_credential = live.network_lane_credential.take();
                        pairing_auth = live.pairing_auth.clone();
                        live_slot.replace(&mut slot, Some(live));
                    }
                    Err(e) => break Err(e),
                }
            };
            let _ = pairing_auth.revoke();
            {
                let mut slot = live_slot.lock().await;
                live_slot.replace(&mut slot, None);
            }
            listening.store(false, Ordering::Release);
            live_slot.changed();
            if let Err(err) = result {
                if let Ok(mut e) = error.lock() {
                    *e = Some(format!("{:?}: {}", err.code(), err.message()));
                }
                if let Ok(mut status) = relay_status.lock() {
                    if *status != "offline" {
                        *status = "disconnected".to_owned();
                    }
                }
            }
            if let Ok(mut slot) = operation.lock() {
                *slot = None;
            }

            if let Ok(mut slot) = approval_slot.lock() {
                *slot = None;
            }
            if let Ok(mut active) = active_session.lock() {
                *active = None;
            }
            if let Ok(mut tx_guard) = host_revoke_tx.lock() {
                *tx_guard = None;
            }
        });

        Ok(DesktopInviteDto {
            target_device_id: self.identity.device_id,
            invite_code: invite_code.expose().clone(),
            local_fingerprint: self.identity.fingerprint(),
            expires_at,
        })
    }

    pub(super) fn reserve_connection(&self, tx: watch::Sender<bool>) -> Result<(), DomainError> {
        let mut busy = self
            .host_revoke_tx
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "connection lock poisoned"))?;
        if self.updating.load(Ordering::Acquire) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "desktop update in progress",
            ));
        }
        if busy.is_some()
            || self
                .active_session
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "session lock poisoned"))?
                .is_some()
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "stop the current connection first",
            ));
        }
        ensure_network_allowed(self.current_config()?.network_policy)?;
        *busy = Some(tx);
        if let Ok(mut err) = self.connection_error.lock() {
            *err = None;
        }
        Ok(())
    }
    pub(super) fn finish_connection(&self) {
        if let Ok(mut busy) = self.host_revoke_tx.lock() {
            *busy = None;
        }
    }

    pub fn approve_incoming_session(
        &self,
        caller_user: &str,
        session_id: SessionId,
        fingerprint_verified: bool,
        capabilities: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.approve_incoming_session_with_command_policy(
            caller_user,
            session_id,
            fingerprint_verified,
            capabilities,
            false,
        )
    }

    pub fn approve_incoming_session_with_command_policy(
        &self,
        caller_user: &str,
        session_id: SessionId,
        fingerprint_verified: bool,
        capabilities: BTreeSet<Capability>,
        command_preauthorized: bool,
    ) -> Result<(), DomainError> {
        self.approve_incoming_session_with_lifetime(
            caller_user,
            session_id,
            fingerprint_verified,
            capabilities,
            command_preauthorized,
            false,
        )
    }
    pub fn approve_incoming_session_with_lifetime(
        &self,
        caller_user: &str,
        session_id: SessionId,
        fingerprint_verified: bool,
        capabilities: BTreeSet<Capability>,
        command_preauthorized: bool,
        until_disconnect: bool,
    ) -> Result<(), DomainError> {
        self.approve_incoming_session_with_options(
            caller_user,
            session_id,
            fingerprint_verified,
            capabilities,
            agentlink_application::LocalApprovalOptions {
                command_preauthorized,
                until_disconnect,
                ..Default::default()
            },
        )
    }

    pub fn approve_incoming_session_with_options(
        &self,
        caller_user: &str,
        session_id: SessionId,
        fingerprint_verified: bool,
        capabilities: BTreeSet<Capability>,
        options: agentlink_application::LocalApprovalOptions,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller_user)?;
        let agentlink_application::LocalApprovalOptions {
            command_preauthorized,
            until_disconnect,
            new_files_preauthorized,
            session_operations_preauthorized,
        } = options;
        if session_operations_preauthorized
            && !capabilities.iter().any(|cap| {
                matches!(
                    cap,
                    Capability::FileRead
                        | Capability::FileWrite
                        | Capability::FullTerminal
                        | Capability::PredefinedAction
                )
            })
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "session operation consent requires an explicitly selected ordinary capability",
            ));
        }
        if new_files_preauthorized && !capabilities.contains(&Capability::FileWrite) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "new file grant requires explicit file write capability",
            ));
        }
        if command_preauthorized
            && !capabilities.contains(&Capability::FullTerminal)
            && !capabilities.contains(&Capability::PredefinedAction)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "command grant requires explicit command capability",
            ));
        }
        if !fingerprint_verified {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "must verify peer fingerprint",
            ));
        }
        let mut pending = self
            .pending_approval
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "approval lock poisoned"))?;
        if !pending.as_ref().is_some_and(|slot| {
            slot.dto.session_id == session_id
                && (!until_disconnect || slot.dto.supports_connected_lifetime)
                && !capabilities.is_empty()
                && capabilities.is_subset(&slot.dto.requested_capabilities)
        }) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "no matching pending approval or capability not available",
            ));
        }
        // Re-read current plugin availability before consuming the pending
        // approval. A stale/fabricated checkbox cannot grant an unavailable tool.
        if let Some(slot) = pending.as_mut() {
            slot.dto.plugin_blocks = self
                .plugins
                .approval_blocks(&slot.dto.requested_capabilities);
            if capabilities
                .iter()
                .any(|cap| slot.dto.plugin_blocks.contains_key(cap))
            {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "assistance_plugin_unavailable",
                ));
            }
        }
        if let Some(slot) = pending.as_ref() {
            let still_pinned = self
                .incoming_peers
                .check(slot.dto.peer_device_id, slot.authenticated_peer_key)?;
            if slot.dto.known_peer && !still_pinned {
                return Err(DomainError::new(
                    ErrorCode::IdentityChanged,
                    "已记住的设备身份失效，请重新连接并核实身份。",
                ));
            }
        }
        let slot = pending.take().ok_or_else(|| {
            DomainError::new(ErrorCode::SessionRevoked, "approval no longer pending")
        })?;
        // Local approval decision, not a claim the remote session is active.
        self.audit.record_scoped(
            AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-owner".into(),
                action: "session.approve".into(),
                decision: "approved".into(),
                result: format!(
                    "local_decision_only; lifetime={}; {}; files={}; ordinary_operations={}",
                    if until_disconnect {
                        "until_disconnect"
                    } else {
                        "fixed"
                    },
                    if session_operations_preauthorized
                        && capabilities.iter().any(|cap| matches!(
                            cap,
                            Capability::FullTerminal | Capability::PredefinedAction
                        ))
                    {
                        "session-scoped direct command grant"
                    } else if command_preauthorized {
                        "explicit direct command grant"
                    } else {
                        "per-operation approval"
                    },
                    if session_operations_preauthorized
                        && capabilities.contains(&Capability::FileWrite)
                    {
                        "shared_root_new_and_overwrite"
                    } else if new_files_preauthorized {
                        "new_files_only"
                    } else {
                        "per_file"
                    },
                    if session_operations_preauthorized {
                        "selected_session_capabilities"
                    } else {
                        "legacy"
                    },
                ),
                at: Utc::now(),
            },
            session_id,
            None,
        )?;
        slot.tx
            .send(OwnerDecision::ApproveWithOptions {
                granted_capabilities: capabilities,
                options,
            })
            .map_err(|_| DomainError::new(ErrorCode::SessionRevoked, "approval expired"))
    }

    pub fn confirm_operation(
        &self,
        caller: &str,
        id: Uuid,
        confirm: bool,
    ) -> Result<(), DomainError> {
        self.decide_operation(
            caller,
            id,
            if confirm {
                ReadDecision::Once
            } else {
                ReadDecision::Deny
            },
        )
    }
    pub fn decide_operation(
        &self,
        caller: &str,
        id: Uuid,
        decision: ReadDecision,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let mut slot = self
            .pending_operation
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "operation lock poisoned"))?;
        if !slot.as_ref().is_some_and(|p| {
            p.dto.id == id
                && !p.tx.is_closed()
                && (matches!(decision, ReadDecision::Once | ReadDecision::Deny)
                    || p.dto.kind == "workspace_read")
        }) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "no matching pending operation",
            ));
        }
        let event = AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "operation.approve".to_owned(),
            decision: match decision {
                ReadDecision::Deny => "denied",
                ReadDecision::Once => "approved",
                ReadDecision::Pages => "approved_pages",
                ReadDecision::Project => "approved_project",
            }
            .to_owned(),
            result: id.to_string(),
            at: Utc::now(),
        };
        if let Some(session_id) = slot.as_ref().and_then(|p| p.session_id) {
            self.audit.record_scoped(event, session_id, None)?;
        } else {
            self.audit.record(event)?;
        }
        slot.take()
            .ok_or_else(|| DomainError::new(ErrorCode::SessionRevoked, "operation expired"))?
            .tx
            .send(decision)
            .map_err(|_| DomainError::new(ErrorCode::SessionRevoked, "operation expired"))
    }
    pub fn deny_incoming_session(
        &self,
        caller_user: &str,
        reason: &str,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller_user)?;
        let mut session_id = None;
        if let Ok(mut guard) = self.pending_approval.lock() {
            if let Some(slot) = guard.take() {
                session_id = Some(slot.dto.session_id);
                let _ = slot.tx.send(OwnerDecision::Deny {
                    reason: reason.to_owned(),
                });
            }
        }
        let event = AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "session.approve".to_owned(),
            decision: "denied".to_owned(),
            result: "local_owner_denied".to_owned(),
            at: Utc::now(),
        };
        if let Some(session_id) = session_id {
            let _ = self.audit.record_scoped(event, session_id, None);
        } else {
            let _ = self.audit.record(event);
        }
        Ok(())
    }

    /// 发起主控端真实加密连接：完成后先挂起 `pending_fingerprint` 等待用户确认指纹。
    pub async fn start_connect(
        &self,
        caller_user: &str,
        target_device_id: DeviceId,
        invite_code: String,
    ) -> Result<(), DomainError> {
        self.start_connect_with_terminal(caller_user, target_device_id, invite_code, false)
            .await
    }
    pub async fn start_connect_with_terminal(
        &self,
        caller_user: &str,
        target_device_id: DeviceId,
        invite_code: String,
        request_full_terminal: bool,
    ) -> Result<(), DomainError> {
        self.start_connect_with_tools(
            caller_user,
            target_device_id,
            invite_code,
            request_full_terminal,
            BTreeSet::new(),
        )
        .await
    }

    pub async fn start_connect_with_tools(
        &self,
        caller_user: &str,
        target_device_id: impl ToString,
        invite_code: String,
        request_full_terminal: bool,
        requested_tools: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller_user)?;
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
        let trimmed = invite_code.trim().to_owned();
        if trimmed.is_empty() {
            return Err(DomainError::invalid_argument("invite code cannot be empty"));
        }
        let cfg = self.current_config()?;
        ensure_network_allowed(cfg.network_policy)?;
        let turn_config = self.load_turn_config(&cfg).await?;

        let (tx, mut revoke_rx) = watch::channel(false);
        self.reserve_connection(tx)?;
        if self.host_invite_epoch.load(Ordering::Acquire) != epoch {
            self.finish_connection();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "connection cancelled",
            ));
        }
        // 清理旧挂起指纹状态
        if let Ok(mut slot) = self.pending_fingerprint.lock() {
            *slot = None;
        }

        let identity = DeviceIdentity::from_parts(
            self.identity.device_id,
            self.identity.public_key,
            *self.identity.private_key_bytes(),
        );
        let fp_slot = Arc::clone(&self.pending_fingerprint);
        let peer_registry = Arc::clone(&self.peer_registry);
        let active_session = Arc::clone(&self.active_session);
        let active_controller = Arc::clone(&self.active_controller);
        let relay_status = Arc::clone(&self.relay_status);
        let audit_clone = self.audit.clone();
        let busy = self.host_revoke_tx.clone();
        let connection_error = self.connection_error.clone();

        tokio::spawn(async move {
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
            let verifier_revoke = revoke_rx.clone();
            let res = tokio::select! {biased;
                _ = revoke_rx.changed() => Err(DomainError::new(ErrorCode::SessionRevoked,"connection cancelled")),
                result = async {
                    let target_device_id=agentlink_transport::RelayHttpClient::new(&cfg.relay_url)?.resolve_device_address(&target_address).await?;
                    let verifier = DesktopFingerprintVerifier {
                        resolved_address: agentlink_transport::relay_client::numeric_device_address(&target_address).map(|address|(target_device_id,address)),
                        slot: Arc::clone(&fp_slot),
                        remember: None,
                        revoke: verifier_revoke,
                    };
                    ControllerSession::connect_with_invite_ice(
                &cfg.relay_url,
                cfg.network_policy,
                TransportPreference::Auto,
                &identity,
                &cfg.alias,
                target_device_id,
                &trimmed,
                caps,
                &peer_registry,
                &verifier,
                cfg.stun_endpoint,
                turn_config,
            ).await } => result,
            };

            if let Ok(mut slot) = fp_slot.lock() {
                *slot = None;
            }

            // Serialize final publication with local stop. Never resurrect a cancelled connection.
            let Ok(mut busy_guard) = busy.lock() else {
                return;
            };
            if *revoke_rx.borrow() {
                *busy_guard = None;
                return;
            }
            match res {
                Ok(session) => {
                    let dto = DesktopSessionDto {
                        readiness: Some(
                            agentlink_session_core::daemon::SessionSummary::controller_readiness(
                                &session,
                            ),
                        ),
                        host_peer_key: None,
                        known_peer: false,
                        session_id: session.session_id,
                        peer_device_id: session.target_device_id,
                        // The typed address was resolved to this exact target before the
                        // identity-authenticated connection succeeded. UUID entries remain unknown.
                        peer_public_address: session.target_public_address.or_else(|| {
                            agentlink_transport::relay_client::numeric_device_address(
                                &target_address,
                            )
                        }),
                        peer_os: session.target_os.clone(),
                        peer_arch: session.target_arch.clone(),
                        peer_alias: session.target_alias.clone().unwrap_or_else(|| {
                            format!(
                                "远程设备 ({})",
                                &session.target_fingerprint
                                    [..8.min(session.target_fingerprint.len())]
                            )
                        }),
                        state: SessionState::Active,
                        capabilities: session.granted_capabilities.clone(),
                        connected_at: session.connected_at,
                        expires_at: session.live_until(),
                        until_disconnect: session.until_disconnect,
                        command_policy_expires_at: None,
                        role: "controller".to_owned(),
                        new_operations_paused: false,
                        command_preauthorized: false,
                        rpc_queue: Some(session.rpc_queue()),
                    };
                    if let Ok(mut status) = relay_status.lock() {
                        *status = "connected".to_owned();
                    }
                    let session = Arc::new(session);
                    if let Err(error) = active_controller.publish(session.clone()) {
                        session.request_local_stop();
                        tokio::spawn(async move {
                            let _ = session
                                .notify_after_local_stop("desktop_publication_failed")
                                .await;
                        });
                        if let Ok(mut value) = connection_error.lock() {
                            *value = Some(error.to_string());
                        }
                        *busy_guard = None;
                        return;
                    }
                    if let Ok(mut sess) = active_session.lock() {
                        *sess = Some(dto);
                    }
                    let state_changes = active_session.changes();
                    let observed_session = Arc::downgrade(&session);
                    let mut signal = session.subscribe_state_changes();
                    // A direct controller can close or renew independently of
                    // any desktop IPC command. Watch its exact local authority.
                    tokio::spawn(async move {
                        state_changes.mark(Section::Connection);
                        loop {
                            let Some(current) = observed_session.upgrade() else {
                                break;
                            };
                            if current.is_closed() {
                                state_changes.mark(Section::Connection);
                                break;
                            }
                            let until = (current.live_until() - Utc::now())
                                .to_std()
                                .unwrap_or_default();
                            drop(current);
                            let critical = tokio::select! { biased;
                                _ = tokio::time::sleep(until) => true,
                                critical = signal.changed() => critical,
                            };
                            state_changes.mark(if critical {
                                Section::Connection
                            } else {
                                Section::ControllerMetrics
                            });
                        }
                    });

                    let _ = audit_clone.record_scoped(
                        AuditEvent {
                            event_id: Uuid::new_v4(),
                            actor: "local-controller".to_owned(),
                            action: "session.connect".to_owned(),
                            decision: "approved".to_owned(),
                            result: "ok".to_owned(),
                            at: Utc::now(),
                        },
                        session.session_id,
                        None,
                    );
                }
                Err(err) => {
                    if let Ok(mut e) = connection_error.lock() {
                        *e = Some(format!("{:?}: {}", err.code(), err.message()));
                    }
                    let _ = audit_clone.record(AuditEvent {
                        event_id: Uuid::new_v4(),
                        actor: "local-controller".to_owned(),
                        action: "session.connect".to_owned(),
                        decision: "failed".to_owned(),
                        result: format!("{:?}", err.code()),
                        at: Utc::now(),
                    });
                }
            }
            *busy_guard = None;
        });

        Ok(())
    }

    pub fn confirm_peer_fingerprint(
        &self,
        caller_user: &str,
        id: Uuid,
        confirm: bool,
    ) -> Result<(), DomainError> {
        self.confirm_peer_fingerprint_with_remember(caller_user, id, confirm, false)
    }

    pub fn confirm_peer_fingerprint_with_remember(
        &self,
        caller_user: &str,
        id: Uuid,
        confirm: bool,
        remember: bool,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller_user)?;
        let mut slot = self
            .pending_fingerprint
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "fingerprint lock poisoned"))?;
        if !slot.as_ref().is_some_and(|p| p.dto.id == id) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "no matching fingerprint request",
            ));
        }
        let s = slot.take().ok_or_else(|| {
            DomainError::new(ErrorCode::SessionRevoked, "fingerprint request expired")
        })?;
        let expired = s
            .dto
            .verification_expires_at
            .is_some_and(|deadline| deadline <= Utc::now());
        if expired {
            let _ = s.tx.send((false, false));
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "身份核验已过期，请重新连接。",
            ));
        }
        s.tx.send((confirm, confirm && remember && s.dto.remember_supported))
            .map_err(|_| {
                DomainError::new(ErrorCode::SessionRevoked, "fingerprint request expired")
            })?;
        self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-controller".to_owned(),
            action: "peer.verify_fingerprint".to_owned(),
            decision: if confirm { "confirmed" } else { "rejected" }.to_owned(),
            result: "ok".to_owned(),
            at: Utc::now(),
        })?;
        Ok(())
    }

    pub fn set_host_new_operations_paused(
        &self,
        caller: &str,
        session_id: SessionId,
        paused: bool,
    ) -> Result<bool, DomainError> {
        self.guard.verify_caller(caller)?;
        let mut active = self
            .active_session
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "session lock poisoned"))?;
        let session = active
            .as_mut()
            .filter(|s| {
                s.session_id == session_id
                    && s.role == "host"
                    && s.state == SessionState::Active
                    && Utc::now() < s.expires_at
            })
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    "no matching active target-side session",
                )
            })?;
        self.host_admission.set_paused(paused)?;
        session.new_operations_paused = self.host_admission.is_paused();
        // Invalidate pending approval while holding the gate's generation; an
        // approval that raced with pause cannot pass the application recheck.
        if paused {
            if let Ok(mut pending) = self.pending_operation.lock() {
                if let Some(slot) = pending.take() {
                    let _ = slot.tx.send(ReadDecision::Deny);
                }
            }
        }
        self.audit.record_scoped(
            AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-owner".to_owned(),
                action: if paused {
                    "session.pause_new"
                } else {
                    "session.resume_new"
                }
                .to_owned(),
                decision: "applied".to_owned(),
                result: session_id.to_string(),
                at: Utc::now(),
            },
            session_id,
            None,
        )?;
        Ok(session.new_operations_paused)
    }

    pub fn revoke_active_session(
        &self,
        caller_user: &str,
        reason: &str,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller_user)?;
        let mut uncertain = false;
        self.host_invite_epoch.fetch_add(1, Ordering::AcqRel);
        self.plugins.computer_windows.clear();
        // First signal the target stop and release every pending approval.
        match self.host_revoke_tx.lock() {
            Ok(tx_guard) => {
                if let Some(tx) = tx_guard.as_ref() {
                    let _ = tx.send(true);
                }
            }
            Err(_) => uncertain = true,
        }
        self.state_changes.mark(Section::Connection);
        if reason == "immediate_disconnect"
            && self
                .current_config()
                .and_then(|cfg| self.save_host_code_switch(false, &cfg.relay_url, None))
                .is_err()
        {
            uncertain = true;
        }
        // A GUI-originated shared connection has its own attempt identity.
        // Keep busy state until the daemon confirms the cancellation fence.
        if let Err(error) = self.cancel_shared_connect_if_pending(caller_user, reason) {
            uncertain = true;
            if let Ok(mut e) = self.connection_error.lock() {
                *e = Some(error.to_string());
            }
        }
        match self.pending_operation.lock() {
            Ok(mut op) => {
                *op = None;
            }
            Err(_) => uncertain = true,
        }
        match self.pending_approval.lock() {
            Ok(mut slot) => {
                if let Some(p) = slot.take() {
                    let _ = p.tx.send(OwnerDecision::Deny {
                        reason: reason.to_owned(),
                    });
                }
            }
            Err(_) => uncertain = true,
        }
        match self.pending_pairing.lock() {
            Ok(mut slot) => *slot = None,
            Err(_) => uncertain = true,
        }
        match self.pending_fingerprint.lock() {
            Ok(mut slot) => {
                if let Some(p) = slot.take() {
                    let _ = p.tx.send((false, false));
                }
            }
            Err(_) => uncertain = true,
        }
        let ctrl = match self.active_controller.take_single() {
            Ok(session) => session,
            Err(_) => {
                uncertain = true;
                None
            }
        };
        let controller_id = ctrl.as_ref().map(|c| c.session_id);
        if let Some(controller) = ctrl {
            let claimed = controller.request_local_stop();
            if claimed {
                let reason_owned = reason.to_owned();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = controller.notify_after_local_stop(&reason_owned).await;
                    });
                }
            }
        }
        let session_id = match self.active_session.lock() {
            Ok(mut active) => active.take().map(|s| s.session_id).or(controller_id),
            Err(_) => {
                uncertain = true;
                controller_id
            }
        };
        if let Some(session_id) = session_id {
            if let Ok(mut transfers) = self.transfers.lock() {
                for row in transfers.iter_mut().filter(|r| r.session_id == session_id) {
                    if !matches!(
                        row.state.as_str(),
                        "completed" | "failed" | "unknown" | "suspended"
                    ) {
                        row.state = "unknown".to_owned();
                        row.error = Some("LocalSessionStopped".to_owned());
                    }
                }
            }
            if let Ok(mut tasks) = self.tasks.lock() {
                for task in tasks.iter_mut().filter(|t| t.session_id == session_id) {
                    if matches!(
                        task.state.as_str(),
                        "running" | "cancelling" | "awaiting_approval"
                    ) {
                        task.state = "unknown".to_owned();
                        task.evidence = None;
                    }
                }
            }
        }
        if let Ok(mut status) = self.relay_status.lock() {
            if *status != "offline" {
                *status = "disconnected".to_owned();
            }
        }
        if uncertain {
            Err(DomainError::new(
                ErrorCode::StateUnknown,
                "local stop could not be fully confirmed",
            ))
        } else {
            Ok(())
        }
    }

    pub fn update_network_policy(
        &self,
        caller_user: &str,
        policy: NetworkPolicy,
    ) -> Result<NetworkPolicy, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let was_policy = {
            let mut guard = self
                .config
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
            let was_policy = guard.network_policy;
            let mut next = guard.clone();
            next.network_policy = policy;
            save_config_atomic(&self.data_dir, &next)?;
            *guard = next;
            was_policy
        };
        if ((was_policy.allows_lan_direct() && !policy.allows_lan_direct())
            || (was_policy.allows_p2p_direct() && !policy.allows_p2p_direct()))
            && policy != NetworkPolicy::Offline
        {
            self.revoke_active_session(caller_user, "policy_lan_direct_disabled")?;
        }
        if policy == NetworkPolicy::Offline {
            if let Ok(mut status) = self.relay_status.lock() {
                *status = "offline".to_owned();
            }
            let _ = self.revoke_active_session(caller_user, "policy_offline");
        } else if let Ok(mut status) = self.relay_status.lock() {
            if *status == "offline" {
                *status = "disconnected".to_owned();
            }
        }
        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "policy.update".to_owned(),
            decision: "applied".to_owned(),
            result: format!("{policy:?}"),
            at: Utc::now(),
        });
        Ok(policy)
    }

    /// 退出临时客户端时立即撤销所有活跃会话、取消宿主等待与主控连接，旧会话立即失效（D04）。
    #[must_use]
    pub fn has_pending_cleanup(&self) -> bool {
        self.host_revoke_tx
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(true)
    }
    pub fn on_temporary_window_close(&self, caller_user: &str) -> Result<(), DomainError> {
        self.revoke_active_session(caller_user, "window_closed")
    }
}
