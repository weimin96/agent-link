use super::*;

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

pub(super) async fn transfer_list(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(_) => match state.transfers.list(session_id) {
            Ok(rows) => DaemonMessage::Ok {
                data: serde_json::json!(rows),
            },
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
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
    let s = match state.get_session(session_id).await {
        Ok(s) => s,
        Err(e) => return err_msg(e),
    };
    let journal = agentlink_application::auto_push_journal(&state.pull_journal);
    let prepared = match s.prepare_auto_push(&local, &root, &remote, &journal).await {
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
    let observation = match state
        .start_transfer(&s, "push", &remote, Some(prepared.transfer_id()))
        .await
    {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let result = s
        .push_auto_observed(prepared, &|p| observation.observe(p))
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
    let observation = match state
        .start_transfer(&s, "pull", &remote, Some(prepared.transfer_id()))
        .await
    {
        Ok(v) => v,
        Err(e) => return err_msg(e),
    };
    let result = s
        .pull_auto_observed(prepared, &|p| observation.observe(p))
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
            if state == "completed" {
                resolved.insert(key);
                continue;
            }
            if resolved.contains(&key) {
                continue;
            }
            if !matches!(state.as_str(), "completed" | "failed") {
                return true;
            }
        }
    }
    false
}
