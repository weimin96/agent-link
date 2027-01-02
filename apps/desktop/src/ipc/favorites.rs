//! Local connection bookmarks. A bookmark never creates an identity pin or a
//! remote grant. All remembered codes remain in the existing encrypted vault.
use super::*;
use agentlink_domain::Redacted;
use agentlink_protocol::rendezvous;
use agentlink_session_core::DeviceDirectoryRow;

const MAX_FAVORITES: usize = 128;

#[derive(Serialize, Deserialize, Clone)]
struct SavedFavorite {
    id: String,
    address: String,
    device_id: Option<DeviceId>,
    label: Option<String>,
    fingerprint: Option<String>,
    code: Option<String>,
}

#[derive(Serialize)]
pub struct FavoriteRow {
    pub id: String,
    pub address: String,
    pub device_id: Option<DeviceId>,
    pub label: Option<String>,
    pub has_code: bool,
    pub verified: bool,
    pub bound: bool,
    pub active_sessions: Vec<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_connected_at_ms: Option<u64>,
    /// Public authenticated fingerprint, only when the observed device book
    /// still matches the saved exact identity. Never a durable identity grant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_fingerprint: Option<String>,
}

#[derive(Deserialize)]
pub struct FavoriteInput {
    pub id: Option<String>,
    pub address: Option<String>,
    pub label: Option<String>,
    pub code: Option<String>,
    pub session_id: Option<SessionId>,
    /// Optional fence for an explicit bookmark of an observed successful
    /// recent device. This is not an identity pin or authorization.
    #[serde(default)]
    pub expected_recent_fingerprint: Option<String>,
}

pub(super) struct FavoriteSessionCode {
    pub session: SessionId,
    pub device: DeviceId,
    pub relay: String,
    pub address: Option<u32>,
    pub code: Option<Redacted<String>>,
}

fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "本机收藏资料无法核实，请重试。")
}
fn identity_changed() -> DomainError {
    DomainError::new(
        ErrorCode::IdentityChanged,
        "收藏设备身份已改变，请核对设备。",
    )
}
fn account(device: DeviceId, relay: &str) -> String {
    format!(
        "{}/favorites-v1",
        SqliteCredentialStore::account_for_rendezvous(device, relay, None)
    )
}
fn normalized_address(input: &str) -> Result<(String, Option<DeviceId>), DomainError> {
    let input = input.trim();
    if let Some(number) = agentlink_transport::relay_client::numeric_device_address(input) {
        return Ok((number.to_string(), None));
    }
    let device = DeviceId::parse(input)?;
    if device.to_string() != input.to_ascii_lowercase() {
        return Err(DomainError::invalid_argument(
            "请输入 9 位设备 ID 或完整 UUID",
        ));
    }
    Ok((device.to_string(), Some(device)))
}
fn validated_code(value: Option<String>) -> Result<Option<String>, DomainError> {
    value
        .map(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Ok(String::new())
            } else {
                rendezvous::normalize(trimmed)
                    .ok_or_else(|| DomainError::invalid_argument("收藏只能保存长期协助码"))
            }
        })
        .transpose()
}
fn label(value: Option<String>) -> Result<Option<String>, DomainError> {
    value
        .filter(|s| !s.trim().is_empty())
        .map(|s| agentlink_domain::device_name(&s))
        .transpose()
}
fn read(
    store: &dyn remembered::SavedStore,
    account: &str,
) -> Result<Vec<SavedFavorite>, DomainError> {
    let Some(raw) = store.load_secret(account)? else {
        return Ok(vec![]);
    };
    let rows: Vec<SavedFavorite> = serde_json::from_str(raw.expose()).map_err(|_| unavailable())?;
    let mut ids = BTreeSet::new();
    if rows.len() > MAX_FAVORITES
        || rows.iter().any(|row| {
            !ids.insert(&row.id)
                || row.id.len() > 64
                || normalized_address(&row.address).is_err()
                || row
                    .code
                    .as_deref()
                    .is_some_and(|s| rendezvous::normalize(s).as_deref() != Some(s))
                || row
                    .label
                    .as_ref()
                    .is_some_and(|s| agentlink_domain::device_name(s).is_err())
                || normalized_address(&row.address)
                    .is_ok_and(|(_, uuid)| uuid.is_some() && uuid != row.device_id)
        })
    {
        return Err(unavailable());
    }
    Ok(rows)
}
fn write(
    store: &dyn remembered::SavedStore,
    account: &str,
    rows: &[SavedFavorite],
) -> Result<(), DomainError> {
    if rows.len() > MAX_FAVORITES {
        return Err(DomainError::new(
            ErrorCode::RequestConflict,
            "收藏数量已达到上限",
        ));
    }
    if rows.is_empty() {
        return store.forget_secret(account);
    }
    let encoded = serde_json::to_string(rows).map_err(|_| unavailable())?;
    store.save_secret(account, &encoded)
}
fn legacy_id(device: DeviceId) -> String {
    format!("legacy:{device}")
}
fn legacy_secret(
    store: &dyn remembered::SavedStore,
    local: DeviceId,
    relay: &str,
    row: &DeviceDirectoryRow,
) -> Result<Option<String>, DomainError> {
    if !row.bound {
        return Ok(None);
    }
    let account = SqliteCredentialStore::account_for_rendezvous(
        local,
        relay,
        Some((row.device_id, &row.fingerprint)),
    );
    Ok(store
        .load_secret(&account)?
        .and_then(|s| rendezvous::normalize(s.expose())))
}
fn legacy_record(
    store: &dyn remembered::SavedStore,
    local: DeviceId,
    relay: &str,
    row: &DeviceDirectoryRow,
) -> Result<Option<SavedFavorite>, DomainError> {
    Ok(
        legacy_secret(store, local, relay, row)?.map(|code| SavedFavorite {
            id: legacy_id(row.device_id),
            address: row.device_id.to_string(),
            device_id: Some(row.device_id),
            label: row.label.clone(),
            fingerprint: Some(row.fingerprint.clone()),
            code: Some(code),
        }),
    )
}
fn verified_recent_fingerprint(
    devices: &[DeviceDirectoryRow],
    id: DeviceId,
    expected: &str,
) -> Result<String, DomainError> {
    devices
        .iter()
        .find(|row| {
            row.device_id == id
                && row.fingerprint == expected
                && row.last_connected_at_ms.is_some_and(|value| value > 0)
        })
        .map(|row| row.fingerprint.clone())
        .ok_or_else(identity_changed)
}
fn public(
    record: &SavedFavorite,
    devices: &[DeviceDirectoryRow],
    manager_running: bool,
) -> FavoriteRow {
    let actual = record
        .device_id
        .and_then(|id| devices.iter().find(|r| r.device_id == id));
    let verified = actual.map_or(record.fingerprint.is_some(), |r| {
        record
            .fingerprint
            .as_ref()
            .is_none_or(|pin| pin == &r.fingerprint)
    });
    let exact = actual.filter(|row| record.fingerprint.as_ref() == Some(&row.fingerprint));
    FavoriteRow {
        id: record.id.clone(),
        address: record.address.clone(),
        device_id: record.device_id,
        label: record.label.clone().or_else(|| {
            actual
                .filter(|_| verified)
                .and_then(|r| r.label.clone().or_else(|| r.remote_alias.clone()))
        }),
        has_code: record.code.is_some(),
        verified,
        bound: verified && actual.is_some_and(|r| r.bound),
        last_connected_at_ms: actual
            .filter(|_| verified)
            .and_then(|r| r.last_connected_at_ms),
        verified_fingerprint: exact.map(|r| r.fingerprint.clone()),
        active_sessions: actual
            .filter(|_| verified && manager_running)
            .map(|r| r.active_sessions.clone())
            .unwrap_or_default(),
    }
}
impl DesktopAppCore {
    async fn current_favorite_directory(&self) -> (Vec<DeviceDirectoryRow>, bool) {
        self.shared_daemon
            .devices()
            .await
            .map(|d| (d.devices, d.manager_running))
            .unwrap_or_default()
    }
    pub async fn list_favorites(&self, caller: &str) -> Result<Vec<FavoriteRow>, DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let (devices, running) = self.current_favorite_directory().await;
        // Retire unused session material once the native directory confirms
        // that the exact session is no longer active.
        if running {
            if let Ok(mut slot) = self.favorite_session_code.lock() {
                if slot.as_ref().is_some_and(|saved| {
                    !devices.iter().any(|row| {
                        row.device_id == saved.device
                            && row.active_sessions.contains(&saved.session)
                    })
                }) {
                    *slot = None;
                }
            }
        }
        let relay = self.current_config()?.relay_url;
        let local = self.identity.device_id;
        let index = account(local, &relay);
        self.vault(move |store| {
            let mut rows = read(store, &index)?;
            for device in &devices {
                if !rows.iter().any(|r| r.device_id == Some(device.device_id)) {
                    if let Some(record) = legacy_record(store, local, &relay, device)? {
                        rows.push(record);
                    }
                }
            }
            Ok(rows.iter().map(|r| public(r, &devices, running)).collect())
        })
        .await
    }

    /// Explicit, local desktop-only reveal of one exact bookmark. The list,
    /// shared daemon and remote APIs never carry the saved credential.
    pub async fn reveal_favorite_code(
        &self,
        caller: &str,
        id: String,
        address: String,
        device_id: Option<DeviceId>,
    ) -> Result<String, DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let relay = self.current_config()?.relay_url;
        let local = self.identity.device_id;
        let (devices, _) = self.current_favorite_directory().await;
        let index = account(local, &relay);
        let scope = relay.clone();
        let code = self
            .vault(move |store| {
                let rows = read(store, &index)?;
                let record = if let Some(record) = rows.into_iter().find(|r| r.id == id) {
                    Some(record)
                } else if let Some(row) = devices.iter().find(|r| legacy_id(r.device_id) == id) {
                    legacy_record(store, local, &scope, row)?
                } else {
                    None
                };
                let record = record.ok_or_else(unavailable)?;
                if record.address != address || record.device_id != device_id {
                    return Err(identity_changed());
                }
                record
                    .code
                    .ok_or_else(|| DomainError::new(ErrorCode::RequestConflict, "未保存协助码"))
            })
            .await?;
        if self.current_config()?.relay_url != relay {
            return Err(unavailable());
        }
        Ok(code)
    }

    pub async fn save_favorite(
        &self,
        caller: &str,
        input: FavoriteInput,
    ) -> Result<FavoriteRow, DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let cfg = self.current_config()?;
        let local = self.identity.device_id;
        let relay = cfg.relay_url;
        if input.id.is_some() && input.address.is_some() {
            return Err(DomainError::invalid_argument("收藏记录的设备 ID 不可更改"));
        }
        let recent_expectation = input.expected_recent_fingerprint;
        if recent_expectation.is_some()
            && (input.id.is_some()
                || input.session_id.is_some()
                || input.code.is_some()
                || input
                    .address
                    .as_deref()
                    .and_then(|value| normalized_address(value).ok())
                    .and_then(|(_, id)| id)
                    .is_none())
        {
            return Err(DomainError::invalid_argument(
                "最近设备收藏只能保存已确认的设备 ID",
            ));
        }
        let mut name = label(input.label)?;
        let replace_legacy_code = input.code.is_some();
        let mut code = validated_code(input.code)?;
        let mut fingerprint = None;
        let (address, mut device_id) = if let Some(session) = input.session_id {
            if input.id.is_some() || input.address.is_some() {
                return Err(DomainError::invalid_argument("当前连接收藏参数冲突"));
            }
            // Receiving-side sessions have a native verified static key but
            // never carry a partner's reusable assistance code.
            let incoming = self
                .active_session
                .lock()
                .map_err(|_| unavailable())?
                .as_ref()
                .filter(|s| {
                    s.session_id == session
                        && s.role == "host"
                        && matches!(s.state, SessionState::Active | SessionState::Paused)
                        && s.expires_at > Utc::now()
                })
                .cloned();
            if let Some(observed) = incoming {
                let key = observed.host_peer_key.ok_or_else(unavailable)?;
                if name.is_none() {
                    name = agentlink_domain::device_name(&observed.peer_alias).ok();
                }
                fingerprint = Some(agentlink_identity::public_key_fingerprint(&key));
                (
                    observed
                        .peer_public_address
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| observed.peer_device_id.to_string()),
                    Some(observed.peer_device_id),
                )
            } else {
                let observed = self.shared_daemon.session(session).await?;
                if observed.session_id != session
                    || !observed.readiness.as_ref().is_some_and(|r| {
                        matches!(r.state, agentlink_domain::readiness::Availability::Active)
                    })
                {
                    return Err(DomainError::new(
                        ErrorCode::SessionExpired,
                        "当前协助未连接",
                    ));
                }
                let transient = self
                    .favorite_session_code
                    .lock()
                    .map_err(|_| unavailable())?;
                let matching = transient.as_ref().filter(|s| {
                    s.session == session
                        && s.device == observed.target_device_id
                        && s.relay == relay
                });
                if code.is_none() {
                    code = matching.and_then(|s| s.code.as_ref().map(|v| v.expose().clone()));
                }
                if name.is_none() {
                    name = observed
                        .target_alias
                        .as_deref()
                        .and_then(|s| agentlink_domain::device_name(s).ok());
                }
                fingerprint = Some(observed.target_fingerprint);
                (
                    matching
                        .and_then(|s| s.address)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| observed.target_device_id.to_string()),
                    Some(observed.target_device_id),
                )
            }
        } else if let Some(input_address) = input.address.as_deref() {
            normalized_address(input_address)?
        } else if input.id.is_some() {
            // Update never switches the stored identity.
            (String::new(), None)
        } else {
            return Err(DomainError::invalid_argument("请输入设备 ID"));
        };
        if !address.is_empty()
            && device_id.is_none()
            && cfg.network_policy != NetworkPolicy::Offline
        {
            // A failed lookup leaves a clear unresolved bookmark: no identity
            // or authorization is inferred from the supplied numeric address.
            if let Ok(client) = agentlink_transport::RelayHttpClient::new(&relay) {
                if let Ok(Ok(id)) = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    client.resolve_device_address(&address),
                )
                .await
                {
                    device_id = Some(id);
                }
            }
        }
        if device_id == Some(local) {
            return Err(DomainError::invalid_argument("不能收藏本机"));
        }
        let (devices, running) = self.current_favorite_directory().await;
        if let Some(expected) = recent_expectation.as_deref() {
            let id = device_id.ok_or_else(identity_changed)?;
            fingerprint = Some(verified_recent_fingerprint(&devices, id, expected)?);
        }
        if self.current_config()?.relay_url != relay {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继配置已改变，请重试",
            ));
        }
        let index = account(local, &relay);
        let user_id = input.id;
        let current = input.session_id.is_some() || recent_expectation.is_some();
        self.vault(move |store| {
            let mut rows = read(store, &index)?;
            let locate = rows.iter().position(|r| {
                user_id.as_ref().is_some_and(|id| id == &r.id)
                    || (!address.is_empty()
                        && (r.address == address
                            || device_id.is_some() && r.device_id == device_id))
            });
            let mut record = if let Some(i) = locate {
                let old = rows.remove(i);
                if device_id.is_some() && old.device_id.is_some() && device_id != old.device_id {
                    return Err(identity_changed());
                }
                old
            } else if let Some(legacy) = devices.iter().find(|r| {
                user_id
                    .as_ref()
                    .is_some_and(|id| id == &legacy_id(r.device_id))
                    || device_id == Some(r.device_id)
            }) {
                legacy_record(store, local, &relay, legacy)?.unwrap_or(SavedFavorite {
                    id: Uuid::new_v4().to_string(),
                    address: address.clone(),
                    device_id,
                    label: None,
                    fingerprint: None,
                    code: None,
                })
            } else {
                if user_id.is_some() {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "收藏记录已改变",
                    ));
                }
                SavedFavorite {
                    id: Uuid::new_v4().to_string(),
                    address: address.clone(),
                    device_id,
                    label: None,
                    fingerprint: None,
                    code: None,
                }
            };
            if record.address.is_empty() {
                return Err(unavailable());
            }
            if let (Some(old), Some(new)) = (&record.fingerprint, &fingerprint) {
                if old != new {
                    return Err(identity_changed());
                }
            }
            if record.device_id.is_none() {
                record.device_id = device_id;
            }
            // Prefer an actual numeric mapping but never replace a distinct short ID.
            if agentlink_transport::relay_client::numeric_device_address(&address).is_some() {
                record.address = address;
            }
            if current {
                if record.label.is_none() {
                    record.label = name;
                }
                if record.code.is_none() {
                    record.code = code.filter(|s| !s.is_empty());
                }
            } else {
                record.label = name;
                if let Some(value) = code {
                    record.code = (!value.is_empty()).then_some(value);
                }
            }
            if fingerprint.is_some() {
                record.fingerprint = fingerprint;
            }
            let dto = public(&record, &devices, running);
            // A code replacement/clear applies to the exact old bound vault
            // account too; retaining an obsolete duplicate is not a clear.
            let legacy_key = replace_legacy_code
                .then(|| {
                    devices
                        .iter()
                        .find(|row| {
                            row.bound
                                && Some(row.device_id) == record.device_id
                                && record
                                    .fingerprint
                                    .as_ref()
                                    .is_none_or(|pin| pin == &row.fingerprint)
                        })
                        .map(|row| {
                            SqliteCredentialStore::account_for_rendezvous(
                                local,
                                &relay,
                                Some((row.device_id, &row.fingerprint)),
                            )
                        })
                })
                .flatten();
            rows.push(record);
            write(store, &index, &rows)?;
            if let Some(key) = legacy_key {
                store.forget_secret(&key)?;
            }
            Ok(dto)
        })
        .await
        .inspect(|_| self.invalidate_favorites())
    }

    pub async fn remove_favorite(&self, caller: &str, id: String) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let relay = self.current_config()?.relay_url;
        let local = self.identity.device_id;
        let (devices, _) = self.current_favorite_directory().await;
        let index = account(local, &relay);
        self.vault(move |store| {
            let mut rows = read(store, &index)?;
            let position = rows.iter().position(|r| r.id == id);
            let device = position.and_then(|i| rows[i].device_id).or_else(|| {
                devices
                    .iter()
                    .find(|row| legacy_id(row.device_id) == id)
                    .map(|r| r.device_id)
            });
            if let Some(record) = position.map(|i| &rows[i]) {
                if let (Some(device), Some(pin)) = (record.device_id, record.fingerprint.as_deref())
                {
                    let key = SqliteCredentialStore::account_for_rendezvous(
                        local,
                        &relay,
                        Some((device, pin)),
                    );
                    store.forget_secret(&key)?;
                }
            }
            if let Some(row) = devices.iter().find(|r| {
                Some(r.device_id) == device
                    && r.bound
                    && position
                        .and_then(|i| rows[i].fingerprint.as_deref())
                        .is_none_or(|pin| pin == r.fingerprint)
            }) {
                let key = SqliteCredentialStore::account_for_rendezvous(
                    local,
                    &relay,
                    Some((row.device_id, &row.fingerprint)),
                );
                store.forget_secret(&key)?;
            }
            if let Some(i) = position {
                rows.remove(i);
                write(store, &index, &rows)?;
            }
            Ok(())
        })
        .await?;
        self.invalidate_favorites();
        Ok(())
    }

    pub async fn connect_favorite(
        &self,
        caller: &str,
        id: String,
        override_code: Option<String>,
        full_terminal: bool,
        tools: BTreeSet<Capability>,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let cfg = self.current_config()?;
        ensure_network_allowed(cfg.network_policy)?;
        let relay = cfg.relay_url;
        let local = self.identity.device_id;
        let (devices, _) = self.current_favorite_directory().await;
        let index = account(local, &relay);
        let lookup_relay = relay.clone();
        let peers = devices.clone();
        let record = self
            .vault(move |store| {
                let rows = read(store, &index)?;
                if let Some(r) = rows.into_iter().find(|r| r.id == id) {
                    return Ok(r);
                }
                if let Some(row) = peers.iter().find(|r| legacy_id(r.device_id) == id) {
                    if let Some(r) = legacy_record(store, local, &lookup_relay, row)? {
                        return Ok(r);
                    }
                }
                Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "收藏记录不存在",
                ))
            })
            .await?;
        let resolved = agentlink_transport::RelayHttpClient::new(&relay)?
            .resolve_device_address(&record.address)
            .await?;
        if record.device_id.is_some_and(|i| i != resolved) || resolved == local {
            return Err(identity_changed());
        }
        let known = devices.iter().find(|r| r.device_id == resolved);
        if record
            .fingerprint
            .as_ref()
            .is_some_and(|pin| known.is_some_and(|row| &row.fingerprint != pin))
        {
            return Err(identity_changed());
        }
        let expected = record
            .fingerprint
            .or_else(|| known.map(|r| r.fingerprint.clone()))
            .map(|pin| (resolved, pin));
        // A bound row still requires the exact durable Noise key. A merely
        // observed fingerprint narrows the review but does not skip it.
        let bound = known.is_some_and(|r| r.bound);
        let code = override_code
            .filter(|s| !s.trim().is_empty())
            .or(record.code)
            .ok_or_else(|| DomainError::invalid_argument("请输入协助码"))?;
        // Pin the exact resolved logical UUID to a previously unresolved
        // bookmark before any connection is started, without recording trust.
        if record.device_id.is_none() {
            let index = account(local, &relay);
            let id = record.id;
            self.vault(move |store| {
                let mut rows = read(store, &index)?;
                let r = rows
                    .iter_mut()
                    .find(|r| r.id == id)
                    .ok_or_else(unavailable)?;
                if r.device_id.is_some_and(|d| d != resolved) {
                    return Err(identity_changed());
                }
                r.device_id = Some(resolved);
                write(store, &index, &rows)
            })
            .await?;
        }
        if self.current_config()?.relay_url != relay {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继配置已改变，请重试",
            ));
        }
        self.start_checked_connect_with_tools(
            caller,
            resolved,
            code,
            full_terminal,
            Some(super::shared_connect::ContactExpectation {
                relay,
                peer: expected,
                require_bound: bound,
                verified_address: agentlink_transport::relay_client::numeric_device_address(
                    &record.address,
                ),
            }),
            tools,
        )
        .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn last_successful_connection_is_only_projected_for_the_exact_favorite() {
        let id = DeviceId::new();
        let mut favorite = SavedFavorite {
            id: "fixture".into(),
            address: "123456789".into(),
            device_id: Some(id),
            label: None,
            fingerprint: Some("exact-pin".into()),
            code: None,
        };
        let observed = DeviceDirectoryRow {
            device_id: id,
            fingerprint: "exact-pin".into(),
            label: None,
            remote_alias: None,
            os: None,
            arch: None,
            last_seen_ms: 1_800_000_000_999,
            last_connected_at_ms: Some(1_800_000_000_123),
            bound: false,
            active_sessions: vec![],
        };
        let rows = [observed.clone()];
        assert!(verified_recent_fingerprint(&rows, id, "exact-pin")
            .is_ok_and(|fingerprint| fingerprint == "exact-pin"));
        assert!(verified_recent_fingerprint(&rows, id, "different-pin").is_err());
        // The timestamp persists even with the manager stopped, unlike active sessions.
        assert_eq!(
            public(&favorite, &rows, false).last_connected_at_ms,
            observed.last_connected_at_ms
        );
        assert_eq!(
            public(&favorite, &rows, false)
                .verified_fingerprint
                .as_deref(),
            Some("exact-pin")
        );
        favorite.fingerprint = Some("different-pin".into());
        let mismatched = public(&favorite, &rows, true);
        assert_eq!(mismatched.last_connected_at_ms, None);
        assert_eq!(mismatched.verified_fingerprint, None);
        favorite.device_id = None;
        assert_eq!(public(&favorite, &rows, true).last_connected_at_ms, None);
        favorite.device_id = Some(id);
        favorite.fingerprint = Some("exact-pin".into());
        let older_record = DeviceDirectoryRow {
            last_connected_at_ms: None,
            ..observed
        };
        assert!(
            verified_recent_fingerprint(std::slice::from_ref(&older_record), id, "exact-pin")
                .is_err()
        );
        assert_eq!(
            public(&favorite, &[older_record], true).last_connected_at_ms,
            None
        );
    }
    #[tokio::test]
    #[ignore = "requires explicit isolated HOME in a subprocess; never touch the owner's vault"]
    async fn encrypted_favorites_persist_across_core_restart(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let home = std::env::var("HOME")?;
        if std::env::var("AGENTLINK_TEST_FAVORITE_VAULT_HOME")
            .ok()
            .as_deref()
            != Some(home.as_str())
            || !Path::new(&home)
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("agentlink-fav-vault"))
        {
            return Err("set isolated test HOME only".into());
        }
        let dir = tempfile::tempdir()?;
        let identity = agentlink_identity::MemoryCredentialStore::new();
        let create = || -> Result<DesktopAppCore, DomainError> {
            let mut core = DesktopAppCore::with_store_and_dir(
                SameUserIpcGuard::with_owner("owner"),
                dir.path().to_owned(),
                &identity,
            )?;
            core.remembered_vault = Arc::new(SqliteCredentialStore::new(
                "agentlink-favorite-isolated-test",
            ));
            core.update_network_policy("owner", NetworkPolicy::Offline)?;
            Ok(core)
        };
        let core = create()?;
        let raw = "DB2-FavoriteTesting_123";
        let row = core
            .save_favorite(
                "owner",
                FavoriteInput {
                    id: None,
                    address: Some("123456789".into()),
                    label: Some("离线待核验".into()),
                    code: Some(raw.into()),
                    session_id: None,
                    expected_recent_fingerprint: None,
                },
            )
            .await?;
        assert!(row.device_id.is_none() && !row.verified && row.has_code);
        let path = agentlink_identity::local_paths::discover()?
            .credential_root
            .join("credentials.sqlite3");
        assert!(path.starts_with(Path::new(&home)));
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        let db = std::fs::read(path)?;
        assert!(!db.windows(raw.len()).any(|window| window == raw.as_bytes()));
        drop(core);
        let reopened = create()?;
        let rows = reopened.list_favorites("owner").await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, row.id);
        assert_eq!(rows[0].label.as_deref(), Some("离线待核验"));
        assert!(rows[0].device_id.is_none() && rows[0].has_code);
        assert!(
            reopened
                .reveal_favorite_code("owner", row.id.clone(), row.address.clone(), row.device_id)
                .await?
                == raw
        );
        assert!(reopened
            .reveal_favorite_code("other", row.id.clone(), row.address.clone(), row.device_id)
            .await
            .is_err());
        assert!(reopened
            .reveal_favorite_code("owner", row.id.clone(), "987654321".into(), row.device_id)
            .await
            .is_err());
        assert!(!serde_json::to_string(&rows[0])?.contains(raw));
        // Native contract behind the new dialog: omission retains the saved
        // credential; an explicit empty value clears it; a replacement persists.
        let update = |label: &str, code: Option<&str>| FavoriteInput {
            id: Some(row.id.clone()),
            address: None,
            label: Some(label.into()),
            code: code.map(str::to_owned),
            session_id: None,
            expected_recent_fingerprint: None,
        };
        let renamed = reopened
            .save_favorite("owner", update("改名保留", None))
            .await?;
        assert!(renamed.has_code);
        assert_eq!(renamed.label.as_deref(), Some("改名保留"));
        let cleared = reopened
            .save_favorite("owner", update("改名保留", Some("")))
            .await?;
        assert!(!cleared.has_code);
        let replacement = "DB2-ReplacementTesting_456";
        let replaced = reopened
            .save_favorite("owner", update("替换协助码", Some(replacement)))
            .await?;
        assert!(replaced.has_code);
        drop(reopened);
        let reopened = create()?;
        let rows = reopened.list_favorites("owner").await?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].has_code);
        assert_eq!(rows[0].label.as_deref(), Some("替换协助码"));
        let bytes = std::fs::read(
            agentlink_identity::local_paths::discover()?
                .credential_root
                .join("credentials.sqlite3"),
        )?;
        assert!(!bytes
            .windows(replacement.len())
            .any(|window| window == replacement.as_bytes()));
        reopened.remove_favorite("owner", row.id).await?;
        assert!(reopened.list_favorites("owner").await?.is_empty());
        Ok(())
    }
}
