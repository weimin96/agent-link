use super::*;
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[cfg(unix)]
#[tokio::test]
async fn assistance_case_incomplete_workflow_no_replay_and_foreign_journal_rejected() -> TestResult
{
    use crate::workflow_runner::{WorkflowStepEvidence, WorkflowVerificationState};
    use agentlink_protocol::{WorkflowPlan, WorkflowStep};
    use std::io::Write;
    use std::os::unix::fs::{symlink, OpenOptionsExt};
    let root = crate::test_support::PrivateTempDir::new()?;
    let parent = root.path().to_path_buf();
    let plan_id = RequestId::new();
    let session = SessionId::new();
    let device = DeviceId::new();
    let request = RequestId::new();
    let plan = WorkflowPlan {
        plan_id,
        title: "owner-local title, not part of case".into(),
        steps: vec![WorkflowStep {
            request_id: request,
            action_name: "fixture-action".into(),
            wait_seconds: 10,
        }],
    };
    let path = crate::workflow_store::allocate_journal(parent.clone(), plan_id).await?;
    let mut fd = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    // The controller crashed between durable events; the unterminated tail is not a receipt.
    writeln!(
        fd,
        "{}",
        serde_json::json!({"state":"review_pending","session_id":session,"target_device_id":device,"target_fingerprint":"SYNTHETIC","plan_sha256":plan.digest()?,"plan":plan})
    )?;
    write!(fd, "{{\"state\":\"dispatch_intent\"")?;
    fd.sync_all()?;
    drop(fd);
    let read = |p, s, d, f: &str| case_workflow_history(parent.clone(), p, s, d, f.to_owned());
    let h = read(plan_id, session, device, "SYNTHETIC").await?;
    assert_eq!(h.consistency, WorkflowVerificationState::Incomplete);
    assert_eq!(h.steps.len(), 1);
    assert_eq!(h.steps[0].request_id, request);
    assert_eq!(
        h.steps[0].historical_evidence,
        WorkflowStepEvidence::Unknown
    );
    assert_eq!(
        h.steps[0].next_review,
        crate::workflow_runner::CaseStepGuidance::ReconcileOriginalReceipt
    );
    assert!(!serde_json::to_string(&h)?.contains("fixture-action"));
    assert!(!serde_json::to_string(&h)?.contains("owner-local"));
    for (s, d, f) in [
        (SessionId::new(), device, "SYNTHETIC"),
        (session, DeviceId::new(), "SYNTHETIC"),
        (session, device, "OTHER"),
    ] {
        assert_eq!(
            read(plan_id, s, d, f)
                .await
                .err()
                .ok_or("foreign journal accepted")?
                .code(),
            ErrorCode::PermissionDenied
        );
    }
    let link_id = RequestId::new();
    symlink(&path, path.with_file_name(format!("{link_id}.jsonl")))?;
    assert!(read(link_id, session, device, "SYNTHETIC").await.is_err());
    Ok(())
}

#[test]
fn assistance_case_missing_or_stale_receipt_is_not_execution() -> TestResult {
    let request = RequestId::new();
    let task = TaskId::new();
    let mut status = TaskStatusBody {
        task_id: task,
        state: TaskState::Unknown,
        exit_code: None,
        evidence: None,
    };
    assert!(task_projection(&status, task, request).is_err());
    status.evidence = Some(agentlink_protocol::TaskExecutionEvidence {
        ordinary_fixed_action: None,
        request_id: request,
        action_name: "fixture".into(),
        approval_confirmed: None,
        process_started_at: None,
        state_matches_persisted: true,
        terminal_recorded_at: None,
        successful_exit: None,
        saved_output_bytes: None,
        output_truncated: None,
    });
    assert!(task_projection(&status, TaskId::new(), request).is_err());
    assert!(task_projection(&status, task, RequestId::new()).is_err());
    let report = task_projection(&status, task, request)?;
    assert_eq!(report.state, TaskState::Unknown);
    assert!(
        report.approved.is_none()
            && report.started_at.is_none()
            && report.completed_at.is_none()
            && report.successful_exit.is_none()
    );
    status.state = TaskState::Denied;
    let now = Utc::now();
    let e = status
        .evidence
        .as_mut()
        .ok_or("missing synthetic evidence")?;
    e.approval_confirmed = Some(false);
    e.terminal_recorded_at = Some(now);
    let refused = task_projection(&status, task, request)?;
    assert_eq!(refused.terminal_recorded_at, Some(now));
    assert_eq!(refused.approved, Some(false));
    assert!(refused.started_at.is_none() && refused.completed_at.is_none());
    Ok(())
}
