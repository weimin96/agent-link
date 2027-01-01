//! Desktop snapshots and selected-field deltas.
use super::*;

// The desktop's non-secret receiving projection describes the *registered
// route*, not the existence of a saved credential or transport health.
struct InviteObservation {
    available: bool,
    short: Option<bool>,
    long: Option<bool>,
    expires_at: Option<DateTime<Utc>>,
}
fn observe_invite(
    view: Option<&host_invites::InviteView>,
    now: DateTime<Utc>,
    long_registered: bool,
) -> InviteObservation {
    let available = view.is_some_and(|view| view.available(now));
    InviteObservation {
        available,
        short: view.map(|view| available && view.short.load(Ordering::Acquire)),
        long: view.map(|_| available && long_registered),
        expires_at: view.map(|view| view.expires_at),
    }
}

impl DesktopAppCore {
    pub fn get_app_state(&self, caller_user: &str) -> Result<AppStateDto, DomainError> {
        self.get_app_state_internal(caller_user, true, true)
    }

    /// Compact deltas intentionally exclude all log bytes. The selected log
    /// window is read via its own cursor, independently of approval polling.
    pub fn get_app_state_delta(
        &self,
        caller_user: &str,
        epoch: Option<Uuid>,
        since: Option<u64>,
    ) -> Result<crate::state_delta::AppStateDelta, DomainError> {
        self.guard.verify_caller(caller_user)?;
        // Serial journal updates ensure old snapshots cannot receive a newer revision.
        let mut journal = self.state_journal.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "desktop state journal unavailable")
        })?;
        let state = self.get_app_state_internal(caller_user, false, false)?;
        let mut fields = serde_json::to_value(state)
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "desktop state encoding failed")
            })?
            .as_object()
            .cloned()
            .ok_or_else(|| {
                DomainError::new(ErrorCode::InternalError, "desktop state not an object")
            })?;
        fields.remove("audit_events");
        if let Some((cursor, audit)) = self.audit.delta_snapshot(journal.audit_cursor)? {
            fields.insert(
                "audit_events".to_owned(),
                serde_json::to_value(audit).map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "audit encoding failed")
                })?,
            );
            journal.audit_cursor = Some(cursor);
        }
        journal.update(fields, epoch, since)
    }

    /// Cached log observer: only locally retained data from the explicitly
    /// selected task/session, never a remote read or implicit new grant.
    fn get_app_state_internal(
        &self,
        caller_user: &str,
        include_logs: bool,
        include_audit: bool,
    ) -> Result<AppStateDto, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let closed = self
            .active_controller
            .current_single()?
            .is_some_and(|c| c.is_closed());
        if closed {
            self.revoke_active_session(caller_user, "session_expired_or_closed")?;
        }
        let cfg = self.current_config()?;
        let relay_status =
            self.relay_status.lock().map(|g| g.clone()).map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "relay state unavailable")
            })?;
        let mut active_session = self
            .active_session
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "session state unavailable"))?
            .clone();
        if let Some(session) = active_session.as_mut() {
            if session
                .command_policy_expires_at
                .is_some_and(|end| Utc::now() >= end)
            {
                session.command_preauthorized = false;
            }
        }
        if let Some(session) = active_session.as_mut() {
            use agentlink_domain::readiness::{Admission, Availability, SessionReadiness};
            let readiness = if session.role == "controller" {
                let current = self.active_controller.current_single()?.filter(|active| {
                    active.session_id == session.session_id
                        && active.target_device_id == session.peer_device_id
                });
                session.rpc_queue = current.as_ref().map(|active| active.rpc_queue());
                if let Some(active) = current {
                    session.expires_at = active.live_until();
                    agentlink_session_core::daemon::SessionSummary::controller_readiness(&active)
                } else {
                    SessionReadiness::project(
                        Availability::Unavailable,
                        Admission::Unknown,
                        &session.capabilities,
                    )
                }
            } else if session.role == "host" {
                // This locally published gate value was copied under this exact session's lock.
                let state = if Utc::now() >= session.expires_at {
                    Availability::Expired
                } else {
                    session.state.into()
                };
                let pause = session.new_operations_paused || session.state == SessionState::Paused;
                SessionReadiness::project(state, pause.into(), &session.capabilities)
            } else {
                SessionReadiness::project(
                    Availability::Unavailable,
                    Admission::Unknown,
                    &session.capabilities,
                )
            };
            session.readiness = Some(readiness);
        }
        let pending_approval = self
            .pending_approval
            .lock()
            .map(|g| {
                g.as_ref()
                    .filter(|s| !s.tx.is_closed())
                    .map(|s| s.dto.clone())
            })
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "approval state unavailable"))?;
        let pending_fingerprint = self
            .pending_fingerprint
            .lock()
            .map(|g| {
                g.as_ref()
                    .filter(|s| !s.tx.is_closed())
                    .map(|s| s.dto.clone())
            })
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "fingerprint state unavailable")
            })?;
        let pending_pairing = self
            .pending_pairing
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "pairing state unavailable"))?
            .as_ref()
            .filter(|pending| pending.expires_at > Utc::now())
            .cloned();
        let tasks = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "task state unavailable"))?
            .iter()
            .map(|task| {
                if include_logs {
                    task.clone()
                } else {
                    task.metadata()
                }
            })
            .collect();
        let audit_events = if include_audit {
            self.audit.redacted_snapshot()?.into_iter().rev().collect()
        } else {
            Vec::new()
        };
        let invite_view = self.live_invite.observe();
        let invite = observe_invite(
            invite_view.as_deref(),
            Utc::now(),
            cfg.long_invite_device == Some(self.identity.device_id)
                && self.remembered_listening.load(Ordering::Acquire),
        );
        Ok(AppStateDto {
            device_id: self.identity.device_id,
            local_device_name: cfg.alias,
            local_fingerprint: self.identity.fingerprint(),
            network_policy: cfg.network_policy,
            relay_url: cfg.relay_url,
            stun_endpoint: cfg.stun_endpoint,
            turn_endpoint: cfg.turn_endpoint,
            relay_status,
            host_short_available: invite.short,
            host_long_available: invite.long,
            host_invite_expires_at: invite.expires_at,
            host_invite_editable: active_session.is_none()
                && pending_approval.is_none()
                && pending_pairing.is_none()
                && invite.available,
            active_session,
            preferred_shared_session: *self.preferred_shared_session.lock().map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "shared selection unavailable")
            })?,
            shared_connect_pending: self
                .shared_connect_attempt
                .lock()
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "shared connection state unavailable",
                    )
                })?
                .is_some(),
            pending_approval,
            pending_fingerprint,
            pending_pairing,
            tasks,
            transfers: self
                .transfers
                .lock()
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "transfer state unavailable")
                })?
                .clone(),
            resources: cfg.resources,
            pending_operation: self
                .pending_operation
                .lock()
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "operation approval state unavailable",
                    )
                })?
                .as_ref()
                .and_then(|p| {
                    if p.tx.is_closed() {
                        None
                    } else {
                        Some(p.dto.clone())
                    }
                }),
            busy: self
                .host_revoke_tx
                .lock()
                .map(|g| g.is_some())
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "connection state unavailable")
                })?,
            connection_error: self
                .connection_error
                .lock()
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "connection error state unavailable",
                    )
                })?
                .clone(),
            audit_events,
        })
    }
}

#[cfg(test)]
mod invite_projection_tests {
    use super::*;

    #[test]
    fn projects_only_registered_unspent_unexpired_routes() {
        let now = Utc::now();
        let (stop, receiver) = watch::channel(false);
        let mut view = host_invites::InviteView {
            expires_at: now + chrono::Duration::seconds(20),
            short: AtomicBool::new(false),
            used: Arc::new(AtomicBool::new(false)),
            stop: receiver,
        };
        let no_route = observe_invite(None, now, true);
        assert!(!no_route.available);
        assert_eq!(no_route.short, None);
        assert_eq!(no_route.long, None);
        assert_eq!(no_route.expires_at, None);
        let saved_only = observe_invite(Some(&view), now, false);
        assert_eq!(saved_only.long, Some(false));
        assert_eq!(saved_only.short, Some(false));
        let listening = observe_invite(Some(&view), now, true);
        assert!(listening.available);
        assert_eq!(listening.long, Some(true));
        assert_eq!(listening.expires_at, Some(view.expires_at));
        view.short.store(true, Ordering::Release);
        assert_eq!(observe_invite(Some(&view), now, false).short, Some(true));
        view.used.store(true, Ordering::Release);
        let spent = observe_invite(Some(&view), now, true);
        assert_eq!(
            (spent.available, spent.short, spent.long),
            (false, Some(false), Some(false))
        );
        view.used.store(false, Ordering::Release);
        view.expires_at = now;
        let expired = observe_invite(Some(&view), now, true);
        assert_eq!(
            (expired.available, expired.short, expired.long),
            (false, Some(false), Some(false))
        );
        view.expires_at = now + chrono::Duration::seconds(20);
        stop.send(true).expect("invite stop");
        let stopped = observe_invite(Some(&view), now, true);
        assert_eq!(
            (stopped.available, stopped.short, stopped.long),
            (false, Some(false), Some(false))
        );
    }
}
