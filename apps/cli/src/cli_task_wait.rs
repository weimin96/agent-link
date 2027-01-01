//! CLI receipt and observation contract: dispatch acceptance is not execution success.
use crate::print_json_ok;
use agentlink_cli::daemon::{send_daemon_request, DaemonRequest};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId, TaskState};
use agentlink_protocol::{TaskAcceptedBody, TaskStatusBody};
use std::{path::Path, process::ExitCode, time::Duration};

pub(crate) fn print_action_receipt(
    json: bool,
    request: RequestId,
    status: &TaskStatusBody,
    phase: &str,
    error: Option<&DomainError>,
) -> ExitCode {
    let data = serde_json::json!({
        "task_id":status.task_id, "state":status.state, "exit_code":status.exit_code,
        "phase":phase, "request_id":request,"evidence":status.evidence
    });
    if let Some(err) = error {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "schema_version":1,"ok":false,"request_id":request,"data":data,
                    "error":{"code":err.code(),"retryable":err.retryable(),"message":err.message()}
                })
            );
        } else {
            eprintln!(
                "Task {} ({:?}): {}",
                status.task_id,
                status.state,
                err.message()
            );
        }
        ExitCode::from(err.exit_code())
    } else {
        if json {
            print_json_ok(request, data);
        } else {
            println!("{data}");
        }
        ExitCode::SUCCESS
    }
}

pub(crate) async fn action_receipt(
    socket: &Path,
    session_id: SessionId,
    request_id: RequestId,
    accepted: TaskAcceptedBody,
    detach: bool,
    timeout_secs: Option<u64>,
    json: bool,
) -> ExitCode {
    let task_id = accepted.task_id;
    let mut last = TaskStatusBody {
        task_id,
        state: accepted.state,
        exit_code: None,
        evidence: None,
    };
    if detach {
        return print_action_receipt(json, request_id, &last, "accepted", None);
    }
    eprintln!("任务已受理: {task_id}，等待终态");
    let observe = async {
        loop {
            let value = send_daemon_request(
                socket,
                &DaemonRequest::TaskStatus {
                    session_id,
                    task_id,
                },
            )
            .await?;
            let status: TaskStatusBody = serde_json::from_value(value).map_err(|_| {
                DomainError::new(ErrorCode::ProtocolViolation, "invalid task status receipt")
            })?;
            if status.task_id != task_id
                || status
                    .evidence
                    .as_ref()
                    .is_some_and(|e| e.request_id != request_id)
            {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "task status identity mismatch",
                ));
            }
            last = status;
            if last.state.is_terminal() || last.state == TaskState::Unknown {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    let timeout = async {
        if let Some(secs) = timeout_secs {
            tokio::time::sleep(Duration::from_secs(secs)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    let observation = tokio::select! {
        biased;
        outcome = observe => outcome,
        _ = tokio::signal::ctrl_c() => Err(DomainError::new(
            ErrorCode::StateUnknown,"local wait interrupted; task was not cancelled; query the original task")),
        _ = timeout => Err(DomainError::new(
            ErrorCode::Timeout,"task wait expired; task was not cancelled; query the original task")),
    };
    if let Err(error) = observation {
        return print_action_receipt(json, request_id, &last, "waiting", Some(&error));
    }
    let outcome_error = match last.state {
        TaskState::Succeeded if last.exit_code == Some(0) => None,
        TaskState::Succeeded | TaskState::Unknown => Some(DomainError::new(
            ErrorCode::StateUnknown,
            "task outcome not confirmed",
        )),
        TaskState::Denied => Some(DomainError::new(ErrorCode::PermissionDenied, "task denied")),
        TaskState::Expired => Some(DomainError::new(ErrorCode::SessionExpired, "task expired")),
        TaskState::Failed | TaskState::Cancelled => Some(DomainError::new(
            ErrorCode::RemoteExecutionFailed,
            "task did not succeed",
        )),
        _ => Some(DomainError::new(
            ErrorCode::StateUnknown,
            "task outcome not confirmed",
        )),
    };
    let phase = if last.state.is_terminal() {
        "terminal"
    } else {
        "waiting"
    };
    print_action_receipt(json, request_id, &last, phase, outcome_error.as_ref())
}
