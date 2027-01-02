//! Persistent, redacted desktop audit sink.
//! Valid records expire after 30 days; the next eligible startup/read/write
//! compacts the file (at most every 30 minutes, retrying failures after 1 minute).
//! Invalid or oversized records are never displayed and are retained verbatim
//! because no trustworthy expiry time can be extracted. No worker is needed.
use super::*;
use agentlink_identity::IncomingOperation;
use std::{
    collections::VecDeque,
    io::{Read, Seek, SeekFrom},
    time::{Duration, Instant},
};

/// Optional typed correlation: never infer a session from timestamps or free text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditScope {
    pub session_id: SessionId,
    pub request_id: Option<RequestId>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactedAuditDto {
    pub event_id: String,
    pub actor: String,
    pub action: String,
    pub decision: String,
    pub result: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<AuditScope>,
}

impl From<AuditEvent> for RedactedAuditDto {
    fn from(e: AuditEvent) -> Self {
        Self {
            event_id: e.event_id.to_string(),
            actor: e.actor,
            action: e.action,
            decision: e.decision,
            result: e.result,
            at: e.at,
            scope: None,
        }
    }
}

/// 持久化脱敏审计记录器（内存缓存 + JSONL 追加写入，绝不包含敏感字段）。
pub struct PersistentAuditSink {
    path: PathBuf,
    state: Mutex<AuditState>,
    incoming: Option<Box<PersistentAuditSink>>,
    incomplete: AtomicBool,
    state_changes: Option<StateChanges>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAuditRecord {
    event_id: Uuid,
    actor: String,
    action: String,
    decision: String,
    result: String,
    at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<AuditScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    incoming: Option<IncomingOperation>,
}

impl From<&AuditEvent> for StoredAuditRecord {
    fn from(e: &AuditEvent) -> Self {
        Self {
            event_id: e.event_id,
            actor: e.actor.clone(),
            action: e.action.clone(),
            decision: e.decision.clone(),
            result: e.result.clone(),
            at: e.at,
            scope: None,
            incoming: None,
        }
    }
}

impl From<StoredAuditRecord> for AuditEvent {
    fn from(r: StoredAuditRecord) -> Self {
        Self {
            event_id: r.event_id,
            actor: r.actor,
            action: r.action,
            decision: r.decision,
            result: r.result,
            at: r.at,
        }
    }
}

/// Each JSONL record is bounded on read and write; only the newest 200 eligible
/// records are hydrated. Compaction never uses that cap to decide what to keep.
const MAX_AUDIT_LINE_BYTES: usize = 128 * 1024;
const AUDIT_STAGE_NAME: &str = ".audit-pruning.tmp";
const INCOMING_FILE_NAME: &str = "incoming-operations.jsonl";
const INCOMING_STAGE_NAME: &str = ".incoming-pruning.tmp";
const MAX_HYDRATED_INCOMING: usize = 2000;
// Bound disk use even when an approved peer sends many legitimate operations.
// At the threshold retain only the newest cached records, within half-budget.
const MAX_INCOMING_BYTES: u64 = 8 * 1024 * 1024;
fn incoming_at_capacity(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == INCOMING_FILE_NAME)
        && std::fs::metadata(path)
            .is_ok_and(|meta| meta.len() >= MAX_INCOMING_BYTES - MAX_AUDIT_LINE_BYTES as u64)
}
fn stage_name(path: &Path) -> &'static str {
    if path
        .file_name()
        .is_some_and(|name| name == INCOMING_FILE_NAME)
    {
        INCOMING_STAGE_NAME
    } else {
        AUDIT_STAGE_NAME
    }
}
struct AuditState {
    events: VecDeque<StoredAuditRecord>,
    version: Uuid,
    next_cleanup: Instant,
    local_day: Option<chrono::NaiveDate>,
    cleanup_failed: bool,
}
fn audit_unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "audit journal unavailable")
}
/// Calendar days, not 7*24 hours: local timezone conversion handles DST
/// changes. Retain future timestamps on disk (a clock may be corrected), but
/// never include them in the product-view snapshot.
fn incoming_retained<T: chrono::TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, zone: &T) -> bool {
    let today = now.with_timezone(zone).date_naive();
    today
        .checked_sub_days(chrono::Days::new(6))
        .is_none_or(|oldest| at.with_timezone(zone).date_naive() >= oldest)
}
fn retained(record: &StoredAuditRecord, now: DateTime<Utc>) -> bool {
    if record.incoming.is_some() {
        incoming_retained(record.at, now, &chrono::Local)
    } else {
        record.at > now - chrono::Duration::days(30)
    }
}
fn push_recent(recent: &mut VecDeque<StoredAuditRecord>, record: StoredAuditRecord) {
    let limit = if record.incoming.is_some() {
        MAX_HYDRATED_INCOMING
    } else {
        MAX_HYDRATED_AUDIT_EVENTS
    };
    if recent.len() >= limit {
        recent.pop_front();
    }
    recent.push_back(record);
}

struct AuditScan {
    recent: VecDeque<StoredAuditRecord>,
    expired: bool,
    invalid: bool,
}
fn regular_or_missing(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        _ => Err(std::io::ErrorKind::InvalidData.into()),
    }
}
fn scan_file(
    path: &Path,
    now: DateTime<Utc>,
    mut keep: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> std::io::Result<AuditScan> {
    let mut scan = AuditScan {
        recent: VecDeque::new(),
        expired: false,
        invalid: false,
    };
    regular_or_missing(path)?;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(scan),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut oversized = false;
        let mut has_bytes = false;
        // BufRead::lines/read_until can allocate a whole malicious or corrupt
        // line. Drain fragments instead, with a strict allocation ceiling.
        loop {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                break;
            }
            has_bytes = true;
            let length = buf
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |i| i + 1);
            let finished = buf[length - 1] == b'\n';
            if !oversized && line.len() + length <= MAX_AUDIT_LINE_BYTES {
                line.extend_from_slice(&buf[..length]);
            } else {
                if !oversized {
                    keep(&line)?;
                }
                keep(&buf[..length])?;
                oversized = true;
            }
            reader.consume(length);
            if finished {
                break;
            }
        }
        if !has_bytes {
            break;
        }
        if oversized {
            scan.invalid = true;
            continue;
        }
        match serde_json::from_slice::<StoredAuditRecord>(&line) {
            Ok(record) if retained(&record, now) => {
                keep(&line)?;
                push_recent(&mut scan.recent, record);
            }
            Ok(_) => scan.expired = true,
            Err(_) => {
                scan.invalid = true;
                keep(&line)?;
            }
        }
    }
    Ok(scan)
}
// Stage beside the destination; only the complete, synced replacement is
// published. Failure before installation leaves the previous bytes intact.
fn compact_file(
    path: &Path,
    now: DateTime<Utc>,
    install: impl FnOnce(tempfile::NamedTempFile, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidData)?;
    let mut staged = tempfile::Builder::new()
        .prefix(stage_name(path))
        .rand_bytes(0)
        .tempfile_in(parent)?;
    {
        let mut writer = std::io::BufWriter::new(staged.as_file_mut());
        scan_file(path, now, |line| writer.write_all(line))?;
        writer.flush()?;
    }
    staged.as_file().sync_all()?;
    install(staged, path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}
/// Atomic capacity compaction is only for the dedicated product history,
/// never the independent security audit. Keep the latest eligible receipts,
/// bounded even if a previously written record is unexpectedly large.
fn compact_incoming_recent(
    path: &Path,
    rows: &VecDeque<StoredAuditRecord>,
) -> std::io::Result<VecDeque<StoredAuditRecord>> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidData)?;
    let mut staged = tempfile::Builder::new()
        .prefix(stage_name(path))
        .rand_bytes(0)
        .tempfile_in(parent)?;
    let mut selected = VecDeque::new();
    let mut bytes = 0usize;
    for row in rows.iter().rev() {
        let line = serde_json::to_vec(row).map_err(|_| std::io::ErrorKind::InvalidData)?;
        if bytes + line.len() + 1 > (MAX_INCOMING_BYTES / 2) as usize {
            break;
        }
        bytes += line.len() + 1;
        selected.push_front((row.clone(), line));
    }
    {
        let mut writer = std::io::BufWriter::new(staged.as_file_mut());
        for (_, line) in &selected {
            writer.write_all(line)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
    }
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(selected.into_iter().map(|(row, _)| row).collect())
}
impl PersistentAuditSink {
    pub(super) fn open(data_dir: &Path) -> Self {
        Self::open_file(
            data_dir.join(AUDIT_FILE_NAME),
            Some(Box::new(Self::open_file(
                data_dir.join(INCOMING_FILE_NAME),
                None,
            ))),
        )
    }

    pub(super) fn with_state_changes(mut self, changes: StateChanges) -> Self {
        self.state_changes = Some(changes);
        self
    }
    fn open_file(path: PathBuf, incoming: Option<Box<Self>>) -> Self {
        let sink = Self {
            path,
            incoming,
            incomplete: AtomicBool::new(false),
            state_changes: None,
            state: Mutex::new(AuditState {
                events: VecDeque::new(),
                version: Uuid::new_v4(),
                next_cleanup: Instant::now(),
                local_day: None,
                cleanup_failed: false,
            }),
        };
        if let Ok(mut guard) = sink.state.lock() {
            sink.refresh(&mut guard, Utc::now());
        }
        sink
    }

    // No background worker: refresh on startup, append and snapshot. Visibility
    // has an exact time predicate even if disk compaction fails or is deferred.
    fn refresh(&self, state: &mut AuditState, now: DateTime<Utc>) {
        if self
            .path
            .file_name()
            .is_some_and(|name| name == INCOMING_FILE_NAME)
        {
            let local_day = now.with_timezone(&chrono::Local).date_naive();
            if state.local_day != Some(local_day) {
                state.local_day = Some(local_day);
                state.next_cleanup = Instant::now();
            }
        }
        let before = state.events.len();
        state.events.retain(|event| retained(event, now));
        if state.events.len() != before {
            state.version = Uuid::new_v4();
        }
        if Instant::now() < state.next_cleanup {
            return;
        }
        let result = self
            .try_file_lock()
            .and_then(|_lease| self.maintain_locked(state, now));
        if result.is_err() && !state.cleanup_failed {
            eprintln!("desktop audit maintenance deferred; will retry");
        }
        state.cleanup_failed = result.is_err();
        state.next_cleanup = Instant::now()
            + if state.cleanup_failed {
                Duration::from_secs(60)
            } else {
                Duration::from_secs(30 * 60)
            };
    }

    // The stable sidecar is held across read/stage/atomic replace or append.
    // Never remove it; another cooperating desktop process may be waiting.
    fn open_lock(&self) -> std::io::Result<std::fs::File> {
        let path = self.path.with_extension("lock");
        regular_or_missing(&path)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    }
    fn file_lock(&self) -> std::io::Result<std::fs::File> {
        let lock = self.open_lock()?;
        lock.lock()?;
        Ok(lock)
    }
    /// Optional maintenance must not indefinitely block a state/approval
    /// snapshot while another cooperating process is appending or compacting.
    fn try_file_lock(&self) -> std::io::Result<std::fs::File> {
        let lock = self.open_lock()?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => {
                std::io::Error::from(std::io::ErrorKind::WouldBlock)
            }
            std::fs::TryLockError::Error(err) => err,
        })?;
        Ok(lock)
    }

    fn maintain_locked(&self, state: &mut AuditState, now: DateTime<Utc>) -> std::io::Result<()> {
        let scan = scan_file(&self.path, now, |_| Ok(()))?;
        if state
            .events
            .iter()
            .map(|e| e.event_id)
            .ne(scan.recent.iter().map(|e| e.event_id))
        {
            state.version = Uuid::new_v4();
        }
        state.events = scan.recent;
        if scan.invalid {
            eprintln!("desktop audit contains malformed or oversized records; preserved but excluded from snapshots");
        }
        // An owner crash may leave a complete or partial staged copy. This
        // exact private staging name is safe to discard only under the same
        // interprocess lock as compaction and append.
        let staged = self.path.with_file_name(stage_name(&self.path));
        regular_or_missing(&staged)?;
        match std::fs::remove_file(&staged) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if incoming_at_capacity(&self.path) {
            // Corrupt bytes do not justify deleting data with unknown age.
            if scan.invalid {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            state.events = compact_incoming_recent(&self.path, &state.events)?;
            state.version = Uuid::new_v4();
            return Ok(());
        }
        if !scan.expired {
            return Ok(());
        }
        compact_file(&self.path, now, |staged, path| {
            staged.persist(path)?;
            Ok(())
        })
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<AuditEvent> {
        self.state
            .lock()
            .map(|mut guard| {
                self.refresh(&mut guard, Utc::now());
                guard.events.iter().cloned().map(AuditEvent::from).collect()
            })
            .unwrap_or_default()
    }

    pub fn redacted_snapshot(&self) -> Result<Vec<RedactedAuditDto>, DomainError> {
        let mut guard = self.state.lock().map_err(|_| audit_unavailable())?;
        self.refresh(&mut guard, Utc::now());
        Ok(guard
            .events
            .iter()
            .cloned()
            .map(RedactedAuditDto::from)
            .collect())
    }

    // Compare the complete cache generation, not just its last event. The
    // newest event ID does not change when earlier records age out.
    pub(super) fn delta_snapshot(
        &self,
        cursor: Option<Uuid>,
    ) -> Result<Option<(Uuid, Vec<RedactedAuditDto>)>, DomainError> {
        let mut guard = self.state.lock().map_err(|_| audit_unavailable())?;
        self.refresh(&mut guard, Utc::now());
        if cursor == Some(guard.version) {
            return Ok(None);
        }
        Ok(Some((
            guard.version,
            guard
                .events
                .iter()
                .rev()
                .cloned()
                .map(RedactedAuditDto::from)
                .collect(),
        )))
    }

    pub fn incoming_snapshot(&self) -> Result<Vec<IncomingOperation>, DomainError> {
        let store = self.incoming.as_ref().ok_or_else(audit_unavailable)?;
        let now = Utc::now();
        let mut guard = store.state.lock().map_err(|_| audit_unavailable())?;
        store.refresh(&mut guard, now);
        if guard.cleanup_failed || store.incomplete.load(Ordering::Acquire) {
            return Err(audit_unavailable());
        }
        Ok(guard
            .events
            .iter()
            .rev()
            .filter_map(|row| row.incoming.as_ref())
            .filter(|row| row.at <= now)
            .cloned()
            .collect())
    }

    pub fn record_scoped(
        &self,
        event: AuditEvent,
        session_id: SessionId,
        request_id: Option<RequestId>,
    ) -> Result<(), DomainError> {
        let mut record = StoredAuditRecord::from(&event);
        record.scope = Some(AuditScope {
            session_id,
            request_id,
        });
        self.record_stored(record)
    }
    fn record_stored(&self, event: StoredAuditRecord) -> Result<(), DomainError> {
        let mut guard = self.state.lock().map_err(|_| audit_unavailable())?;
        let now = Utc::now();
        self.refresh(&mut guard, now);
        if !retained(&event, now) {
            return Ok(());
        }
        // Retries of an identical confirmed request do not create another
        // history entry. A later distinct outcome may supersede the earlier one.
        if let Some(receipt) = &event.incoming {
            if guard.events.iter().any(|row| {
                row.incoming.as_ref().is_some_and(|old| {
                    old.host_connection_id == receipt.host_connection_id
                        && old.session_id == receipt.session_id
                        && old.request_id == receipt.request_id
                        && old.peer_device_id == receipt.peer_device_id
                        && old.action == receipt.action
                        && (old.outcome == receipt.outcome
                            || (receipt.outcome == agentlink_identity::IncomingOutcome::Accepted
                                && old.outcome != agentlink_identity::IncomingOutcome::Accepted))
                })
            }) {
                return Ok(());
            }
        }
        let mut line = serde_json::to_vec(&event)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "audit encoding failed"))?;
        line.push(b'\n');
        if line.len() > MAX_AUDIT_LINE_BYTES {
            return Err(DomainError::new(
                ErrorCode::InvalidArgument,
                "audit record exceeds size limit",
            ));
        }
        let _lease = self.file_lock().map_err(|_| audit_unavailable())?;
        regular_or_missing(&self.path).map_err(|_| audit_unavailable())?;
        if event.incoming.is_some() && incoming_at_capacity(&self.path) {
            self.maintain_locked(&mut guard, now)
                .map_err(|_| audit_unavailable())?;
            if incoming_at_capacity(&self.path) {
                return Err(audit_unavailable());
            }
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.path).map_err(|_| audit_unavailable())?;
        let result = (|| -> std::io::Result<()> {
            // If a previous write was torn, begin a fresh record instead of
            // concatenating onto the damaged final line.
            if file.metadata()?.len() > 0 {
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    file.write_all(b"\n")?;
                }
            }
            file.write_all(&line)?;
            file.sync_data()
        })();
        result.map_err(|_| audit_unavailable())?;
        push_recent(&mut guard.events, event);
        guard.version = Uuid::new_v4();
        drop(guard);
        if let Some(changes) = &self.state_changes {
            changes.mark(Section::Audit);
        }
        Ok(())
    }
}

impl From<StoredAuditRecord> for RedactedAuditDto {
    fn from(record: StoredAuditRecord) -> Self {
        let scope = record.scope.clone();
        let mut dto = Self::from(AuditEvent::from(record));
        dto.scope = scope;
        dto
    }
}
impl AuditSink for PersistentAuditSink {
    fn record_incoming_operation(&self, receipt: IncomingOperation) -> Result<(), DomainError> {
        let store = self.incoming.as_ref().ok_or_else(audit_unavailable)?;
        let record = StoredAuditRecord {
            event_id: receipt.event_id,
            actor: "authenticated-remote".into(),
            action: "host.operation.receipt".into(),
            decision: "typed".into(),
            result: String::new(),
            at: receipt.at,
            scope: Some(AuditScope {
                session_id: receipt.session_id,
                request_id: Some(receipt.request_id),
            }),
            incoming: Some(receipt),
        };
        let result = store.record_stored(record);
        if result.is_err() {
            store.incomplete.store(true, Ordering::Release);
        }
        result
    }
    fn record_request(
        &self,
        event: AuditEvent,
        session: SessionId,
        request: RequestId,
    ) -> Result<(), DomainError> {
        self.record_scoped(event, session, Some(request))
    }
    fn record(&self, event: AuditEvent) -> Result<(), DomainError> {
        self.record_stored(StoredAuditRecord::from(&event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_identity::{IncomingAction, IncomingOutcome};
    use chrono::TimeZone;

    #[test]
    fn incoming_calendar_window_uses_local_midnight_not_elapsed_hours(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let zone = chrono::FixedOffset::east_opt(8 * 3600).ok_or("invalid fixture zone")?;
        let now = zone
            .with_ymd_and_hms(2026, 12, 31, 0, 1, 0)
            .single()
            .ok_or("invalid fixture now")?
            .with_timezone(&Utc);
        let start = zone
            .with_ymd_and_hms(2026, 12, 25, 0, 0, 0)
            .single()
            .ok_or("invalid fixture start")?
            .with_timezone(&Utc);
        assert!(incoming_retained(start, now, &zone));
        assert!(!incoming_retained(
            start - chrono::Duration::nanoseconds(1),
            now,
            &zone
        ));
        let yesterday = now - chrono::Duration::minutes(2);
        assert!(incoming_retained(
            start - chrono::Duration::nanoseconds(1),
            yesterday,
            &zone
        ));
        assert!(incoming_retained(
            now + chrono::Duration::days(1),
            now,
            &zone
        )); // clock correction, hide not destroy
        Ok(())
    }

    #[test]
    fn prunes_only_expired_product_history_preserves_security_audit_and_hides_future(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let sink = PersistentAuditSink::open(dir.path());
        let now = Utc::now();
        let security = AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".into(),
            action: "fixture.security".into(),
            decision: "confirmed".into(),
            result: String::new(),
            at: now - chrono::Duration::days(10),
        };
        sink.record(security.clone())?;
        let receipt = IncomingOperation {
            event_id: Uuid::new_v4(),
            host_connection_id: SessionId::new(),
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            peer_device_id: DeviceId::new(),
            peer_name: "测试设备".into(),
            action: IncomingAction::TerminalInput,
            outcome: IncomingOutcome::Dispatched,
            detail: None,
            at: now,
        };
        sink.record_incoming_operation(receipt.clone())?;
        sink.record_incoming_operation(receipt.clone())?;
        let future = IncomingOperation {
            event_id: Uuid::new_v4(),
            request_id: RequestId::new(),
            at: now + chrono::Duration::days(1),
            ..receipt.clone()
        };
        sink.record_incoming_operation(future.clone())?;
        assert_eq!(sink.incoming_snapshot()?, vec![receipt.clone()]);
        let old = IncomingOperation {
            event_id: Uuid::new_v4(),
            request_id: RequestId::new(),
            at: now - chrono::Duration::days(8),
            ..receipt.clone()
        };
        let mut stored = StoredAuditRecord::from(&security);
        stored.event_id = old.event_id;
        stored.at = old.at;
        stored.incoming = Some(old.clone());
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.path().join(INCOMING_FILE_NAME))?;
        writeln!(file, "{}", serde_json::to_string(&stored)?)?;
        file.sync_data()?;
        drop(sink);
        let reopened = PersistentAuditSink::open(dir.path());
        assert_eq!(reopened.incoming_snapshot()?, vec![receipt.clone()]);
        let history = std::fs::read_to_string(dir.path().join(INCOMING_FILE_NAME))?;
        assert!(!history.contains(&old.event_id.to_string()));
        assert!(history.contains(&future.event_id.to_string()));
        assert_eq!(reopened.snapshot(), vec![security]);
        assert!(!std::fs::read_to_string(dir.path().join(AUDIT_FILE_NAME))?
            .contains(&receipt.event_id.to_string()));
        Ok(())
    }

    #[test]
    fn incoming_capacity_compaction_keeps_newest_and_never_rewrites_normal_audit(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(INCOMING_FILE_NAME);
        let now = Utc::now();
        let mut rows = VecDeque::new();
        let mut file = std::fs::File::create(&path)?;
        for i in 0..140 {
            let event = AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "fixture".into(),
                action: "history".into(),
                decision: "typed".into(),
                result: "x".repeat(64 * 1024),
                at: now + chrono::Duration::milliseconds(i),
            };
            let mut stored = StoredAuditRecord::from(&event);
            stored.incoming = Some(IncomingOperation {
                event_id: event.event_id,
                host_connection_id: SessionId::new(),
                session_id: SessionId::new(),
                request_id: RequestId::new(),
                peer_device_id: DeviceId::new(),
                peer_name: "test".into(),
                action: IncomingAction::FileList,
                outcome: IncomingOutcome::Confirmed,
                detail: None,
                at: event.at,
            });
            writeln!(file, "{}", serde_json::to_string(&stored)?)?;
            rows.push_back(stored);
        }
        file.sync_data()?;
        drop(file);
        assert!(incoming_at_capacity(&path));
        let first = rows.front().ok_or("missing first fixture row")?.event_id;
        let last = rows.back().ok_or("missing last fixture row")?.event_id;
        let kept = compact_incoming_recent(&path, &rows)?;
        assert!(std::fs::metadata(&path)?.len() <= MAX_INCOMING_BYTES / 2);
        assert_eq!(kept.back().ok_or("missing retained row")?.event_id, last);
        assert!(!kept.iter().any(|row| row.event_id == first));
        assert!(!dir.path().join(AUDIT_FILE_NAME).exists());
        Ok(())
    }

    #[test]
    fn scoped_audit_persists_without_inventing_legacy_correlation(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new();
        let request = RequestId::new();
        let event = AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "fixture".into(),
            action: "task.request".into(),
            decision: "prepared_not_confirmed".into(),
            result: request.to_string(),
            at: Utc::now(),
        };
        let sink = PersistentAuditSink::open(dir.path());
        sink.record(event.clone())?;
        let mut scoped = event;
        scoped.event_id = Uuid::new_v4();
        sink.record_scoped(scoped, session, Some(request))?;
        drop(sink);
        let reopened = PersistentAuditSink::open(dir.path()).redacted_snapshot()?;
        assert_eq!(reopened.len(), 2);
        assert!(reopened[0].scope.is_none());
        assert!(reopened[1]
            .scope
            .as_ref()
            .is_some_and(|scope| scope.session_id == session && scope.request_id == Some(request)));
        Ok(())
    }
    #[test]
    fn desktop_audit_filters_and_compacts_old_body_without_truncating_live_file(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(AUDIT_FILE_NAME);
        let mut file = std::fs::File::create(&path)?;
        let now = Utc::now();
        let old = AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "fixture".into(),
            action: "synthetic-old".into(),
            decision: "approved".into(),
            result: "ok".into(),
            at: now - chrono::Duration::days(35),
        };
        writeln!(
            file,
            "{}",
            serde_json::to_string(&StoredAuditRecord::from(&old))?
        )?;
        for _ in 0..(MAX_HYDRATED_AUDIT_EVENTS + 3) {
            let new = AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "fixture".into(),
                action: "synthetic-live".into(),
                decision: "approved".into(),
                result: "ok".into(),
                at: now - chrono::Duration::days(2),
            };
            writeln!(
                file,
                "{}",
                serde_json::to_string(&StoredAuditRecord::from(&new))?
            )?;
        }
        drop(file);
        let sink = PersistentAuditSink::open(dir.path());
        assert!(sink
            .snapshot()
            .iter()
            .all(|e| e.at > now - chrono::Duration::days(30)));
        let raw = std::fs::read_to_string(&path)?;
        assert!(!raw.contains("synthetic-old"));
        assert_eq!(raw.lines().count(), MAX_HYDRATED_AUDIT_EVENTS + 3);
        Ok(())
    }
    fn fixture(at: DateTime<Utc>, action: &str) -> AuditEvent {
        AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "fixture".into(),
            action: action.into(),
            decision: "approved".into(),
            result: "ok".into(),
            at,
        }
    }
    fn encoded(event: &AuditEvent) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut line = serde_json::to_vec(&StoredAuditRecord::from(event))?;
        line.push(b'\n');
        Ok(line)
    }

    #[test]
    fn exact_expiry_invalidates_delta_even_when_the_last_event_id_does_not_change(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let sink = PersistentAuditSink::open(dir.path());
        let boundary = Utc::now() - chrono::Duration::days(29);
        let old = fixture(boundary, "synthetic-old");
        let fresh = fixture(Utc::now(), "synthetic-new");
        let fresh_id = fresh.event_id.to_string();
        sink.record(old.clone())?;
        sink.record(fresh)?;
        let (cursor, first) = sink.delta_snapshot(None)?.ok_or("missing initial delta")?;
        assert_eq!(first.len(), 2);
        let exact = boundary + chrono::Duration::days(30);
        assert!(retained(
            &StoredAuditRecord::from(&old),
            exact - chrono::Duration::nanoseconds(1)
        ));
        assert!(!retained(&StoredAuditRecord::from(&old), exact));
        {
            let mut state = sink.state.lock().map_err(|_| "lock poisoned")?;
            sink.refresh(&mut state, exact);
        }
        let (second_cursor, second) = sink
            .delta_snapshot(Some(cursor))?
            .ok_or("expiry not reflected in delta")?;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].event_id, fresh_id);
        assert!(sink.delta_snapshot(Some(second_cursor))?.is_none());
        assert_eq!(sink.snapshot().len(), 1);
        Ok(())
    }

    #[test]
    fn corrupt_and_oversized_lines_are_preserved_but_never_displayed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(AUDIT_FILE_NAME);
        let now = Utc::now();
        let first = encoded(&fixture(now, "valid1"))?;
        let expired = encoded(&fixture(now - chrono::Duration::days(35), "expired"))?;
        let malformed = b"{invalid}\n";
        let mut oversized = vec![b'x'; MAX_AUDIT_LINE_BYTES + 1];
        oversized.push(b'\n');
        let last = encoded(&fixture(now, "valid2"))?;
        let torn = b"{torn-tail";
        std::fs::write(
            &path,
            [
                first.as_slice(),
                expired.as_slice(),
                malformed,
                oversized.as_slice(),
                last.as_slice(),
                torn,
            ]
            .concat(),
        )?;
        let sink = PersistentAuditSink::open(dir.path());
        assert_eq!(sink.snapshot().len(), 2);
        assert_eq!(
            std::fs::read(&path)?,
            [
                first.as_slice(),
                malformed,
                oversized.as_slice(),
                last.as_slice(),
                torn
            ]
            .concat()
        );
        sink.record(fixture(now, "valid3"))?;
        drop(sink);
        let reopened = PersistentAuditSink::open(dir.path());
        assert_eq!(reopened.snapshot().len(), 3);
        assert_eq!(
            reopened
                .snapshot()
                .last()
                .ok_or("missing appended record")?
                .action,
            "valid3"
        );
        Ok(())
    }

    #[test]
    fn failed_install_preserves_old_journal_and_next_maintenance_retries(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(AUDIT_FILE_NAME);
        let now = Utc::now();
        let keep = encoded(&fixture(now, "keep"))?;
        let old = encoded(&fixture(now - chrono::Duration::days(31), "old"))?;
        let original = [keep.as_slice(), old.as_slice()].concat();
        std::fs::write(&path, &original)?;
        assert!(compact_file(&path, now, |staged, _| {
            assert_eq!(std::fs::read(staged.path())?, keep);
            Err(std::io::ErrorKind::PermissionDenied.into())
        })
        .is_err());
        assert_eq!(std::fs::read(&path)?, original);
        // Simulate an unavailable interprocess lock at startup and an actual
        // retry after repairing that isolated fixture's lock location.
        let orphan = path.with_file_name(AUDIT_STAGE_NAME);
        std::fs::write(&orphan, b"synthetic-crashed-stage")?;
        let lock = path.with_extension("lock");
        std::fs::create_dir(&lock)?;
        let sink = PersistentAuditSink::open(dir.path());
        assert!(sink.snapshot().is_empty());
        assert_eq!(std::fs::read(&path)?, original);
        std::fs::remove_dir(&lock)?;
        {
            let mut state = sink.state.lock().map_err(|_| "lock poisoned")?;
            assert!(state.cleanup_failed);
            state.next_cleanup = Instant::now();
        }
        assert_eq!(sink.snapshot().len(), 1);
        assert_eq!(std::fs::read(path)?, keep);
        assert!(!orphan.exists());
        Ok(())
    }

    #[test]
    fn concurrent_sink_appends_and_atomic_cleanup_do_not_lose_live_records(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(AUDIT_FILE_NAME);
        let first = Arc::new(PersistentAuditSink::open(dir.path()));
        let second = Arc::new(PersistentAuditSink::open(dir.path()));
        // Two independent file descriptors must actually contend. This
        // establishes that the test is using the cross-instance OS gate, not
        // merely the per-sink Mutex or scheduler timing.
        {
            let _held = first.file_lock()?;
            let contender = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path.with_extension("lock"))?;
            assert!(matches!(
                contender.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            second
                .state
                .lock()
                .map_err(|_| "lock poisoned")?
                .next_cleanup = Instant::now();
            // Reading an optional snapshot while the other process holds
            // the lock must defer maintenance, not wait on that process.
            assert!(second.redacted_snapshot()?.is_empty());
            assert!(
                second
                    .state
                    .lock()
                    .map_err(|_| "lock poisoned")?
                    .cleanup_failed
            );
        }
        std::fs::write(
            &path,
            encoded(&fixture(Utc::now() - chrono::Duration::days(31), "old"))?,
        )?;
        first
            .state
            .lock()
            .map_err(|_| "lock poisoned")?
            .next_cleanup = Instant::now();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let writers = [first.clone(), second.clone()]
            .into_iter()
            .map(|sink| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..20 {
                        sink.record(fixture(Utc::now(), "live"))?;
                    }
                    Ok::<_, DomainError>(())
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        for writer in writers {
            writer.join().map_err(|_| "writer panicked")??;
        }
        let reopened = PersistentAuditSink::open(dir.path());
        assert_eq!(reopened.snapshot().len(), 40);
        let raw = std::fs::read_to_string(&path)?;
        assert_eq!(raw.lines().count(), 40);
        assert!(!raw.contains(r#""action":"old""#));
        Ok(())
    }
}
