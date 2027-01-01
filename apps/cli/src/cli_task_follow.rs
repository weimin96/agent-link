//! Bounded, cursor-driven CLI log following. A disconnected observer never cancels a task.
use devbridge_cli::daemon::{send_daemon_request, DaemonRequest};
use devbridge_domain::{DomainError, ErrorCode, SessionId, TaskId, TaskState};
use devbridge_protocol::{TaskLogsResponseBody, TaskStatusBody};
use devbridge_storage::TaskEvent;
use std::{
    io::{self, Write},
    path::PathBuf,
    time::Duration,
};

#[derive(Clone)]
pub(crate) enum FollowSource {
    Local(PathBuf),
    Remote { socket: PathBuf, session: SessionId },
}

fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "task log cursor or identity invalid",
    )
}

impl FollowSource {
    async fn status(&self, task_id: TaskId) -> Result<TaskState, DomainError> {
        match self {
            Self::Remote { socket, session } => {
                let body: TaskStatusBody = serde_json::from_value(
                    send_daemon_request(
                        socket,
                        &DaemonRequest::TaskStatus {
                            session_id: *session,
                            task_id,
                        },
                    )
                    .await?,
                )
                .map_err(|_| invalid())?;
                if body.task_id != task_id {
                    return Err(invalid());
                }
                Ok(body.state)
            }
            Self::Local(db) => {
                let db = db.clone();
                tokio::task::spawn_blocking(move || {
                    crate::open_local_task_store(&db)?
                        .get_task(task_id)?
                        .map(|r| r.state)
                        .ok_or_else(|| DomainError::invalid_argument("task not found"))
                })
                .await
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "local task status unavailable")
                })?
            }
        }
    }
    async fn page(
        &self,
        task_id: TaskId,
        offset: u64,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<TaskLogsResponseBody, DomainError> {
        match self {
            Self::Remote { socket, session } => serde_json::from_value(
                send_daemon_request(
                    socket,
                    &DaemonRequest::TaskLogs {
                        session_id: *session,
                        task_id,
                        offset,
                        limit,
                        after_seq,
                    },
                )
                .await?,
            )
            .map_err(|_| invalid()),
            Self::Local(db) => {
                let db = db.clone();
                tokio::task::spawn_blocking(move || {
                    let store = crate::open_local_task_store(&db)?;
                    if store.get_task(task_id)?.is_none() {
                        return Err(DomainError::invalid_argument("task not found"));
                    }
                    let mut result = TaskLogsResponseBody {
                        task_id,
                        offset,
                        next_offset: offset,
                        total_output_bytes: None,
                        truncated: false,
                        data: String::new(),
                        events_json: vec![],
                        search: None,
                    };
                    if let Some(seq) = after_seq {
                        for event in store.read_events_after(task_id, seq, limit)? {
                            result
                                .events_json
                                .push(serde_json::to_string(&event).map_err(|_| invalid())?);
                        }
                    } else {
                        let page = store.read_output_page(task_id, offset, limit)?;
                        result.offset = page.offset;
                        result.next_offset = page.next_offset;
                        result.total_output_bytes = Some(page.total_bytes);
                        result.truncated = page.truncated;
                        result.data = page.data;
                    }
                    Ok(result)
                })
                .await
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "local task logs unavailable")
                })?
            }
        }
    }
}

pub(crate) async fn follow(
    source: FollowSource,
    task_id: TaskId,
    mut offset: u64,
    mut after_seq: Option<i64>,
    limit: usize,
) -> Result<(), DomainError> {
    let work = async {
        loop {
            // Query before draining: a terminal snapshot plus empty later page
            // confirms there is no more output from that task.
            let state = source.status(task_id).await?;
            let page = source.page(task_id, offset, limit, after_seq).await?;
            if page.task_id != task_id {
                return Err(invalid());
            }
            let advanced = if let Some(ref mut seq) = after_seq {
                let mut events = Vec::with_capacity(page.events_json.len());
                let mut cursor = *seq;
                for line in &page.events_json {
                    let event: TaskEvent = serde_json::from_str(line).map_err(|_| invalid())?;
                    if event.task_id != task_id || event.seq <= cursor {
                        return Err(invalid());
                    }
                    cursor = event.seq;
                    events.push(event);
                }
                for event in &events {
                    println!("{}", serde_json::to_string(event).map_err(|_| invalid())?);
                }
                *seq = cursor;
                !events.is_empty()
            } else {
                if page.offset < offset
                    || page.next_offset < page.offset
                    || (!page.data.is_empty() && page.next_offset <= offset)
                {
                    return Err(invalid());
                }
                if page.data.is_empty()
                    && page
                        .total_output_bytes
                        .is_some_and(|end| page.next_offset < end)
                {
                    return Err(invalid());
                }
                let advanced = page.next_offset > offset;
                offset = page.next_offset;
                print!("{}", page.data);
                if page.truncated {
                    eprintln!("Task {task_id}: output was truncated by target policy");
                }
                advanced
            };
            io::stdout().flush().map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "log output unavailable")
            })?;
            if !advanced {
                if state.is_terminal() {
                    return Ok(());
                }
                if state == TaskState::Unknown {
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "task outcome unknown; logs drained to last confirmed cursor",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    tokio::select! {
        result=work=>result,
        _=tokio::signal::ctrl_c()=>Err(DomainError::new(ErrorCode::StateUnknown,"log follow interrupted locally; task not cancelled")),
    }
}
