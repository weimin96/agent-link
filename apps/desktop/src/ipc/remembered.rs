//! Owner-only rendezvous, separate from Noise identity pins and session grants.
use super::*;
use agentlink_domain::Redacted;
use agentlink_protocol::rendezvous;
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostCodeAction {
    Status,
    Reveal,
    Rotate,
    Listen,
    Set,
    #[serde(skip)]
    Restore,
    Stop,
    Forget,
}
#[derive(serde::Serialize)]
pub struct HostCodeStatus {
    pub device_id: DeviceId,
    pub listening: bool,
    pub occupied: bool,
    pub enabled: bool,
    /// Whether a code exists in the local credential vault, not whether it is accepting connections.
    pub has_code: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactAction {
    Save,
    Connect,
    Forget,
}

pub(super) trait SavedStore: Send + Sync {
    fn load_secret(&self, account: &str) -> Result<Option<Redacted<String>>, DomainError>;
    fn save_secret(&self, account: &str, value: &str) -> Result<(), DomainError>;
    fn forget_secret(&self, account: &str) -> Result<(), DomainError>;
}
impl SavedStore for SqliteCredentialStore {
    fn load_secret(&self, a: &str) -> Result<Option<Redacted<String>>, DomainError> {
        SqliteCredentialStore::load_secret(self, a)
    }
    fn save_secret(&self, a: &str, v: &str) -> Result<(), DomainError> {
        SqliteCredentialStore::save_secret(self, a, v)
    }
    fn forget_secret(&self, a: &str) -> Result<(), DomainError> {
        SqliteCredentialStore::forget_secret(self, a)
    }
}
impl DesktopAppCore {
    pub(super) async fn vault<T: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn SavedStore) -> Result<T, DomainError> + Send + 'static,
    ) -> Result<T, DomainError> {
        if !cfg!(any(target_os = "macos", windows, test)) {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "此平台未接入原生凭据库",
            ));
        }
        let store = self.remembered_vault.clone();
        tokio::task::spawn_blocking(move || f(store.as_ref()))
            .await
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "系统凭据操作未确认"))?
    }
    pub async fn host_code(
        &self,
        caller: &str,
        action: HostCodeAction,
    ) -> Result<HostCodeStatus, DomainError> {
        self.configure_host_code(caller, action, None).await
    }
    pub fn record_host_restore_failure(&self, code: ErrorCode) {
        if let Ok(mut e) = self.connection_error.lock() {
            *e = Some(format!(
                "{code:?}: 长期协助码未开启，请在本机检查网络与凭据，再点重试接收。"
            ));
        }
    }
    pub(super) fn save_host_code_switch(
        &self,
        enabled: bool,
        expected_relay: &str,
        expected_epoch: Option<u64>,
    ) -> Result<(), DomainError> {
        let mut cfg = self
            .config
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "协助码设置不可用"))?;
        if expected_epoch.is_some_and(|e| self.host_invite_epoch.load(Ordering::Acquire) != e) {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "本次设置已取消",
            ));
        }
        if cfg.relay_url != expected_relay {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继已更换，请重试",
            ));
        }
        let next_value = enabled.then_some(self.identity.device_id);
        if cfg.long_invite_device != next_value {
            let mut next = cfg.clone();
            next.long_invite_device = next_value;
            save_config_atomic(&self.data_dir, &next)?;
            *cfg = next;
        }
        Ok(())
    }
    /// Only called once on app launch. No reconnect loop or persistence of an approval.
    pub async fn restore_host_code(&self) -> Result<(), DomainError> {
        self.configure_host_code(self.owner_user(), HostCodeAction::Restore, None)
            .await
            .map(|_| ())
    }
    pub async fn configure_host_code(
        &self,
        caller: &str,
        action: HostCodeAction,
        input: Option<String>,
    ) -> Result<HostCodeStatus, DomainError> {
        self.guard.verify_caller(caller)?;
        let epoch = self.host_invite_epoch.load(Ordering::Acquire);
        let _change = self.remembered_change.lock().await;
        let id = self.identity.device_id;
        let cfg = self.current_config()?;
        let restoring = matches!(action, HostCodeAction::Restore);
        let action = if restoring
            && (cfg.long_invite_device != Some(id) || cfg.network_policy == NetworkPolicy::Offline)
        {
            HostCodeAction::Status
        } else {
            action
        };
        let relay = cfg.relay_url;
        let legacy_account = SqliteCredentialStore::account_for_rendezvous(id, &relay, None);
        // Old publishers/reader indexes could be known by the relay. They must
        // never be silently promoted into the password-authenticated protocol.
        let account = format!("{legacy_account}.pake1");
        if restoring
            && cfg.long_invite_device == Some(id)
            && cfg.network_policy != NetworkPolicy::Offline
        {
            let current = account.clone();
            if !self
                .vault(move |store| Ok(store.load_secret(&current)?.is_some()))
                .await?
            {
                self.save_host_code_switch(false, &relay, Some(epoch))?;
                return Err(DomainError::new(
                    ErrorCode::Unauthenticated,
                    "协助码认证已升级，请重新设置长期协助码",
                ));
            }
        }
        let mut code = None;
        let disable = async {
            let mut slot = self.live_invite.lock().await;
            // Unknown is not idle. Verify both gates before disabling the persisted
            // switch, spending a relay alias, removing a saved secret or stopping a session.
            let active = self
                .active_session
                .lock()
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "session state unavailable")
                })?
                .is_some();
            let pending = self
                .pending_approval
                .lock()
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "approval state unavailable")
                })?
                .is_some();
            let stored = self.save_host_code_switch(false, &relay, None);
            if let Some(live) = slot.as_mut().filter(|v| v.long.is_some()) {
                if active || pending || live.view.used.load(Ordering::Acquire) {
                    // Its parent invitation has already been spent. Keep this independently approved session.
                    live.pairing_auth
                        .disable(agentlink_application::PairingKind::Long)?;
                    live.long = None;
                } else {
                    if let Err(reason) = live
                        .disable_long(&agentlink_transport::RelayHttpClient::new(&relay)?, id)
                        .await
                    {
                        live.long = None;
                        self.remembered_listening.store(false, Ordering::Release);
                        self.live_invite.changed();
                        self.revoke_active_session(caller, "host_code_disable_unconfirmed")?;
                        return Err(DomainError::new(
                            reason.code(),
                            "本机已停止本轮等待；中继未确认清理。需要临时码时请重新生成。",
                        ));
                    }
                    if !live.view.short.load(Ordering::Acquire) {
                        self.revoke_active_session(caller, "owner_disabled_host_code")?;
                    }
                }
            }
            self.remembered_listening.store(false, Ordering::Release);
            self.live_invite.changed();
            stored
        };
        let has_code = match action {
            HostCodeAction::Status => {
                self.vault(move |store| Ok(store.load_secret(&account)?.is_some()))
                    .await?
            }
            HostCodeAction::Stop => {
                disable.await?;
                self.vault(move |store| Ok(store.load_secret(&account)?.is_some()))
                    .await?
            }
            HostCodeAction::Forget => {
                disable.await?;
                self.vault(move |s| s.forget_secret(&account)).await?;
                false
            }
            action => {
                let edit = matches!(action, HostCodeAction::Set | HostCodeAction::Rotate);
                let start = matches!(action, HostCodeAction::Set | HostCodeAction::Listen);
                let custom = if matches!(action, HostCodeAction::Set) {
                    let raw = input.as_deref().unwrap_or_default().trim();
                    let full = if raw.starts_with("DB2-") {
                        raw.to_owned()
                    } else {
                        format!("DB2-{raw}")
                    };
                    Some(rendezvous::normalize_new_custom(&full).ok_or_else(|| {
                        DomainError::invalid_argument(
                            "自定义长期码需 6–32 位，含字母和数字，可用 - 或 _",
                        )
                    })?)
                } else {
                    None
                };
                let rotate = matches!(action, HostCodeAction::Rotate);
                let account_read = account.clone();
                let (secret, needs_save) = self
                    .vault(move |store| {
                        if let Some(value) = custom.as_ref() {
                            if let Some(previous) = store.load_secret(&legacy_account)? {
                                if previous.expose().strip_prefix("custom:") == Some(value.as_str())
                                {
                                    return Err(DomainError::invalid_argument(
                                        "请使用与升级前不同的长期协助码",
                                    ));
                                }
                            }
                        }
                        if !edit {
                            if let Some(stored) = store.load_secret(&account_read)? {
                                if let Some(custom) = stored.expose().strip_prefix("custom:") {
                                    let reader =
                                        rendezvous::normalize(custom).ok_or_else(|| {
                                            DomainError::new(
                                                ErrorCode::StateUnknown,
                                                "长期码配置损坏，请重新设置",
                                            )
                                        })?;
                                    let publisher = store
                                        .load_secret(&format!("{account_read}.custom-owner"))?
                                        .ok_or_else(|| {
                                            DomainError::new(
                                                ErrorCode::StateUnknown,
                                                "设备长期码发布凭据不可用",
                                            )
                                        })?;
                                    return Ok((
                                        LongCode {
                                            publisher,
                                            reader: Redacted::new(reader),
                                        },
                                        false,
                                    ));
                                }
                                let reader = rendezvous::reader_code(id, stored.expose())?;
                                return Ok((
                                    LongCode {
                                        publisher: stored,
                                        reader,
                                    },
                                    false,
                                ));
                            }
                        }
                        if let Some(custom) = custom {
                            let owner_key = format!("{account_read}.custom-owner");
                            let publisher = if let Some(saved) = store.load_secret(&owner_key)? {
                                saved
                            } else {
                                let key = SqliteCredentialStore::generate_publisher()?;
                                store.save_secret(&owner_key, key.expose())?;
                                key
                            };
                            Ok((
                                LongCode {
                                    publisher,
                                    reader: Redacted::new(custom),
                                },
                                true,
                            ))
                        } else if start || rotate {
                            let publisher = SqliteCredentialStore::generate_publisher()?;
                            let reader = rendezvous::reader_code(id, publisher.expose())?;
                            Ok((LongCode { publisher, reader }, true))
                        } else {
                            Err(DomainError::new(
                                ErrorCode::CapabilityUnavailable,
                                "尚未设置长期码，可直接启用或自定义",
                            ))
                        }
                    })
                    .await?;
                let enable = start
                    || restoring
                    || (rotate && self.remembered_listening.load(Ordering::Acquire));
                if enable {
                    self.create_invite_kind(caller, Some(secret.clone()), None, epoch)
                        .await?;
                }
                if needs_save {
                    let value = if secret.reader.expose().starts_with("DB2-") {
                        format!("custom:{}", secret.reader.expose())
                    } else {
                        secret.publisher.expose().to_owned()
                    };
                    if let Err(e) = self.vault(move |s| s.save_secret(&account, &value)).await {
                        if enable {
                            let _ = self.revoke_active_session(caller, "host_code_vault_failed");
                        }
                        return Err(e);
                    }
                }
                if enable && !restoring {
                    if let Err(e) = self.save_host_code_switch(true, &relay, Some(epoch)) {
                        let _ = self.revoke_active_session(caller, "host_code_setting_failed");
                        return Err(e);
                    }
                }
                if !restoring {
                    code = Some(secret.reader.expose().clone());
                }
                true
            }
        };
        Ok(HostCodeStatus {
            device_id: id,
            enabled: self.current_config()?.long_invite_device == Some(id),
            occupied: self
                .live_invite
                .observe()
                .is_some_and(|view| view.used.load(Ordering::Acquire)),
            listening: self.remembered_listening.load(Ordering::Acquire),
            has_code,
            code,
        })
    }
    pub async fn contact_code(
        &self,
        caller: &str,
        device: DeviceId,
        action: ContactAction,
        code: Option<String>,
    ) -> Result<(), DomainError> {
        self.contact_code_with_options(caller, device, action, code, false, BTreeSet::new())
            .await
    }

    pub async fn contact_code_with_options(
        &self,
        caller: &str,
        device: DeviceId,
        action: ContactAction,
        code: Option<String>,
        request_full_terminal: bool,
        requested_tools: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let directory = self.shared_daemon.devices().await?;
        let row = directory
            .devices
            .into_iter()
            .find(|r| r.device_id == device && r.bound)
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    "请先通过一次性协助核对并绑定这台设备",
                )
            })?;
        let relay = self.current_config()?.relay_url;
        let account = SqliteCredentialStore::account_for_rendezvous(
            self.identity.device_id,
            &relay,
            Some((device, &row.fingerprint)),
        );
        match action {
            ContactAction::Save => {
                let value = code
                    .as_deref()
                    .and_then(rendezvous::normalize)
                    .ok_or_else(|| {
                        DomainError::invalid_argument(
                            "请输入对方生成的 DB1 长期协助码，不能保存一次性短码",
                        )
                    })?;
                self.vault(move |store| store.save_secret(&account, &value))
                    .await?;
                self.invalidate_favorites();
                Ok(())
            }
            ContactAction::Forget => {
                self.vault(move |store| store.forget_secret(&account))
                    .await?;
                self.invalidate_favorites();
                Ok(())
            }
            ContactAction::Connect => {
                ensure_network_allowed(self.current_config()?.network_policy)?;
                let code: Redacted<String> = self
                    .vault(move |store| {
                        store.load_secret(&account)?.ok_or_else(|| {
                            DomainError::new(
                                ErrorCode::CapabilityUnavailable,
                                "尚未为此设备保存长期协助码",
                            )
                        })
                    })
                    .await?;
                let normalized = rendezvous::normalize(code.expose()).ok_or_else(|| {
                    DomainError::new(ErrorCode::StateUnknown, "本机所存协助码无效，请重新保存")
                })?;
                self.start_checked_connect_with_tools(
                    caller,
                    device,
                    normalized,
                    request_full_terminal,
                    Some(super::shared_connect::ContactExpectation {
                        relay,
                        peer: Some((device, row.fingerprint)),
                        require_bound: true,
                        verified_address: None,
                    }),
                    requested_tools,
                )
                .await
            }
        }
    }
}

pub(super) struct VerifiedContact {
    pub ordinary: DesktopFingerprintVerifier,
    pub directory: agentlink_session_core::shared_daemon::SharedDaemonClient,
    pub expected: Option<(DeviceId, String, String)>,
    pub require_bound: bool,
}
#[async_trait]
impl FingerprintVerifier for VerifiedContact {
    async fn verify_authenticated_peer(
        &self,
        device: DeviceId,
        peer: &str,
        already_pinned: bool,
        _metadata: &PairingPeerMetadata,
    ) -> bool {
        if *self.ordinary.revoke.borrow() {
            return false;
        }
        if let Some((expected, pin, _)) = &self.expected {
            if device != *expected || peer != pin {
                return false;
            }
            if self.require_bound
                && !(already_pinned
                    && self.directory.devices().await.is_ok_and(|d| {
                        d.manager_running
                            && d.devices
                                .iter()
                                .any(|r| r.bound && r.device_id == device && r.fingerprint == *pin)
                    }))
            {
                return false;
            }
        }
        if *self.ordinary.revoke.borrow() {
            return false;
        }
        // Persist only the cryptographically verified identity, after the
        // independent target-local authorization succeeds. No permission is saved.
        if let Some(remember) = &self.ordinary.remember {
            remember.store(true, Ordering::Release);
        }
        true
    }
    async fn verify_peer(
        &self,
        device: DeviceId,
        peer: &str,
        local: &str,
        already_pinned: bool,
    ) -> bool {
        self.verify_peer_with_code(device, peer, local, already_pinned, None, None)
            .await
    }
    async fn verify_peer_with_code(
        &self,
        device: DeviceId,
        peer: &str,
        local: &str,
        already_pinned: bool,
        code: Option<&str>,
        expires_at_ms: Option<i64>,
    ) -> bool {
        self.verify_peer_with_metadata(
            device,
            peer,
            local,
            already_pinned,
            code,
            expires_at_ms,
            &PairingPeerMetadata::default(),
        )
        .await
    }
    async fn verify_peer_with_metadata(
        &self,
        device: DeviceId,
        peer: &str,
        local: &str,
        already_pinned: bool,
        code: Option<&str>,
        expires_at_ms: Option<i64>,
        metadata: &PairingPeerMetadata,
    ) -> bool {
        if let Some((expected, pin, _)) = &self.expected {
            // The daemon checks the complete pinned Noise static key, not just
            // this display fingerprint. Never fall back to first-use prompting.
            if device != *expected || peer != pin {
                return false;
            }
            if self.require_bound {
                return already_pinned
                    && self.directory.devices().await.is_ok_and(|directory| {
                        directory.manager_running
                            && directory
                                .devices
                                .iter()
                                .any(|r| r.bound && r.device_id == device && r.fingerprint == *pin)
                    });
            }
            // An unbound bookmark narrows the expected fingerprint but still
            // needs the ordinary human identity review; never auto-pin it.
        }
        // A volatile session pin alone is not an owner's persistent binding.
        // The previous recorded alias is eligible only after the daemon has
        // checked the complete exact static key. Never infer a first-peer name.
        let mut previous_alias = None;
        if already_pinned {
            if let Ok(directory) = self.directory.devices().await {
                if directory.manager_running {
                    if let Some(row) = directory
                        .devices
                        .into_iter()
                        .find(|r| r.device_id == device && r.fingerprint == peer)
                    {
                        if row.bound {
                            return true;
                        }
                        previous_alias = row
                            .label
                            .or(row.remote_alias)
                            .map(|name| format!("上次名称：{name}"));
                    }
                }
            }
        }
        self.ordinary
            .verify(
                device,
                peer,
                local,
                already_pinned,
                FingerprintDisplay {
                    code,
                    expires_at: expires_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
                    alias: previous_alias,
                    metadata: metadata.clone(),
                },
            )
            .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use agentlink_identity::MemoryCredentialStore;
    use std::{collections::HashMap, time::Duration};
    use tempfile::TempDir;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    #[derive(Default)]
    struct MemoryVault(Mutex<HashMap<String, Redacted<String>>>);
    impl MemoryVault {
        fn records(
            &self,
        ) -> Result<std::sync::MutexGuard<'_, HashMap<String, Redacted<String>>>, DomainError>
        {
            self.0
                .lock()
                .map_err(|_| DomainError::invalid_argument("fixture vault unavailable"))
        }
    }
    impl SavedStore for MemoryVault {
        fn load_secret(&self, k: &str) -> Result<Option<Redacted<String>>, DomainError> {
            Ok(self.records()?.get(k).cloned())
        }
        fn save_secret(&self, k: &str, v: &str) -> Result<(), DomainError> {
            self.records()?
                .insert(k.to_owned(), Redacted::new(v.to_owned()));
            Ok(())
        }
        fn forget_secret(&self, k: &str) -> Result<(), DomainError> {
            self.records()?.remove(k);
            Ok(())
        }
    }
    async fn until<T>(mut f: impl FnMut() -> Option<T>) -> Result<T, Box<dyn std::error::Error>> {
        Ok(tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if let Some(v) = f() {
                    return v;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?)
    }
    fn fixture(dir: &TempDir, relay: &str) -> Result<DesktopAppCore, DomainError> {
        let mut core = DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("owner"),
            dir.path().to_owned(),
            &MemoryCredentialStore::new(),
        )?;
        core.remembered_vault = Arc::new(MemoryVault::default());
        core.update_relay_url("owner", relay.into())?;
        Ok(core)
    }
    #[tokio::test]
    async fn stopping_during_numeric_id_lookup_never_claims() -> TestResult {
        use axum::{routing::post, Json, Router};
        use tokio::sync::Notify;
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let claims = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (entered_server, release_server) = (entered.clone(), release.clone());
        let claims_server = claims.clone();
        let app = Router::new()
            .route(
                "/v1/devices/resolve-address",
                post(move || {
                    let entered = entered_server.clone();
                    let release = release_server.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Json(serde_json::json!({"device_id":DeviceId::new()}))
                    }
                }),
            )
            .route(
                "/v1/mailbox/claim-target",
                post(move || {
                    let claims = claims_server.clone();
                    async move {
                        claims.fetch_add(1, Ordering::SeqCst);
                        axum::http::StatusCode::FORBIDDEN
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let relay = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        for shared in [false, true] {
            let dir = TempDir::new()?;
            let core = fixture(&dir, &relay)?;
            if shared {
                core.start_shared_connect_with_tools(
                    "owner",
                    "123456789",
                    "123456".into(),
                    false,
                    BTreeSet::new(),
                )
                .await?;
            } else {
                core.start_connect_with_tools(
                    "owner",
                    "123456789",
                    "123456".into(),
                    false,
                    BTreeSet::new(),
                )
                .await?;
            }
            tokio::time::timeout(Duration::from_secs(3), entered.notified()).await?;
            core.revoke_active_session("owner", "numeric_lookup_stop")?;
            until(|| (!core.has_pending_cleanup()).then_some(())).await?;
            release.notify_waiters();
            assert!(core.get_app_state("owner")?.pending_fingerprint.is_none());
            assert_eq!(claims.load(Ordering::SeqCst), 0);
        }
        server.abort();
        Ok(())
    }
    fn poison<T: Send>(lock: &StateCell<T>) {
        std::thread::scope(|scope| {
            assert!(scope
                .spawn(|| {
                    if let Ok(_guard) = lock.lock() {
                        // Unwind with the guard held without invoking the process-wide panic hook.
                        std::panic::resume_unwind(Box::new("test-only poison injection"));
                    }
                })
                .join()
                .is_err());
        });
    }

    #[tokio::test]
    async fn snapshot_reports_unknown_instead_of_empty_transfers() -> TestResult {
        let dir = TempDir::new()?;
        let core = fixture(&dir, "http://127.0.0.1:1")?;
        let previous = core.get_app_state_delta("owner", None, None)?;
        poison(&core.transfers);
        assert_eq!(
            core.get_app_state("owner")
                .err()
                .ok_or("false empty snapshot")?
                .code(),
            ErrorCode::StateUnknown
        );
        assert_eq!(
            core.get_app_state_delta("owner", Some(previous.epoch), Some(previous.revision))
                .err()
                .ok_or("false cached delta")?
                .code(),
            ErrorCode::StateUnknown
        );
        Ok(())
    }

    #[tokio::test]
    async fn host_code_status_distinguishes_saved_from_listening_without_revealing() -> TestResult {
        let dir = TempDir::new()?;
        let core = fixture(&dir, "http://127.0.0.1:1")?;
        let initial = core.host_code("owner", HostCodeAction::Status).await?;
        assert!(!initial.has_code && !initial.enabled && !initial.listening);
        assert!(initial.code.is_none());
        assert!(core
            .host_code("owner", HostCodeAction::Reveal)
            .await
            .is_err());
        // Rotate creates a saved code when stopped, without opening a connection.
        let created = core.host_code("owner", HostCodeAction::Rotate).await?;
        assert!(created.has_code && !created.enabled && !created.listening);
        let saved = created.code.ok_or("missing created code")?;
        let status = core.host_code("owner", HostCodeAction::Status).await?;
        assert!(status.has_code && !status.listening);
        // A saved code without an actual alias is not a receiving route.
        let snapshot = core.get_app_state("owner")?;
        assert!(!snapshot.host_invite_editable);
        assert_ne!(snapshot.host_long_available, Some(true));
        assert_eq!(snapshot.host_invite_expires_at, None);
        let mut old_wire = serde_json::to_value(&snapshot)?;
        assert!(old_wire.get("host_long_available").is_some());
        assert!(old_wire.get("host_invite_expires_at").is_some());
        if let Some(object) = old_wire.as_object_mut() {
            object.remove("host_long_available");
            object.remove("host_invite_expires_at");
        }
        let old_snapshot: AppStateDto = serde_json::from_value(old_wire)?;
        assert_eq!(old_snapshot.host_long_available, None);
        assert_eq!(old_snapshot.host_invite_expires_at, None);
        assert!(status.code.is_none());
        assert!(serde_json::to_value(&status)?.get("code").is_none());
        let revealed = core.host_code("owner", HostCodeAction::Reveal).await?;
        assert_eq!(revealed.code.as_deref(), Some(saved.as_str()));
        let stopped = core.host_code("owner", HostCodeAction::Stop).await?;
        assert!(stopped.has_code && !stopped.enabled && !stopped.listening);
        assert!(stopped.code.is_none());
        let forgotten = core.host_code("owner", HostCodeAction::Forget).await?;
        assert!(!forgotten.has_code && forgotten.code.is_none());
        assert!(core
            .host_code("owner", HostCodeAction::Reveal)
            .await
            .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn manual_turn_credentials_are_local_vault_only_and_clearable() -> TestResult {
        let dir = TempDir::new()?;
        let core = fixture(&dir, "http://127.0.0.1:9443")?;
        assert!(core
            .update_turn_endpoint(
                "other",
                "1.2.3.4:3478".into(),
                "user".into(),
                "synthetic-test-pass".into()
            )
            .await
            .is_err());
        assert!(core
            .update_turn_endpoint(
                "owner",
                "127.0.0.1:3478".into(),
                "user".into(),
                "synthetic-test-pass".into()
            )
            .await
            .is_err());
        assert_eq!(
            core.update_turn_endpoint(
                "owner",
                "1.2.3.4:3478".into(),
                "test-user".into(),
                "synthetic-test-pass".into()
            )
            .await?,
            "turn:1.2.3.4:3478?transport=udp"
        );
        let cfg = core.current_config()?;
        assert!(
            core.load_turn_config(&cfg).await?.is_none(),
            "non-P2P must not load TURN credentials"
        );
        core.update_network_policy("owner", NetworkPolicy::P2pDirect)?;
        let loaded = core
            .load_turn_config(&core.current_config()?)
            .await?
            .ok_or("missing saved credentials")?;
        assert_eq!(loaded.endpoint().to_string(), "1.2.3.4:3478");
        assert!(!format!("{loaded:?}").contains("synthetic-test-pass"));
        // The full owner URI is accepted, stored without DNS resolution or credentials in preferences,
        // and the original numeric account naming remains compatible.
        assert_eq!(
            core.update_turn_endpoint(
                "owner",
                "turn:example.com:3478?transport=udp".into(),
                "test-user".into(),
                "synthetic-test-pass".into()
            )
            .await?,
            "turn:example.com:3478?transport=udp"
        );
        let named = core
            .load_turn_config(&core.current_config()?)
            .await?
            .ok_or("missing domain credentials")?;
        assert!(named.endpoint().is_hostname());
        assert_eq!(
            named.endpoint().uri(),
            "turn:example.com:3478?transport=udp"
        );
        assert!(!std::fs::read_to_string(dir.path().join(CONFIG_FILE_NAME))?
            .contains("synthetic-test-pass"));
        assert!(
            !serde_json::to_string(&core.get_app_state("owner")?)?.contains("synthetic-test-pass")
        );
        assert_eq!(
            core.update_turn_endpoint("owner", "".into(), "".into(), "".into())
                .await?,
            ""
        );
        assert!(core
            .load_turn_config(&core.current_config()?)
            .await?
            .is_none());
        Ok(())
    }

    #[tokio::test]
    async fn bookmark_numeric_address_remap_is_rejected_before_connection() -> TestResult {
        use axum::{routing::post, Json, Router};
        let original = DeviceId::new();
        let mapping = Arc::new(Mutex::new(original));
        let route_mapping = mapping.clone();
        let app = Router::new().route(
            "/v1/devices/resolve-address",
            post(move || {
                let result = route_mapping.lock().map(|id| *id).ok();
                async move { Json(serde_json::json!({"device_id":result})) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let relay_url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = TempDir::new()?;
        let core = fixture(&dir, &relay_url)?;
        let record = core
            .save_favorite(
                "owner",
                super::super::favorites::FavoriteInput {
                    id: None,
                    address: Some("123456789".into()),
                    label: None,
                    code: None,
                    session_id: None,
                    expected_recent_fingerprint: None,
                },
            )
            .await?;
        assert_eq!(record.device_id, Some(original));
        *mapping.lock().map_err(|_| "fixture resolver poisoned")? = DeviceId::new();
        let error = core
            .connect_favorite(
                "owner",
                record.id.clone(),
                Some("001234".into()),
                false,
                BTreeSet::new(),
            )
            .await
            .err()
            .ok_or("remapped ID was accepted")?;
        assert_eq!(error.code(), ErrorCode::IdentityChanged);
        assert!(!core.get_app_state("owner")?.busy);
        core.remove_favorite("owner", record.id).await?;
        server.abort();
        Ok(())
    }
}
