use super::*;
pub(super) async fn connectivity(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(session) => match crate::connectivity::peer_receipt(&session).await {
            Ok(r) => DaemonMessage::Ok {
                data: serde_json::json!(r),
            },
            Err(e) => err_msg(e),
        },
        Err(e) => err_msg(e),
    }
}

pub(super) async fn info(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.get_session(session_id).await {
        Ok(s) => match s.query_info().await {
            Ok(info) => {
                let snapshot = info.clone();
                let id = s.target_device_id;
                let key = s.authenticated_target_key();
                let book = state.device_book.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || book.update_info(id, key, &snapshot)).await,
                    Ok(Ok(()))
                ) {
                    eprintln!("local device metadata not confirmed");
                }
                DaemonMessage::Ok {
                    data: serde_json::json!(info),
                }
            }
            Err(err) => err_msg(err),
        },
        Err(err) => err_msg(err),
    }
}

pub(super) async fn history_forget(state: &DaemonState, session_id: SessionId) -> DaemonMessage {
    match state.sessions.lookup(session_id) {
        Ok(Some(session)) if !session.is_closed() => {
            return err_msg(DomainError::new(
                ErrorCode::RequestConflict,
                "stop the session before forgetting local history",
            ))
        }
        Ok(_) => {}
        Err(e) => return err_msg(e),
    }
    let Some(history) = state.history.clone() else {
        return err_msg(DomainError::new(
            ErrorCode::StateUnknown,
            "local controller history unavailable",
        ));
    };
    local_receipt_result(
        tokio::task::spawn_blocking(move || history.forget_session(session_id)).await,
    )
}

pub(super) async fn history_list(
    state: &DaemonState,
    device_id: Option<DeviceId>,
    session_id: Option<SessionId>,
) -> DaemonMessage {
    let Some(history) = state.history.clone() else {
        return err_msg(DomainError::new(
            ErrorCode::StateUnknown,
            "local controller history unavailable",
        ));
    };
    local_receipt_result(
        tokio::task::spawn_blocking(move || history.list(device_id, session_id)).await,
    )
}

pub(super) async fn device_list(state: &DaemonState) -> DaemonMessage {
    let active = match state.sessions.list_live() {
        Ok(rows) => rows
            .into_iter()
            .map(|s| (s.target_device_id, s.session_id))
            .collect::<Vec<_>>(),
        Err(e) => return err_msg(e),
    };
    match state.device_book.list(&active) {
        Ok(rows) => DaemonMessage::Ok {
            data: serde_json::json!(rows),
        },
        Err(e) => err_msg(e),
    }
}

pub(super) async fn bind_device(
    state: &DaemonState,
    session_id: SessionId,
    label: Option<String>,
) -> DaemonMessage {
    let _guard = state.device_admin_gate.lock().await;
    let session = match state.get_session(session_id).await {
        Ok(s) => s,
        Err(e) => return err_msg(e),
    };
    let book = state.device_book.clone();
    let id = session.target_device_id;
    let key = session.authenticated_target_key();
    local_receipt_result(tokio::task::spawn_blocking(move || book.bind(id, key, label)).await)
}

pub(super) async fn unbind_device(state: &DaemonState, device_id: DeviceId) -> DaemonMessage {
    let _guard = state.device_admin_gate.lock().await;
    let live = match state.sessions.list_live() {
        Ok(rows) => rows,
        Err(e) => return err_msg(e),
    };
    if live.iter().any(|s| s.target_device_id == device_id) {
        return err_msg(DomainError::new(
            ErrorCode::RequestConflict,
            "stop this device's active sessions before unbinding",
        ));
    }
    let book = state.device_book.clone();
    match tokio::task::spawn_blocking(move || book.unbind(device_id)).await {
        Ok(Ok(())) => match state.peer_registry.forget_verified_peer(device_id) {
            Ok(()) => DaemonMessage::Ok {
                data: serde_json::Value::Null,
            },
            Err(e) => err_msg(e),
        },
        result => local_receipt_result(result),
    }
}
