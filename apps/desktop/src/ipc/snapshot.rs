//! Desktop snapshots and selected-field deltas.
use super::*;
use crate::state_delta::{
    StateChanged, StateJournal, StateVersions, PUBLISH_WINDOW, RECOVERY_INTERVAL,
};
use std::time::{Duration as StdDuration, Instant};

#[derive(Serialize)]
struct ConnectionProjection {
    relay_status: String,
    host_short_available: Option<bool>,
    host_long_available: Option<bool>,
    host_invite_expires_at: Option<DateTime<Utc>>,
    host_invite_editable: bool,
    active_session: Option<DesktopSessionDto>,
    controller_end: Option<agentlink_application::SessionEnd>,
    preferred_shared_session: Option<SessionId>,
    shared_connect_pending: bool,
    pending_approval: Option<PendingApprovalDto>,
    pending_fingerprint: Option<PendingFingerprintDto>,
    pending_pairing: Option<PendingPairingDto>,
    pending_operation: Option<OperationApprovalDto>,
    busy: bool,
    connection_error: Option<String>,
}
#[derive(Serialize)]
struct SettingsProjection {
    device_id: DeviceId,
    local_device_name: String,
    local_fingerprint: String,
    network_policy: NetworkPolicy,
    relay_url: String,
    stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    turn_endpoint: Option<String>,
    resources: LocalHostResources,
}

fn encode_fields(
    value: impl Serialize,
) -> Result<serde_json::Map<String, serde_json::Value>, DomainError> {
    // Move the Map out of the Value. No second deep copy.
    let serde_json::Value::Object(fields) = serde_json::to_value(value)
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "desktop state encoding failed"))?
    else {
        return Err(DomainError::new(
            ErrorCode::InternalError,
            "desktop state not an object",
        ));
    };
    Ok(fields)
}

fn encode<T: Serialize>(value: T) -> Result<serde_json::Value, DomainError> {
    serde_json::to_value(value)
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "desktop state encoding failed"))
}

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
    // A public route claim is not code consumption. Preserve code display
    // during bounded authentication/re-arm, but disallow editing that route.
    let valid = view.is_some_and(|view| view.credential_valid(now));
    InviteObservation {
        available,
        short: view.map(|view| valid && view.short.load(Ordering::Acquire)),
        long: view.map(|_| valid && long_registered),
        expires_at: view.map(|view| view.expires_at),
    }
}

impl DesktopAppCore {
    pub fn get_app_state(&self, caller_user: &str) -> Result<AppStateDto, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let settings = self.settings_projection()?;
        let (connection, _) = self.connection_projection(caller_user)?;
        Ok(AppStateDto {
            device_id: settings.device_id,
            local_device_name: settings.local_device_name,
            local_fingerprint: settings.local_fingerprint,
            network_policy: settings.network_policy,
            relay_url: settings.relay_url,
            stun_endpoint: settings.stun_endpoint,
            turn_endpoint: settings.turn_endpoint,
            resources: settings.resources,
            relay_status: connection.relay_status,
            host_short_available: connection.host_short_available,
            host_long_available: connection.host_long_available,
            host_invite_expires_at: connection.host_invite_expires_at,
            host_invite_editable: connection.host_invite_editable,
            active_session: connection.active_session,
            controller_end: connection.controller_end,
            preferred_shared_session: connection.preferred_shared_session,
            shared_connect_pending: connection.shared_connect_pending,
            pending_approval: connection.pending_approval,
            pending_fingerprint: connection.pending_fingerprint,
            pending_pairing: connection.pending_pairing,
            pending_operation: connection.pending_operation,
            busy: connection.busy,
            connection_error: connection.connection_error,
            tasks: self.task_projection(true)?,
            transfers: self.transfer_projection()?,
            audit_events: self.audit.redacted_snapshot()?.into_iter().rev().collect(),
        })
    }

    /// Incremental journal: only changed sections are materialized. A low-rate
    /// repair catches externally written audit data, clock jumps and missed hints.
    /// Both native notifications and independent cursor reads use this journal.
    pub fn get_app_state_delta(
        &self,
        caller_user: &str,
        epoch: Option<Uuid>,
        since: Option<u64>,
    ) -> Result<crate::state_delta::AppStateDelta, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let mut journal = self.lock_state_journal()?;
        let _ = self.refresh_state(&mut journal, caller_user)?;
        Ok(journal.read(epoch, since))
    }

    /// Observation-only counters for external perf scripts (no IPC needed to read here).
    pub fn perf_state_materializations(&self) -> (u64, u64) {
        self.state_journal
            .lock()
            .map(|journal| {
                (
                    journal.materialization_passes,
                    journal.materialized_sections,
                )
            })
            .unwrap_or((0, 0))
    }

    fn lock_state_journal(&self) -> Result<std::sync::MutexGuard<'_, StateJournal>, DomainError> {
        self.state_journal.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "desktop state journal unavailable")
        })
    }
    fn refresh_state(&self, journal: &mut StateJournal, caller: &str) -> Result<u32, DomainError> {
        // Capture before reads. Mutations during materialization are never
        // acknowledged by this commit; the next pass observes their versions.
        let observed = self.state_changes.current();
        let recover = journal.observed.is_none() || Instant::now() >= journal.next_recovery;
        let previous = journal.observed.unwrap_or_default();
        let dirty = |section| recover || observed.differs(previous, section);
        let mut fields = serde_json::Map::new();
        let connection_due = journal
            .connection_deadline
            .is_some_and(|at| at <= Utc::now());
        // A critical expiry/close gets an authoritative fresh read even if its
        // asynchronous watcher has not yet executed.
        let controller_closed = self
            .active_controller
            .current_single()?
            .is_some_and(|c| c.is_closed());
        let refresh_connection = connection_due
            || controller_closed
            || dirty(Section::Connection)
            || dirty(Section::Settings)
            || dirty(Section::ControllerMetrics);
        let materialized_count = usize::from(refresh_connection)
            + usize::from(dirty(Section::Settings))
            + usize::from(dirty(Section::Tasks))
            + usize::from(dirty(Section::Transfers))
            + usize::from(dirty(Section::Audit));
        if materialized_count > 0 {
            journal.materialization_passes = journal.materialization_passes.saturating_add(1);
            journal.materialized_sections = journal
                .materialized_sections
                .saturating_add(materialized_count as u64);
        }
        let mut connection_deadline = journal.connection_deadline;
        if refresh_connection {
            #[cfg(test)]
            {
                journal.materializations[Section::Connection as usize] += 1;
            }
            let (projection, deadline) = self.connection_projection(caller)?;
            fields.extend(encode_fields(projection)?);
            connection_deadline = deadline;
        }
        if dirty(Section::Settings) {
            #[cfg(test)]
            {
                journal.materializations[Section::Settings as usize] += 1;
            }
            fields.extend(encode_fields(self.settings_projection()?)?);
        }
        if dirty(Section::Tasks) {
            #[cfg(test)]
            {
                journal.materializations[Section::Tasks as usize] += 1;
            }
            fields.insert("tasks".into(), encode(self.task_projection(false)?)?);
        }
        if dirty(Section::Transfers) {
            #[cfg(test)]
            {
                journal.materializations[Section::Transfers as usize] += 1;
            }
            fields.insert("transfers".into(), encode(self.transfer_projection()?)?);
        }
        let mut audit_cursor = journal.audit_cursor;
        if dirty(Section::Audit) {
            #[cfg(test)]
            {
                journal.materializations[Section::Audit as usize] += 1;
            }
            if let Some((cursor, audit)) = self.audit.delta_snapshot(journal.audit_cursor)? {
                fields.insert("audit_events".into(), encode(audit)?);
                audit_cursor = Some(cursor);
            }
        }
        let changed_mask = journal.commit(fields)?;
        journal.audit_cursor = audit_cursor;
        journal.connection_deadline = connection_deadline;
        journal.observed = Some(observed);
        if recover {
            journal.next_recovery = Instant::now() + RECOVERY_INTERVAL;
        }
        Ok(changed_mask)
    }

    fn settings_projection(&self) -> Result<SettingsProjection, DomainError> {
        let cfg = self.current_config()?;
        Ok(SettingsProjection {
            device_id: self.identity.device_id,
            local_device_name: cfg.alias,
            local_fingerprint: self.identity.fingerprint(),
            network_policy: cfg.network_policy,
            relay_url: cfg.relay_url,
            stun_endpoint: cfg.stun_endpoint,
            turn_endpoint: cfg.turn_endpoint.map(|address| address.uri()),
            resources: cfg.resources,
        })
    }
    fn task_projection(&self, logs: bool) -> Result<Vec<DesktopTaskDto>, DomainError> {
        Ok(self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "task state unavailable"))?
            .iter()
            .map(|task| if logs { task.clone() } else { task.metadata() })
            .collect())
    }
    fn transfer_projection(&self) -> Result<Vec<DesktopTransferDto>, DomainError> {
        self.transfers
            .lock()
            .map(|rows| rows.clone())
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "transfer state unavailable"))
    }

    /// Watches a versioned source rather than constructing a payload every
    /// half second. Notifications contain just the committed cursor.
    pub(crate) async fn publish_state_changes(
        &self,
        mut publish: impl FnMut(StateChanged) -> bool,
        still_open: impl Fn() -> bool,
    ) {
        let mut versions = self.state_changes.subscribe();
        let mut last_cursor = None;
        let mut failed = false;
        while still_open() {
            let result = self.lock_state_journal().and_then(|mut journal| {
                self.refresh_state(&mut journal, self.owner_user())?;
                let mask = journal.changed_sections_since(last_cursor);
                let observed = journal.observed.unwrap_or_default();
                let repair = journal
                    .next_recovery
                    .saturating_duration_since(Instant::now());
                let expiry = journal
                    .connection_deadline
                    .map(|at| (at - Utc::now()).to_std().unwrap_or_default());
                Ok((
                    journal.cursor(),
                    observed,
                    expiry.map_or(repair, |until| until.min(repair)),
                    mask,
                ))
            });
            let (cursor, observed, wait, mask) = match result {
                Ok(value) => value,
                Err(_) => {
                    // A poisoned or unavailable source must not publish a false
                    // fresh revision. The previous cursor is only a hint
                    // to read and surface the authoritative error immediately.
                    if !failed {
                        if let Some((epoch, revision)) = last_cursor {
                            if !publish(StateChanged {
                                epoch,
                                revision,
                                changed_sections: StateVersions::ALL_MASK,
                                urgent: true,
                            }) {
                                return;
                            }
                        }
                    }
                    failed = true;
                    tokio::time::sleep(StdDuration::from_secs(1)).await;
                    continue;
                }
            };
            if failed || last_cursor != Some(cursor) {
                let initial = last_cursor.is_none();
                let changed_sections = if failed || mask == 0 {
                    StateVersions::ALL_MASK
                } else {
                    mask
                };
                let urgent =
                    failed || initial || (changed_sections & StateVersions::URGENT_MASK) != 0;
                if !publish(StateChanged {
                    epoch: cursor.0,
                    revision: cursor.1,
                    changed_sections,
                    urgent,
                }) {
                    return;
                }
                last_cursor = Some(cursor);
                failed = false;
            }
            let deadline = tokio::time::Instant::now() + wait;
            wait_for_projection_change(&mut versions, observed, deadline).await;
        }
    }

    fn connection_projection(
        &self,
        caller_user: &str,
    ) -> Result<(ConnectionProjection, Option<DateTime<Utc>>), DomainError> {
        let closed = self
            .active_controller
            .current_single()?
            .is_some_and(|c| c.is_closed());
        if closed {
            self.revoke_active_session(caller_user, "session_expired_or_closed")?;
        }
        let long_registered = self
            .config
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "config unavailable"))?
            .long_invite_device
            == Some(self.identity.device_id)
            && self.remembered_listening.load(Ordering::Acquire);
        let now = Utc::now();
        let mut deadline = None;
        let mut consider = |end: Option<DateTime<Utc>>| {
            if let Some(end) = end.filter(|end| *end > now) {
                deadline = Some(deadline.map_or(end, |previous: DateTime<Utc>| previous.min(end)));
            }
        };
        let relay_status =
            self.relay_status.lock().map(|g| g.clone()).map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "relay state unavailable")
            })?;
        // The owner already closed the native gate even if transport cleanup
        // is still pending. Never publish the old open host projection.
        let (busy, host_stopping) = self
            .host_revoke_tx
            .lock()
            .map(|slot| (slot.is_some(), slot.as_ref().is_some_and(|tx| *tx.borrow())))
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "connection state unavailable")
            })?;
        let mut active_session = self
            .active_session
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "session state unavailable"))?
            .clone();
        if let Some(session) = active_session.as_mut() {
            consider(session.command_policy_expires_at);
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
                    consider(active.admission_projection_deadline());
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
                if host_stopping {
                    session.state = SessionState::Revoked;
                }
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
            consider(Some(session.expires_at));
        }
        let pending_approval = self
            .pending_approval
            .lock()
            .map(|g| {
                g.as_ref()
                    .filter(|s| !host_stopping && !s.tx.is_closed())
                    .map(|s| s.dto.clone())
            })
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "approval state unavailable"))?;
        let pending_fingerprint = self
            .pending_fingerprint
            .lock()
            .map(|g| {
                g.as_ref()
                    .filter(|s| {
                        !host_stopping
                            && !s.tx.is_closed()
                            && s.dto.verification_expires_at.is_none_or(|end| end > now)
                    })
                    .map(|s| s.dto.clone())
            })
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "fingerprint state unavailable")
            })?;
        consider(
            pending_fingerprint
                .as_ref()
                .and_then(|pending| pending.verification_expires_at),
        );
        let pending_pairing = self
            .pending_pairing
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "pairing state unavailable"))?
            .as_ref()
            .filter(|pending| !host_stopping && pending.expires_at > now)
            .cloned();
        consider(pending_pairing.as_ref().map(|pending| pending.expires_at));
        let invite_view = self.live_invite.observe();
        let invite = observe_invite(invite_view.as_deref(), now, long_registered);
        consider(invite.expires_at);
        Ok((
            ConnectionProjection {
                relay_status,
                host_short_available: invite.short,
                host_long_available: invite.long,
                host_invite_expires_at: invite.expires_at,
                host_invite_editable: active_session.is_none()
                    && pending_approval.is_none()
                    && pending_pairing.is_none()
                    && invite.available,
                active_session,
                controller_end: self.active_controller.snapshot()?.1.last().copied(),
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
                        if host_stopping || p.tx.is_closed() {
                            None
                        } else {
                            Some(p.dto.clone())
                        }
                    }),
                busy,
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
            },
            deadline,
        ))
    }
}

async fn wait_for_projection_change(
    versions: &mut watch::Receiver<StateVersions>,
    observed: StateVersions,
    deadline: tokio::time::Instant,
) {
    loop {
        let current = *versions.borrow_and_update();
        if current.urgent_since(observed) {
            return;
        }
        if current != observed {
            let publish_at = (tokio::time::Instant::now() + PUBLISH_WINDOW).min(deadline);
            // Do not let a sustained burst extend the first event's deadline.
            loop {
                if versions.borrow_and_update().urgent_since(observed) {
                    return;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(publish_at) => return,
                    changed = versions.changed() => if changed.is_err() { return; },
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return,
            changed = versions.changed() => if changed.is_err() { return; },
        }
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
            claimed: Default::default(),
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
        view.claimed.store(true, Ordering::Release);
        let authenticating = observe_invite(Some(&view), now, true);
        assert_eq!(
            (
                authenticating.available,
                authenticating.short,
                authenticating.long
            ),
            (false, Some(true), Some(true))
        );
        view.claimed.store(false, Ordering::Release);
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

#[cfg(test)]
mod event_journal_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn fixture(dir: &tempfile::TempDir) -> Result<DesktopAppCore, DomainError> {
        DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("owner"),
            dir.path().join("desktop"),
            &agentlink_identity::MemoryCredentialStore::new(),
        )
    }

    #[test]
    fn idle_reads_and_transfer_write_only_materialize_dirty_sections() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let core = fixture(&dir)?;
        let initial = core.get_app_state_delta("owner", None, None)?;
        let full = serde_json::to_value(core.get_app_state("owner")?)?;
        assert_eq!(
            initial.changes,
            full.as_object().ok_or("snapshot object")?.clone()
        );
        let counts = core.lock_state_journal()?.materializations;
        let (passes_before, sections_before) = core.perf_state_materializations();
        for _ in 0..200 {
            assert!(core
                .get_app_state_delta("owner", Some(initial.epoch), Some(initial.revision))?
                .changes
                .is_empty());
        }
        assert_eq!(
            core.perf_state_materializations(),
            (passes_before, sections_before)
        );
        assert_eq!(core.lock_state_journal()?.materializations, counts);
        let transfer_id = Uuid::new_v4();
        core.transfers
            .lock()
            .map_err(|_| "state lock")?
            .push(DesktopTransferDto {
                transfer_request_id: None,
                id: transfer_id,
                session_id: SessionId::new(),
                direction: "push".into(),
                target_path: "synthetic-directory".into(),
                state: "running".into(),
                transferred_bytes: 4096,
                measured_bytes_per_second: None,
                sent_bytes: Some(4096),
                data_path: None,
                total_bytes: Some(8192),
                error: None,
                owner_controlled: true,
                can_continue: false,
                entry_kind: Some("directory".into()),
                can_retry: None,
                recovered_only: false,
            });
        let delta =
            core.get_app_state_delta("owner", Some(initial.epoch), Some(initial.revision))?;
        assert_eq!(delta.changes.len(), 1);
        assert_eq!(delta.changes["transfers"][0]["id"], transfer_id.to_string());
        let mut expected = counts;
        expected[Section::Transfers as usize] += 1;
        assert_eq!(core.lock_state_journal()?.materializations, expected);

        // A lost renderer event and an independent older cursor do not lose data.
        let missed =
            core.get_app_state_delta("owner", Some(initial.epoch), Some(initial.revision))?;
        assert_eq!(delta.changes, missed.changes);
        let reset =
            core.get_app_state_delta("owner", Some(Uuid::new_v4()), Some(delta.revision))?;
        assert_eq!(reset.changes.len(), initial.changes.len());
        assert_eq!(core.lock_state_journal()?.materializations, expected);
        // Low-frequency reconciliation also repairs a missed external hint.
        core.lock_state_journal()?.next_recovery = Instant::now();
        let recovered =
            core.get_app_state_delta("owner", Some(delta.epoch), Some(delta.revision))?;
        assert!(recovered.changes.is_empty());
        for section in [
            Section::Connection,
            Section::Settings,
            Section::Tasks,
            Section::Transfers,
            Section::Audit,
        ] {
            expected[section as usize] += 1;
        }
        assert_eq!(core.lock_state_journal()?.materializations, expected);
        assert!(core
            .get_app_state_delta("another-user", None, None)
            .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn notifier_idle_then_coalesces_and_preempts_for_approval_and_deadline() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let core = Arc::new(fixture(&dir)?);
        let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
        let publications = Arc::new(AtomicUsize::new(0));
        let worker = tokio::spawn({
            let core = core.clone();
            let publications = publications.clone();
            async move {
                core.publish_state_changes(
                    |change: StateChanged| {
                        publications.fetch_add(1, Ordering::Relaxed);
                        send.send(change).is_ok()
                    },
                    || true,
                )
                .await
            }
        });
        let first = tokio::time::timeout(StdDuration::from_secs(2), events.recv())
            .await?
            .ok_or("initial event")?;
        assert!(first.urgent);
        let counts = core.lock_state_journal()?.materializations;
        tokio::time::sleep(StdDuration::from_millis(1600)).await;
        assert_eq!(
            core.lock_state_journal()?.materializations,
            counts,
            "no 500ms materialization"
        );
        assert_eq!(publications.load(Ordering::Relaxed), 1);

        // Rapid ordinary progress changes share the first deadline and do
        // not generate a series of redundant reads or notifications.
        for _ in 0..100 {
            core.state_changes.mark(Section::Transfers);
        }
        tokio::time::sleep(PUBLISH_WINDOW + StdDuration::from_millis(50)).await;
        assert_eq!(
            core.lock_state_journal()?.materializations[Section::Transfers as usize],
            counts[Section::Transfers as usize] + 1
        );
        assert_eq!(
            publications.load(Ordering::Relaxed),
            1,
            "identical data does not emit"
        );

        // Real non-urgent progress emits a non-urgent section hint so a hidden
        // window can defer it without mistaking the hint for a consumed cursor.
        core.transfers
            .lock()
            .map_err(|_| "transfers lock")?
            .push(DesktopTransferDto {
                transfer_request_id: None,
                id: Uuid::new_v4(),
                session_id: SessionId::new(),
                direction: "push".into(),
                target_path: "progress-test".into(),
                state: "running".into(),
                transferred_bytes: 1024,
                measured_bytes_per_second: None,
                sent_bytes: Some(1024),
                data_path: None,
                total_bytes: Some(4096),
                error: None,
                owner_controlled: true,
                can_continue: false,
                entry_kind: Some("file".into()),
                can_retry: None,
                recovered_only: false,
            });
        let progress = tokio::time::timeout(StdDuration::from_secs(2), events.recv())
            .await?
            .ok_or("progress event")?;
        assert!(!progress.urgent);
        assert_eq!(progress.changed_sections, Section::Transfers.bit());
        assert!(progress.revision > first.revision);

        // Exact pending-pairing write bypasses the coalescing window, even
        // while a normal transfer hint is pending.
        core.state_changes.mark(Section::Transfers);
        tokio::time::sleep(StdDuration::from_millis(15)).await;
        *core.pending_pairing.lock().map_err(|_| "pairing lock")? = Some(PendingPairingDto {
            route_id: agentlink_domain::RouteId::new(),
            peer_device_id: DeviceId::new(),
            peer_name: Some("Synthetic peer".into()),
            peer_public_address: None,
            peer_fingerprint: "synthetic-peer".into(),
            local_fingerprint: "synthetic-local".into(),
            verification_code: "test-only".into(),
            expires_at: Utc::now() + chrono::Duration::milliseconds(450),
        });
        let approval =
            tokio::time::timeout(PUBLISH_WINDOW - StdDuration::from_millis(50), events.recv())
                .await?
                .ok_or("approval event")?;
        assert!(approval.urgent);
        assert_ne!(approval.changed_sections & StateVersions::URGENT_MASK, 0);
        // A reader that deferred the non-urgent progress cursor still receives
        // both the deferred transfer and the urgent approval in one delta.
        let delta = core.get_app_state_delta("owner", Some(first.epoch), Some(first.revision))?;
        assert_eq!(
            delta.changes["transfers"][0]["target_path"],
            "progress-test"
        );
        assert!(!delta.changes["pending_pairing"].is_null());
        let expired = tokio::time::timeout(StdDuration::from_secs(2), events.recv())
            .await?
            .ok_or("deadline event")?;
        assert!(expired.urgent);
        assert!(expired.revision > approval.revision);
        let delta =
            core.get_app_state_delta("owner", Some(approval.epoch), Some(approval.revision))?;
        assert!(
            delta.changes["pending_pairing"].is_null(),
            "backend deadline retirement"
        );
        worker.abort();
        Ok(())
    }

    #[tokio::test]
    async fn dropped_prompt_receiver_is_not_cached_as_pending() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let core = fixture(&dir)?;
        let (tx, rx) = oneshot::channel();
        let id = Uuid::new_v4();
        *core
            .pending_operation
            .lock()
            .map_err(|_| "operation lock")? = Some(OperationSlot {
            session_id: None,
            dto: OperationApprovalDto {
                id,
                kind: "test".into(),
                details: serde_json::json!({}),
            },
            tx,
        });
        let before = core.get_app_state_delta("owner", None, None)?;
        assert_eq!(before.changes["pending_operation"]["id"], id.to_string());
        let waiting = PromptWait::new(rx, core.pending_operation.changes());
        drop(waiting); // mirrors timeout/cancellation of the actual approval future
        let after = core.get_app_state_delta("owner", Some(before.epoch), Some(before.revision))?;
        assert_eq!(after.changes["pending_operation"], serde_json::Value::Null);
        Ok(())
    }
}
