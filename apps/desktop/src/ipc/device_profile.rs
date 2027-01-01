//! Owner-managed labels, favorites and remembered incoming devices. None grant remote access.
use super::*;
use agentlink_session_core::DeviceDirectoryRow;
use std::time::{Duration as StdDuration, Instant};
type FavoriteCheck = (Vec<String>, BTreeSet<DeviceId>, bool, Instant);
#[derive(Default)]
pub(super) struct FavoriteCache(Option<FavoriteCheck>);

#[derive(Serialize)]
pub struct DesktopDeviceDirectory {
    pub devices: Vec<DesktopDirectoryRow>,
    pub manager_running: bool,
    pub trusted_controllers: Vec<DeviceDirectoryRow>,
    pub favorites_unavailable: bool,
}
#[derive(Serialize)]
pub struct DesktopDirectoryRow {
    #[serde(flatten)]
    pub device: DeviceDirectoryRow,
    pub favorite: bool,
}
impl DesktopAppCore {
    pub fn update_device_name(&self, caller: &str, value: &str) -> Result<String, DomainError> {
        self.guard.verify_caller(caller)?;
        let alias = agentlink_domain::device_name(value)?;
        let mut cfg = self.config.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "暂时无法保存设备名，请稍后重试。")
        })?;
        if cfg.alias != alias {
            let mut next = cfg.clone();
            next.alias = alias.clone();
            save_config_atomic(&self.data_dir, &next)?;
            *cfg = next;
        }
        Ok(alias)
    }
    pub fn remember_controller(&self, caller: &str, session: SessionId) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let mut state = self
            .active_session
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "无法读取当前会话。"))?;
        let live = state
            .as_mut()
            .filter(|s| {
                s.role == "host"
                    && s.state == SessionState::Active
                    && s.expires_at > Utc::now()
                    && s.session_id == session
            })
            .ok_or_else(|| {
                DomainError::new(ErrorCode::SessionExpired, "本次协助已结束，无法保存设备。")
            })?;
        let key = live
            .host_peer_key
            .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "尚未核验这台设备。"))?;
        self.incoming_peers
            .remember(live.peer_device_id, key, &live.peer_alias)?;
        live.known_peer = true;
        Ok(())
    }
    pub fn forget_controller(&self, caller: &str, device: DeviceId) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        // Never change a pin while that identity is being reviewed or used.
        let pending = self
            .pending_approval
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "无法读取待批准的连接。"))?;
        let active = self
            .active_session
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "无法读取当前会话。"))?;
        if pending
            .as_ref()
            .is_some_and(|p| p.dto.peer_device_id == device)
            || active
                .as_ref()
                .is_some_and(|s| s.role == "host" && s.peer_device_id == device)
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "请先结束与这台设备的协助，再移除其身份。",
            ));
        }
        self.incoming_peers.forget(device)
    }
    pub(super) fn invalidate_favorites(&self) {
        if let Ok(mut cache) = self.favorite_cache.lock() {
            cache.0 = None;
        }
    }
    pub async fn desktop_device_directory(
        &self,
        caller: &str,
    ) -> Result<DesktopDeviceDirectory, DomainError> {
        self.guard.verify_caller(caller)?;
        let _operation = self.remembered_change.lock().await;
        let directory = self.shared_daemon.devices().await?;
        let relay = self.current_config()?.relay_url;
        let keys: std::collections::BTreeMap<_, _> = directory
            .devices
            .iter()
            .filter(|r| r.bound)
            .map(|r| {
                (
                    SqliteCredentialStore::account_for_rendezvous(
                        self.identity.device_id,
                        &relay,
                        Some((r.device_id, &r.fingerprint)),
                    ),
                    r.device_id,
                )
            })
            .collect();
        let signature: Vec<_> = keys.keys().cloned().collect();
        let previous = self.favorite_cache.lock().ok().and_then(|c| {
            c.0.as_ref()
                .filter(|(s, _, _, since)| {
                    *s == signature && since.elapsed() < StdDuration::from_secs(30)
                })
                .map(|(_, ids, err, _)| (ids.clone(), *err))
        });
        let (favorites, unavailable) = match previous {
            Some(cached) => cached,
            None => {
                // One bounded, local, noninteractive vault pass, not a per-row WebView secret lookup.
                let result = if keys.is_empty() {
                    (BTreeSet::new(), false)
                } else {
                    self.vault(move |store| {
                        let mut found = BTreeSet::new();
                        let mut failed = false;
                        for (account, id) in keys {
                            match store.load_secret(&account) {
                                Ok(Some(s))
                                    if agentlink_protocol::rendezvous::normalize(s.expose())
                                        .is_some() =>
                                {
                                    found.insert(id);
                                }
                                Err(_) => failed = true,
                                _ => {}
                            }
                        }
                        Ok((found, failed))
                    })
                    .await
                    .unwrap_or((BTreeSet::new(), true))
                };
                if let Ok(mut c) = self.favorite_cache.lock() {
                    c.0 = Some((signature, result.0.clone(), result.1, Instant::now()));
                }
                result
            }
        };
        Ok(DesktopDeviceDirectory {
            manager_running: directory.manager_running,
            devices: directory
                .devices
                .into_iter()
                .map(|device| DesktopDirectoryRow {
                    favorite: device.bound && favorites.contains(&device.device_id),
                    device,
                })
                .collect(),
            trusted_controllers: self.incoming_peers.list()?,
            favorites_unavailable: unavailable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn name_change_persists_without_changing_identity_or_grant(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = agentlink_identity::MemoryCredentialStore::new();
        let create = || {
            DesktopAppCore::with_store_and_dir(
                SameUserIpcGuard::with_owner("fixture"),
                dir.path().into(),
                &store,
            )
        };
        let app = create()?;
        let id = app.identity.device_id;
        let first = app.get_app_state_delta("fixture", None, None)?;
        assert!(app.update_device_name("other", "fake").is_err());
        for invalid in ["", "  ", "a\nb", "a\u{202e}b", &"台".repeat(41)] {
            assert!(app.update_device_name("fixture", invalid).is_err());
        }
        assert_eq!(
            app.update_device_name("fixture", "  联想工作站  ")?,
            "联想工作站"
        );
        let changed =
            app.get_app_state_delta("fixture", Some(first.epoch), Some(first.revision))?;
        assert_eq!(changed.changes["local_device_name"], "联想工作站");
        assert!(!changed.changes.contains_key("local_fingerprint"));
        assert!(!changed.changes.contains_key("device_id"));
        drop(app);
        let open = create()?;
        assert_eq!(open.identity.device_id, id);
        assert_eq!(
            open.get_app_state("fixture")?.local_device_name,
            "联想工作站"
        );
        assert!(open.get_app_state("fixture")?.active_session.is_none());
        Ok(())
    }
}
