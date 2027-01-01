use super::*;
use agentlink_application::{
    OwnerTransferDescriptor, OwnerTransferDirection, OwnerTransferLease, TransferControlReceipt,
    TransferStopIntent,
};

pub(super) async fn file_list(
    state: &DaemonState,
    cursor: Option<String>,
    limit: Option<u16>,
    session_id: SessionId,
    root_id: String,
    path: String,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.file_list_page(&root_id, &path, cursor, limit).await {
            Ok(entries) => DaemonMessage::Ok {
                data: serde_json::json!(entries),
            },
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn transfer_list(
    state: &DaemonState,
    session_id: SessionId,
    refresh_recovery: bool,
) -> DaemonMessage {
    let session = match state.get_session(session_id).await {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    if refresh_recovery {
        // Serialize recovery reconciliation, never hold the observation lock
        // across disk I/O. Progress observation and authorization remain live.
        static RECOVERY_REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _refresh = RECOVERY_REFRESH.lock().await;
        let before = match state.transfers.list(session_id) {
            Ok(rows) => rows,
            Err(e) => return err_msg(e),
        };
        let inspected = session.owner_transfer_tasks(&state.pull_journal).await;
        if session.is_closed() {
            return err_msg(DomainError::new(
                ErrorCode::SessionExpired,
                "session closed during transfer recovery",
            ));
        }
        match inspected {
            Ok(tasks) => {
                if let Err(e) = state.transfers.sync_owner_stops(
                    session_id,
                    before,
                    tasks,
                    &state.owner_transfer_controls,
                ) {
                    return err_msg(e);
                }
            }
            Err(_) if !before.is_empty() => {} // retain known observations on failed recovery inspection
            Err(e) => {
                return err_msg(e);
            }
        }
    }
    match state.transfers.list(session_id) {
        Ok(rows) => DaemonMessage::Ok {
            data: serde_json::json!(rows),
        },
        Err(e) => err_msg(e),
    }
}

async fn start_owner_task(
    state: &DaemonState,
    session: &ControllerSession,
    id: RequestId,
    direction: OwnerTransferDirection,
    local: PathBuf,
    remote: &str,
    root: &str,
) -> Result<
    (
        crate::daemon_transfer_index::Observation,
        OwnerTransferLease,
    ),
    DomainError,
> {
    let lease = state
        .owner_transfer_controls
        .begin(OwnerTransferDescriptor {
            session_id: session.session_id,
            transfer_id: id,
            direction,
            remote_root: root.to_owned(),
            local_path: local,
            target_path: remote.to_owned(),
        })?;
    let dir = match direction {
        OwnerTransferDirection::Push => "push",
        OwnerTransferDirection::Pull => "pull",
    };
    let observation = state.transfers.start_owner(
        session.session_id,
        dir,
        remote,
        id,
        &state.owner_transfer_controls,
        root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT,
    )?;
    state.transfer_history(session, &observation).await;
    Ok((observation, lease))
}

pub(super) async fn transfer_control(
    state: &DaemonState,
    session_id: SessionId,
    operation: TransferDaemonOperation,
) -> DaemonMessage {
    let session = match state.get_session(session_id).await {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let id = operation.transfer_id();
    let row = match state.transfers.get(session_id, id) {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let direction = if row.direction == "push" {
        OwnerTransferDirection::Push
    } else {
        OwnerTransferDirection::Pull
    };
    let not_available = || {
        DomainError::new(
            ErrorCode::RequestConflict,
            "selected transfer action unavailable",
        )
    };
    if matches!(operation, TransferDaemonOperation::Retry { .. })
        && row.owner_controlled
        && row.state == "failed"
    {
        let Some(descriptor) = state.owner_transfer_controls.descriptor(session_id, id) else {
            return err_msg(not_available());
        };
        return match descriptor.direction {
            OwnerTransferDirection::Push => {
                Box::pin(file_push_auto(
                    state,
                    session_id,
                    descriptor.local_path,
                    descriptor.remote_root,
                    descriptor.target_path,
                ))
                .await
            }
            OwnerTransferDirection::Pull => {
                Box::pin(file_pull_auto(
                    state,
                    session_id,
                    descriptor.remote_root,
                    descriptor.target_path,
                    descriptor.local_path,
                ))
                .await
            }
        };
    }
    let result: Result<serde_json::Value, DomainError> = async {
        match operation {
            TransferDaemonOperation::Pause { .. } | TransferDaemonOperation::Cancel { .. }
                if row.owner_controlled
                    && matches!(row.state, "preparing" | "awaiting_approval" | "streaming") =>
            {
                let intent = if matches!(operation, TransferDaemonOperation::Pause { .. }) {
                    if row.state != "streaming" {
                        return Err(not_available());
                    }
                    TransferStopIntent::Pause
                } else {
                    TransferStopIntent::Cancel
                };
                match state
                    .owner_transfer_controls
                    .request(session_id, id, intent)?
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
                let result = session
                    .cancel_paused_owner_transfer(&state.pull_journal, id, direction)
                    .await?;
                state.transfers.mark_paused_cancelled(session_id, id)?;
                if let Ok(cancelled) = state.transfers.get(session_id, id) {
                    state.transfer_history_row(&session, cancelled).await;
                }
                Ok(serde_json::json!({"cancelled":true,"confirmed_offset":result.confirmed_offset}))
            }
            TransferDaemonOperation::Continue { .. }
                if row.owner_controlled && row.state == "paused" && row.can_continue =>
            {
                let task = session
                    .owner_transfer_tasks(&state.pull_journal)
                    .await?
                    .into_iter()
                    .find(|r| r.transfer_id == id && r.direction == direction)
                    .ok_or_else(not_available)?;
                let descriptor = task.descriptor(session_id);
                match direction {
                    OwnerTransferDirection::Push => {
                        let prepared = session
                            .prepare_paused_owner_push(&state.pull_journal, id)
                            .await?;
                        let (observation, lease) = start_owner_task(
                            state,
                            &session,
                            id,
                            direction,
                            descriptor.local_path,
                            &descriptor.target_path,
                            &descriptor.remote_root,
                        )
                        .await?;
                        let result = Box::pin(session.push_auto_observed_controlled(
                            prepared,
                            lease.control(),
                            &|p| observation.observe(p),
                        ))
                        .await;
                        if let Err(e) = &result {
                            observation.fail(e);
                        }
                        state.transfer_history(&session, &observation).await;
                        result
                    }
                    OwnerTransferDirection::Pull => {
                        let prepared = session
                            .prepare_paused_owner_pull(&state.pull_journal, id)
                            .await?;
                        let (observation, lease) = start_owner_task(
                            state,
                            &session,
                            id,
                            direction,
                            descriptor.local_path,
                            &descriptor.target_path,
                            &descriptor.remote_root,
                        )
                        .await?;
                        let result = Box::pin(session.pull_auto_observed_controlled(
                            prepared,
                            lease.control(),
                            &|p| observation.observe(p),
                        ))
                        .await;
                        if let Err(e) = &result {
                            observation.fail(e);
                        }
                        state.transfer_history(&session, &observation).await;
                        result
                    }
                }
            }
            TransferDaemonOperation::Delete { .. }
                if matches!(row.state, "completed" | "failed" | "cancelled") =>
            {
                state.owner_transfer_controls.forget(session_id, id)?;
                state.transfers.delete_terminal(session_id, id)?;
                Ok(serde_json::json!({"deleted_record":true}))
            }
            _ => Err(not_available()),
        }
    }
    .await;
    match result {
        Ok(data) => DaemonMessage::Ok { data },
        Err(e) => err_msg(e),
    }
}

pub(super) async fn local_pull_receipts(state: &DaemonState) -> DaemonMessage {
    let journal = state.pull_journal.clone();
    local_receipt_result(
        tokio::task::spawn_blocking(move || agentlink_application::local_pull_receipts(&journal))
            .await,
    )
}

pub(super) async fn discard_local_pull(
    state: &DaemonState,
    transfer_id: RequestId,
) -> DaemonMessage {
    let journal = state.pull_journal.clone();
    local_receipt_result(
        tokio::task::spawn_blocking(move || {
            agentlink_application::discard_local_pull(&journal, transfer_id)
        })
        .await,
    )
}

pub(super) async fn file_push_resumable(
    state: &DaemonState,
    session_id: SessionId,
    local_file: PathBuf,
    root_id: String,
    to: String,
    options: agentlink_application::ResumablePush,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            let observation = match state
                .start_transfer(&s, "push", &to, Some(options.transfer_id))
                .await
            {
                Ok(v) => v,
                Err(e) => return err_msg(e),
            };
            let result = s
                .push_file_resumable_observed(&local_file, &root_id, &to, options, &|p| {
                    observation.observe(p)
                })
                .await;
            match result {
                Ok(data) => {
                    state.transfer_history(&s, &observation).await;
                    DaemonMessage::Ok { data }
                }
                Err(e) => {
                    observation.fail(&e);
                    state.transfer_history(&s, &observation).await;
                    err_msg(e)
                }
            }
        }
        Err(err) => err_msg(err),
    }
}

pub(super) async fn file_push(
    state: &DaemonState,
    session_id: SessionId,
    local_file: PathBuf,
    root_id: String,
    to: String,
    dry_run: bool,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            if dry_run {
                return match s.push_file(&local_file, &root_id, &to, true).await {
                    Ok(data) => DaemonMessage::Ok { data },
                    Err(e) => err_msg(e),
                };
            }
            let observation = match state.start_transfer(&s, "push", &to, None).await {
                Ok(v) => v,
                Err(e) => return err_msg(e),
            };
            match s
                .push_file_observed(&local_file, &root_id, &to, false, &|p| {
                    observation.observe(p)
                })
                .await
            {
                Ok(data) => {
                    state.transfer_history(&s, &observation).await;
                    DaemonMessage::Ok { data }
                }
                Err(e) => {
                    observation.fail(&e);
                    state.transfer_history(&s, &observation).await;
                    err_msg(e)
                }
            }
        }
        Err(err) => err_msg(err),
    }
}

pub(super) async fn file_pull_resumable(
    state: &DaemonState,
    session_id: SessionId,
    root_id: String,
    from: String,
    to: PathBuf,
    options: agentlink_application::ResumablePull,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            let observation = match state
                .start_transfer(&s, "pull", &from, Some(options.transfer_id))
                .await
            {
                Ok(v) => v,
                Err(e) => return err_msg(e),
            };
            match s
                .pull_file_resumable(&root_id, &from, &to, &state.pull_journal, options, &|p| {
                    observation.observe(p)
                })
                .await
            {
                Ok(data) => {
                    state.transfer_history(&s, &observation).await;
                    DaemonMessage::Ok { data }
                }
                Err(e) => {
                    observation.fail(&e);
                    state.transfer_history(&s, &observation).await;
                    err_msg(e)
                }
            }
        }
        Err(err) => err_msg(err),
    }
}

pub(super) async fn file_pull(
    state: &DaemonState,
    session_id: SessionId,
    root_id: String,
    from: String,
    to: PathBuf,
) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => {
            let observation = match state.start_transfer(&s, "pull", &from, None).await {
                Ok(v) => v,
                Err(e) => return err_msg(e),
            };
            match s
                .pull_file_profiled(&root_id, &from, &to, &|p| observation.observe(p))
                .await
            {
                Ok((size_bytes, sha256, performance)) => {
                    state.transfer_history(&s, &observation).await;
                    DaemonMessage::Ok {
                        data: serde_json::json!({"from":from,"to":to,"size_bytes":size_bytes,"sha256":sha256,"performance":performance}),
                    }
                }
                Err(e) => {
                    observation.fail(&e);
                    state.transfer_history(&s, &observation).await;
                    err_msg(e)
                }
            }
        }
        Err(err) => err_msg(err),
    }
}

/// Select the exact owner-local immutable receipt before publishing a transfer row.
pub(super) async fn file_push_auto(
    state: &DaemonState,
    session_id: SessionId,
    local: PathBuf,
    root: String,
    remote: String,
) -> DaemonMessage {
    Box::pin(file_push_auto_kind(
        state, session_id, local, root, remote, false,
    ))
    .await
}
pub(super) async fn file_push_directory_auto(
    state: &DaemonState,
    session_id: SessionId,
    source: PathBuf,
    remote: String,
) -> DaemonMessage {
    Box::pin(file_push_auto_kind(
        state,
        session_id,
        source,
        agentlink_protocol::DIRECTORY_TRANSFER_ROOT.into(),
        remote,
        true,
    ))
    .await
}
async fn file_push_auto_kind(
    state: &DaemonState,
    session_id: SessionId,
    local: PathBuf,
    root: String,
    remote: String,
    directory_source: bool,
) -> DaemonMessage {
    let s = match state.get_session(session_id).await {
        Ok(s) => s,
        Err(e) => return err_msg(e),
    };
    let journal = agentlink_application::auto_push_journal(&state.pull_journal);
    let preparation = if directory_source {
        s.prepare_directory_push(&local, &remote, &journal).await
    } else {
        s.prepare_auto_push(&local, &root, &remote, &journal).await
    };
    let prepared = match preparation {
        Ok(p) => p,
        Err(e) => return err_msg(e),
    };
    // Legacy history cannot prove a source version, but an observed unfinished
    // write to this destination is positive evidence against a fresh offer.
    // Only the durable modern receipt can authorize an automatic resume.
    if !prepared.is_resume() {
        if let Some(history) = state.history.clone() {
            let device = s.target_device_id;
            let path = remote.to_lowercase();
            let view =
                match tokio::task::spawn_blocking(move || history.list(Some(device), None)).await {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => return err_msg(e),
                    Err(_) => {
                        return err_msg(DomainError::new(
                            ErrorCode::StateUnknown,
                            "prior upload observation unavailable",
                        ))
                    }
                };
            if unresolved_legacy_upload(&view, &path) {
                return err_msg(DomainError::new(
                    ErrorCode::StateUnknown,
                    "prior upload lacks exact source receipt; verify original transfer",
                ));
            }
        }
    }
    let (observation, lease) = match start_owner_task(
        state,
        &s,
        prepared.transfer_id(),
        OwnerTransferDirection::Push,
        prepared.local_path(),
        &remote,
        &root,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let result = Box::pin(
        s.push_auto_observed_controlled(prepared, lease.control(), &|p| observation.observe(p)),
    )
    .await;
    if let Err(e) = &result {
        observation.fail(e);
    }
    state.transfer_history(&s, &observation).await;
    match result {
        Ok(data) => DaemonMessage::Ok { data },
        Err(e) => err_msg(e),
    }
}
pub(super) async fn file_pull_auto(
    state: &DaemonState,
    session_id: SessionId,
    root: String,
    remote: String,
    local: PathBuf,
) -> DaemonMessage {
    let s = match state.get_session(session_id).await {
        Ok(s) => s,
        Err(e) => return err_msg(e),
    };
    let prepared = match s
        .prepare_auto_pull(&root, &remote, &local, &state.pull_journal)
        .await
    {
        Ok(p) => p,
        Err(e) => return err_msg(e),
    };
    let (observation, lease) = match start_owner_task(
        state,
        &s,
        prepared.transfer_id(),
        OwnerTransferDirection::Pull,
        prepared.local_path(),
        &remote,
        &root,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let result = s
        .pull_auto_observed_controlled(prepared, lease.control(), &|p| observation.observe(p))
        .await;
    if let Err(e) = &result {
        observation.fail(e);
    }
    state.transfer_history(&s, &observation).await;
    match result {
        Ok(data) => DaemonMessage::Ok { data },
        Err(e) => err_msg(e),
    }
}

fn unresolved_legacy_upload(view: &crate::controller_history::HistoryView, path: &str) -> bool {
    let mut resolved = std::collections::HashSet::new();
    // History receipts are ordered newest first. A later exact completion is
    // sufficient to settle the older same original ID, not different requests.
    for row in &view.receipts {
        if let HistoryPayload::Transfer {
            id,
            transfer_id,
            direction,
            relative_path,
            state,
            ..
        } = &row.payload
        {
            if direction != "push" || relative_path.to_lowercase() != path {
                continue;
            }
            let key = transfer_id.unwrap_or(*id);
            if matches!(state.as_str(), "completed" | "cancelled") {
                resolved.insert(key);
                continue;
            }
            if resolved.contains(&key) {
                continue;
            }
            if !matches!(state.as_str(), "completed" | "failed" | "cancelled") {
                return true;
            }
        }
    }
    false
}
