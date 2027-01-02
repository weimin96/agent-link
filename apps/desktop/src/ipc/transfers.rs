//! Desktop transfer observation, retained downloads, and file operations.
use super::*;
use agentlink_application::{
    OwnerTransferDescriptor, OwnerTransferDirection, OwnerTransferLease, TransferControlReceipt,
    TransferStopIntent,
};
use agentlink_session_core::daemon::TransferDaemonOperation;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopTransferDto {
    pub transfer_request_id: Option<String>,
    pub id: Uuid,
    pub session_id: SessionId,
    pub direction: String,
    pub target_path: String,
    pub state: String,
    pub transferred_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_bytes_per_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_path: Option<agentlink_application::TransferDataPath>,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
    #[serde(default)]
    pub owner_controlled: bool,
    #[serde(default)]
    pub can_continue: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_retry: Option<bool>,
    #[serde(skip)]
    pub(super) recovered_only: bool,
}
struct TransferObservation {
    rows: Arc<StateCell<Vec<DesktopTransferDto>>>,
    id: Uuid,
    meter: std::sync::Mutex<agentlink_application::TransferRateMeter>,
}
impl TransferObservation {
    fn observe(&self, progress: agentlink_application::TransferProgress) {
        use agentlink_application::TransferPhase::*;
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                if matches!(
                    row.state.as_str(),
                    "failed" | "completed" | "suspended" | "paused" | "cancelled"
                ) || (row.state == "unknown" && progress.phase != Verified)
                {
                    return;
                }
                if progress.phase == Verified {
                    row.error = None;
                }
                row.transferred_bytes = progress.transferred_bytes;
                row.measured_bytes_per_second = self
                    .meter
                    .lock()
                    .ok()
                    .and_then(|mut meter| meter.observe(progress));
                if let Some(sent) = progress.sent_bytes {
                    row.sent_bytes = Some(sent);
                }
                if let Some(path) = progress.data_path {
                    row.data_path = Some(path);
                }
                row.total_bytes = progress.total_bytes;
                row.can_continue = progress.phase == Paused;
                row.state = match progress.phase {
                    Preparing => "preparing",
                    AwaitingApproval => "awaiting_approval",
                    Streaming => "streaming",
                    Verifying => "verifying",
                    Verified => "completed",
                    Suspended => "suspended",
                    Paused => "paused",
                    Cancelled => "cancelled",
                }
                .to_owned();
            }
        }
    }
    fn fail(&self, error: &DomainError) {
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                // Commit response loss is ambiguous, so never report aborted or rolled back.
                row.state = if matches!(
                    error.code(),
                    ErrorCode::NetworkFailure
                        | ErrorCode::Timeout
                        | ErrorCode::SessionRevoked
                        | ErrorCode::StateUnknown
                        | ErrorCode::ProtocolViolation
                ) {
                    "unknown"
                } else {
                    "failed"
                }
                .to_owned();
                row.error = Some(format!("{:?}", error.code()));
            }
        }
    }
}
impl Drop for TransferObservation {
    fn drop(&mut self) {
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                if !matches!(
                    row.state.as_str(),
                    "completed" | "failed" | "unknown" | "suspended" | "paused" | "cancelled"
                ) {
                    row.state = "unknown".to_owned();
                    row.error = Some("Interrupted".to_owned());
                }
            }
        }
    }
}

// Reconcile only the exact, unchanged observations present before disk I/O.
// A concurrent resume, completed receipt, delete, or new local observation
// must never be overwritten by a slower read of the durable pause journal.
fn reconcile_owner_stops(
    rows: &[DesktopTransferDto],
    session: SessionId,
    before: Vec<DesktopTransferDto>,
    tasks: Vec<agentlink_application::OwnerTransferTask>,
    controls: &agentlink_application::OwnerTransferControls,
) -> Vec<DesktopTransferDto> {
    let before: HashMap<_, _> = before.iter().map(|row| (row.id, row)).collect();
    let present: HashSet<_> = tasks
        .iter()
        .map(|task| task.transfer_id.as_uuid())
        .collect();
    let mut rows = rows.to_vec();
    rows.retain_mut(|row| {
        if row.session_id == session
            && !present.contains(&row.id)
            && before
                .get(&row.id)
                .is_some_and(|previous| **previous == *row)
            && !controls.active(session, RequestId::from_uuid(row.id))
        {
            if row.recovered_only {
                return false;
            }
            if row.state == "paused" {
                row.state = "unknown".into();
                row.can_continue = false;
            }
        }
        true
    });
    let mut positions: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (row.id, index))
        .collect();
    for task in tasks {
        if controls.active(session, task.transfer_id) {
            continue;
        }
        let directory = task.is_directory();
        let id = task.transfer_id.as_uuid();
        let mut row = DesktopTransferDto {
            transfer_request_id: Some(task.transfer_id.to_string()),
            id,
            session_id: session,
            direction: match task.direction {
                OwnerTransferDirection::Push => "push",
                OwnerTransferDirection::Pull => "pull",
            }
            .into(),
            target_path: task.target_path,
            state: if task.stop.confirmed {
                "paused"
            } else {
                "unknown"
            }
            .into(),
            transferred_bytes: task.confirmed_offset,
            measured_bytes_per_second: None,
            sent_bytes: None,
            data_path: None,
            total_bytes: Some(task.size_bytes),
            error: None,
            owner_controlled: true,
            can_continue: task.stop.confirmed && !task.expired,
            entry_kind: directory.then(|| "directory".to_owned()),
            can_retry: directory.then_some(false),
            recovered_only: true,
        };
        if let Some(index) = positions.get(&id).copied() {
            let existing = &mut rows[index];
            if existing.session_id != session {
                // The desktop has one live session. A recovered ID can be
                // reattached after reconnection but only if the original row
                // was already inactive; never replace a concurrent operation.
                if !matches!(existing.state.as_str(), "paused" | "unknown" | "suspended") {
                    continue;
                }
                *existing = row;
            } else if before.get(&id).is_some_and(|old| **old == *existing)
                && matches!(existing.state.as_str(), "paused" | "unknown" | "suspended")
            {
                row.sent_bytes = existing.sent_bytes;
                row.data_path = existing.data_path;
                row.recovered_only = existing.recovered_only;
                *existing = row;
            }
        } else if !before.contains_key(&id) && rows.len() < 100 {
            positions.insert(id, rows.len());
            rows.push(row);
        }
    }
    rows
}

impl DesktopAppCore {
    pub async fn remote_list_files(
        &self,
        caller: &str,
        path: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_list_files_for(caller, None, path, None, None)
            .await
    }
    pub(super) async fn remote_list_files_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        path: &str,
        cursor: Option<String>,
        limit: Option<u16>,
    ) -> Result<serde_json::Value, DomainError> {
        let entries = self
            .controller_for(caller, expected)?
            .file_list_page("PROJECT", path, cursor, limit)
            .await?;
        serde_json::to_value(entries)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode files"))
    }
    fn start_transfer(
        &self,
        controller: &ControllerSession,
        direction: &str,
        path: &str,
        request_id: Option<RequestId>,
    ) -> Result<TransferObservation, DomainError> {
        let mut rows = self
            .transfers
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "transfer lock poisoned"))?;
        while rows.len() >= 100 {
            let Some(pos) = rows
                .iter()
                .position(|row| matches!(row.state.as_str(), "completed" | "failed" | "cancelled"))
            else {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "too many active transfers",
                ));
            };
            rows.remove(pos);
        }
        let id = Uuid::new_v4();
        rows.push(DesktopTransferDto {
            transfer_request_id: request_id.map(|id| id.to_string()),
            id,
            session_id: controller.session_id,
            direction: direction.to_owned(),
            target_path: path.to_owned(),
            state: "preparing".to_owned(),
            transferred_bytes: 0,
            measured_bytes_per_second: None,
            sent_bytes: None,
            data_path: None,
            total_bytes: None,
            error: None,
            owner_controlled: false,
            can_continue: false,
            entry_kind: None,
            can_retry: None,
            recovered_only: false,
        });
        Ok(TransferObservation {
            rows: self.transfers.clone(),
            id,
            meter: Default::default(),
        })
    }

    fn start_owner_transfer(
        &self,
        controller: &ControllerSession,
        transfer_id: RequestId,
        direction: OwnerTransferDirection,
        local: PathBuf,
        remote: &str,
        root: &str,
    ) -> Result<(TransferObservation, OwnerTransferLease), DomainError> {
        let id = transfer_id.as_uuid();
        self.owner_transfer_controls
            .retire_other_sessions(controller.session_id);
        let lease = self
            .owner_transfer_controls
            .begin(OwnerTransferDescriptor {
                session_id: controller.session_id,
                transfer_id,
                direction,
                remote_root: root.to_owned(),
                local_path: local,
                target_path: remote.to_owned(),
            })?;
        let dir = match direction {
            OwnerTransferDirection::Push => "push",
            OwnerTransferDirection::Pull => "pull",
        };
        let mut rows = self.transfers.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
        })?;
        let index = rows.iter().position(|row| row.id == id);
        if let Some(index) = index {
            let row = &rows[index];
            if row.direction != dir
                || row.target_path != remote
                || (row.entry_kind.as_deref() == Some("directory"))
                    != (root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
                || !matches!(
                    row.state.as_str(),
                    "paused" | "suspended" | "failed" | "unknown"
                )
            {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "transfer task is not resumable",
                ));
            }
            rows.remove(index);
        }
        while rows.len() >= 100 {
            let pos = rows
                .iter()
                .position(|r| matches!(r.state.as_str(), "completed" | "failed" | "cancelled"))
                .ok_or_else(|| {
                    DomainError::new(ErrorCode::RequestConflict, "too many retained transfers")
                })?;
            let old = rows.remove(pos);
            let _ = self
                .owner_transfer_controls
                .forget(old.session_id, RequestId::from_uuid(old.id));
        }
        rows.push(DesktopTransferDto {
            transfer_request_id: Some(transfer_id.to_string()),
            id,
            session_id: controller.session_id,
            direction: dir.to_owned(),
            target_path: remote.to_owned(),
            state: "preparing".into(),
            transferred_bytes: 0,
            measured_bytes_per_second: None,
            sent_bytes: None,
            data_path: None,
            total_bytes: None,
            error: None,
            owner_controlled: true,
            can_continue: false,
            entry_kind: (root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
                .then(|| "directory".to_owned()),
            can_retry: (root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT).then_some(true),
            recovered_only: false,
        });
        Ok((
            TransferObservation {
                rows: self.transfers.clone(),
                id,
                meter: Default::default(),
            },
            lease,
        ))
    }

    fn transfer_observations(
        &self,
        session: SessionId,
    ) -> Result<Vec<DesktopTransferDto>, DomainError> {
        Ok(self
            .transfers
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
            })?
            .iter()
            .filter(|r| r.session_id == session)
            .cloned()
            .collect())
    }

    async fn list_owned_transfers(
        &self,
        controller: &ControllerSession,
    ) -> Result<Vec<DesktopTransferDto>, DomainError> {
        static RECOVERY_REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _refresh = RECOVERY_REFRESH.lock().await;
        let session = controller.session_id;
        let before = self.transfer_observations(session)?;
        let journal = self.data_dir.join("controller-pulls.sqlite");
        let inspected = controller.owner_transfer_tasks(&journal).await;
        if controller.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "session closed during transfer recovery",
            ));
        }
        let durable = match inspected {
            Ok(rows) => rows,
            // A transient recovery read failure does not invalidate actual
            // current-session progress. Preserve known receipts; never
            // reconcile their absence from an unsuccessful inspection.
            Err(_) if !before.is_empty() => return self.transfer_observations(session),
            Err(error) => return Err(error),
        };
        let mut rows = self.transfers.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
        })?;
        let next = reconcile_owner_stops(
            &rows,
            session,
            before,
            durable,
            &self.owner_transfer_controls,
        );
        // Compare before taking a mutable guard so an unchanged recovery
        // calibration does not mark the desktop transfer section dirty.
        if *rows != next {
            *rows = next;
        }
        Ok(rows
            .iter()
            .filter(|r| r.session_id == session)
            .cloned()
            .collect())
    }

    pub(super) async fn remote_transfer_list_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        refresh_recovery: bool,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let rows = if refresh_recovery {
            self.list_owned_transfers(&controller).await?
        } else {
            self.transfer_observations(controller.session_id)?
        };
        Ok(serde_json::json!(rows))
    }

    pub(super) async fn remote_transfer_control_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        operation: TransferDaemonOperation,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let transfer_id = operation.transfer_id();
        let id = transfer_id.as_uuid();
        let session = controller.session_id;
        let row = {
            let rows = self.transfers.lock().map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
            })?;
            rows.iter()
                .find(|r| r.session_id == session && r.id == id)
                .cloned()
                .ok_or_else(|| {
                    DomainError::new(
                        ErrorCode::RequestConflict,
                        "selected transfer no longer exists",
                    )
                })?
        };
        let journal = self.data_dir.join("controller-pulls.sqlite");
        let direction = if row.direction == "push" {
            OwnerTransferDirection::Push
        } else {
            OwnerTransferDirection::Pull
        };
        match operation {
            TransferDaemonOperation::Pause { .. } | TransferDaemonOperation::Cancel { .. }
                if matches!(
                    row.state.as_str(),
                    "streaming" | "preparing" | "awaiting_approval"
                ) && row.owner_controlled =>
            {
                if matches!(operation, TransferDaemonOperation::Pause { .. })
                    && row.state != "streaming"
                {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "transfer has not reached a pauseable data window",
                    ));
                }
                let intent = if matches!(operation, TransferDaemonOperation::Pause { .. }) {
                    TransferStopIntent::Pause
                } else {
                    TransferStopIntent::Cancel
                };
                match self
                    .owner_transfer_controls
                    .request(session, transfer_id, intent)?
                {
                    TransferControlReceipt::TooLate => Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "transfer is already finalizing",
                    )),
                    _ => Ok(serde_json::json!({"requested":true})),
                }
            }
            TransferDaemonOperation::Cancel { .. }
                if row.owner_controlled && row.state == "paused" =>
            {
                let stopped = controller
                    .cancel_paused_owner_transfer(&journal, transfer_id, direction)
                    .await?;
                let mut rows = self.transfers.lock().map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
                })?;
                if let Some(r) = rows
                    .iter_mut()
                    .find(|r| r.session_id == session && r.id == id && r.state == "paused")
                {
                    r.state = "cancelled".into();
                    r.recovered_only = false;
                    r.can_continue = false;
                    r.error = None;
                }
                Ok(
                    serde_json::json!({"cancelled":true,"confirmed_offset":stopped.confirmed_offset}),
                )
            }
            TransferDaemonOperation::Continue { .. }
                if row.owner_controlled && row.state == "paused" && row.can_continue =>
            {
                let task = controller
                    .owner_transfer_tasks(&journal)
                    .await?
                    .into_iter()
                    .find(|r| r.transfer_id == transfer_id && r.direction == direction)
                    .ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::RequestConflict,
                            "paused transfer receipt unavailable",
                        )
                    })?;
                let descriptor = task.descriptor(session);
                match direction {
                    OwnerTransferDirection::Push => {
                        let prepared = controller
                            .prepare_paused_owner_push(&journal, transfer_id)
                            .await?;
                        let (observation, lease) = self.start_owner_transfer(
                            &controller,
                            transfer_id,
                            direction,
                            descriptor.local_path,
                            &descriptor.target_path,
                            &descriptor.remote_root,
                        )?;
                        let result = Box::pin(controller.push_auto_observed_controlled(
                            prepared,
                            lease.control(),
                            &|p| observation.observe(p),
                        ))
                        .await;
                        if let Err(e) = &result {
                            observation.fail(e);
                        }
                        result
                    }
                    OwnerTransferDirection::Pull => {
                        let prepared = controller
                            .prepare_paused_owner_pull(&journal, transfer_id)
                            .await?;
                        let (observation, lease) = self.start_owner_transfer(
                            &controller,
                            transfer_id,
                            direction,
                            descriptor.local_path,
                            &descriptor.target_path,
                            &descriptor.remote_root,
                        )?;
                        let result = Box::pin(controller.pull_auto_observed_controlled(
                            prepared,
                            lease.control(),
                            &|p| observation.observe(p),
                        ))
                        .await;
                        if let Err(e) = &result {
                            observation.fail(e);
                        }
                        result
                    }
                }
            }
            TransferDaemonOperation::Retry { .. }
                if row.owner_controlled && row.state == "failed" =>
            {
                let descriptor = self
                    .owner_transfer_controls
                    .descriptor(session, transfer_id)
                    .ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::RequestConflict,
                            "original transfer selection unavailable",
                        )
                    })?;
                match descriptor.direction {
                    OwnerTransferDirection::Push => {
                        Box::pin(self.remote_push_auto_for_kind(
                            caller,
                            expected,
                            descriptor.local_path,
                            &descriptor.target_path,
                            &descriptor.remote_root,
                            false,
                        ))
                        .await
                    }
                    OwnerTransferDirection::Pull => {
                        Box::pin(self.remote_pull_auto_for_kind(
                            caller,
                            expected,
                            &descriptor.target_path,
                            descriptor.local_path,
                            &descriptor.remote_root,
                        ))
                        .await
                    }
                }
            }
            TransferDaemonOperation::Delete { .. }
                if matches!(row.state.as_str(), "completed" | "failed" | "cancelled") =>
            {
                self.owner_transfer_controls.forget(session, transfer_id)?;
                let mut rows = self.transfers.lock().map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
                })?;
                let pos = rows
                    .iter()
                    .position(|r| {
                        r.id == id
                            && r.session_id == session
                            && matches!(r.state.as_str(), "completed" | "failed" | "cancelled")
                    })
                    .ok_or_else(|| {
                        DomainError::new(ErrorCode::RequestConflict, "transfer is not terminal")
                    })?;
                rows.remove(pos);
                Ok(serde_json::json!({"deleted_record":true}))
            }
            _ => Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer action is unavailable in the current state",
            )),
        }
    }

    pub async fn remote_push(
        &self,
        caller: &str,
        local: PathBuf,
        remote: &str,
        preview: bool,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_for(caller, None, local, remote, preview)
            .await
    }
    pub(super) async fn remote_push_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
        preview: bool,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        if preview {
            return controller.push_file(&local, "PROJECT", remote, true).await;
        }
        let observation = self.start_transfer(&controller, "push", remote, None)?;
        let result = controller
            .push_file_observed(&local, "PROJECT", remote, false, &|p| {
                observation.observe(p)
            })
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub(super) async fn remote_push_auto_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_auto_for_kind(caller, expected, local, remote, "PROJECT", false)
            .await
    }
    pub(super) async fn remote_directory_push_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_auto_for_kind(
            caller,
            expected,
            local,
            remote,
            agentlink_protocol::DIRECTORY_TRANSFER_ROOT,
            true,
        )
        .await
    }
    async fn remote_push_auto_for_kind(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
        root: &str,
        directory_source: bool,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let journal = agentlink_application::auto_push_journal(
            &self.data_dir.join("controller-pulls.sqlite"),
        );
        let prepared = if directory_source {
            controller
                .prepare_directory_push(&local, remote, &journal)
                .await?
        } else {
            controller
                .prepare_auto_push(&local, root, remote, &journal)
                .await?
        };
        if !prepared.is_resume() {
            let rows = self.transfers.lock().map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "prior upload observation unavailable",
                )
            })?;
            let mut completed = std::collections::HashSet::new();
            for row in rows.iter().rev().filter(|row| {
                row.session_id == controller.session_id
                    && row.direction == "push"
                    && row.target_path.to_lowercase() == remote.to_lowercase()
            }) {
                let id = row
                    .transfer_request_id
                    .clone()
                    .unwrap_or_else(|| row.id.to_string());
                if row.state == "completed" {
                    completed.insert(id);
                    continue;
                }
                if !completed.contains(&id)
                    && !matches!(row.state.as_str(), "failed" | "completed" | "cancelled")
                {
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "prior upload lacks exact source receipt; verify original transfer",
                    ));
                }
            }
        }
        let (observation, lease) = self.start_owner_transfer(
            &controller,
            prepared.transfer_id(),
            OwnerTransferDirection::Push,
            prepared.local_path(),
            remote,
            root,
        )?;
        let result = controller
            .push_auto_observed_controlled(prepared, lease.control(), &|p| observation.observe(p))
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub(super) async fn remote_pull_auto_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_auto_for_kind(caller, expected, remote, local, "PROJECT")
            .await
    }
    pub(super) async fn remote_directory_pull_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_auto_for_kind(
            caller,
            expected,
            remote,
            local,
            agentlink_protocol::DIRECTORY_TRANSFER_ROOT,
        )
        .await
    }
    async fn remote_pull_auto_for_kind(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
        root: &str,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let prepared = controller
            .prepare_auto_pull(
                root,
                remote,
                &local,
                &self.data_dir.join("controller-pulls.sqlite"),
            )
            .await?;
        let (observation, lease) = self.start_owner_transfer(
            &controller,
            prepared.transfer_id(),
            OwnerTransferDirection::Pull,
            prepared.local_path(),
            remote,
            root,
        )?;
        let result = controller
            .pull_auto_observed_controlled(prepared, lease.control(), &|p| observation.observe(p))
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn remote_push_resumable(
        &self,
        caller: &str,
        local: PathBuf,
        remote: &str,
        options: agentlink_application::ResumablePush,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_resumable_for(caller, None, local, remote, options)
            .await
    }
    pub(super) async fn remote_push_resumable_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
        options: agentlink_application::ResumablePush,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let audit = self.audit.clone();
        let transfer_id = options.transfer_id;
        tokio::task::spawn_blocking(move || {
            audit.record(AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-controller".to_owned(),
                action: "transfer.request".to_owned(),
                decision: "prepared_not_confirmed".to_owned(),
                result: transfer_id.to_string(),
                at: Utc::now(),
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer receipt unavailable",
            )
        })??;
        let observation = self.start_transfer(&controller, "push", remote, Some(transfer_id))?;
        let result = controller
            .push_file_resumable_observed(&local, "PROJECT", remote, options, &|p| {
                observation.observe(p)
            })
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn remote_pull_resumable(
        &self,
        caller: &str,
        remote: &str,
        local: PathBuf,
        options: agentlink_application::ResumablePull,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_resumable_for(caller, None, remote, local, options)
            .await
    }
    pub(super) async fn remote_pull_resumable_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
        options: agentlink_application::ResumablePull,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let audit = self.audit.clone();
        let transfer_id = options.transfer_id;
        tokio::task::spawn_blocking(move || {
            audit.record(AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-controller".to_owned(),
                action: "pull.request".to_owned(),
                decision: "prepared_not_confirmed".to_owned(),
                result: transfer_id.to_string(),
                at: Utc::now(),
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "local pull receipt unavailable")
        })??;
        let observation = self.start_transfer(&controller, "pull", remote, Some(transfer_id))?;
        let result = controller
            .pull_file_resumable(
                "PROJECT",
                remote,
                &local,
                &self.data_dir.join("controller-pulls.sqlite"),
                options,
                &|p| observation.observe(p),
            )
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn local_pull_receipts(
        &self,
        caller: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.guard.verify_caller(caller)?;
        let journal = self.data_dir.join("controller-pulls.sqlite");
        tokio::task::spawn_blocking(move || {
            let rows = agentlink_application::local_pull_receipts(&journal)?;
            serde_json::to_value(rows).map_err(|_| {
                DomainError::new(
                    ErrorCode::InternalError,
                    "cannot serialize local pull receipts",
                )
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "local pull inspection unavailable")
        })?
    }
    pub async fn discard_local_pull(&self, caller: &str, id: RequestId) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let journal = self.data_dir.join("controller-pulls.sqlite");
        tokio::task::spawn_blocking(move || agentlink_application::discard_local_pull(&journal, id))
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "local pull discard unavailable")
            })?
    }
    pub async fn remote_pull(
        &self,
        caller: &str,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_for(caller, None, remote, local).await
    }
    pub(super) async fn remote_pull_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let observation = self.start_transfer(&controller, "pull", remote, None)?;
        let result = controller
            .pull_file_profiled("PROJECT", remote, &local, &|p| observation.observe(p))
            .await;
        match result {
            Ok((size, sha256, performance)) => {
                Ok(serde_json::json!({"size_bytes":size,"sha256":sha256,"performance":performance}))
            }
            Err(e) => {
                observation.fail(&e);
                Err(e)
            }
        }
    }
    pub async fn local_transfer_receipts(
        &self,
        caller: &str,
    ) -> Result<Vec<agentlink_application::LocalTransferReceipt>, DomainError> {
        let Some((root, db)) = self.local_receipt_paths(caller)? else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || {
            agentlink_application::local_transfer_receipts(&root, &db)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer inspection unavailable",
            )
        })?
    }
    pub async fn discard_local_transfer(
        &self,
        caller: &str,
        id: RequestId,
    ) -> Result<(), DomainError> {
        let (root, db) = self
            .local_receipt_paths(caller)?
            .ok_or_else(|| DomainError::invalid_argument("no local retained transfer journal"))?;
        tokio::task::spawn_blocking(move || {
            agentlink_application::discard_local_transfer(&root, &db, id)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer cleanup unconfirmed",
            )
        })?
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn retired_recovery_rows_do_not_resurrect_or_overwrite_newer_progress(
    ) -> Result<(), DomainError> {
        let session = SessionId::new();
        let make = |recovered_only| DesktopTransferDto {
            transfer_request_id: None,
            id: Uuid::new_v4(),
            session_id: session,
            direction: "pull".into(),
            target_path: "test.bin".into(),
            state: "paused".into(),
            transferred_bytes: 48,
            measured_bytes_per_second: None,
            sent_bytes: None,
            data_path: None,
            total_bytes: Some(64),
            error: None,
            owner_controlled: true,
            can_continue: true,
            entry_kind: None,
            can_retry: None,
            recovered_only,
        };
        let before = vec![make(true), make(false), make(false)];
        let mut current = before.clone();
        current[2].state = "completed".into();
        current[2].transferred_bytes = 64;
        let result = reconcile_owner_stops(
            &current,
            session,
            before,
            vec![],
            &agentlink_application::OwnerTransferControls::default(),
        );
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].state, "unknown");
        assert_eq!(result[0].transferred_bytes, 48);
        assert!(!result[0].can_continue);
        assert_eq!(result[1].state, "completed");
        assert_eq!(result[1].transferred_bytes, 64);
        Ok(())
    }
}
