use super::*;
use agentlink_protocol::{ReviewedWorkflowStep, TaskExecutionEvidence, WorkflowStep};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn legacy_trace() -> Result<Vec<Value>> {
    let session = SessionId::new();
    let step = WorkflowStep {
        request_id: RequestId::new(),
        action_name: "build".into(),
        wait_seconds: 20,
    };
    let task = TaskId::new();
    let plan = WorkflowPlan {
        plan_id: RequestId::new(),
        title: "Synthetic fixture".into(),
        steps: vec![step.clone()],
    };
    let digest = plan.digest()?;
    let review = WorkflowReviewReceipt {
        session_id: session,
        plan_id: plan.plan_id,
        plan_sha256: digest.clone(),
        steps: vec![ReviewedWorkflowStep {
            request_id: step.request_id,
            action_name: step.action_name.clone(),
            definition_sha256: "b".repeat(64),
            runtime_timeout_seconds: 10,
            required_capability: agentlink_domain::Capability::PredefinedAction,
        }],
    };
    let status = TaskStatusBody {
        task_id: task,
        state: TaskState::Succeeded,
        exit_code: Some(0),
        evidence: Some(TaskExecutionEvidence {
            ordinary_fixed_action: None,
            request_id: step.request_id,
            action_name: step.action_name.clone(),
            approval_confirmed: Some(true),
            process_started_at: Some(Utc::now()),
            state_matches_persisted: true,
            terminal_recorded_at: Some(Utc::now()),
            successful_exit: Some(true),
            saved_output_bytes: Some(12),
            output_truncated: Some(false),
        }),
    };
    Ok(vec![
        json!({"state":"review_pending","session_id":session,"target_device_id":DeviceId::new(),"target_fingerprint":"synthetic-target","plan_sha256":digest,"plan":plan}),
        json!({"state":"review_confirmed","review":review}),
        json!({"state":"dispatch_intent","request_id":step.request_id,"action":step.action_name}),
        json!({"state":"accepted","request_id":step.request_id,"task_id":task}),
        json!({"state":"step_completed","request_id":step.request_id,"receipt":status}),
        json!({"state":"completed","plan_id":plan.plan_id,"completed_steps":1}),
    ])
}
fn inspect_rows(rows: &[Value]) -> Result<Trace> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("journal");
    let mut f = File::create(&path)?;
    for row in rows {
        writeln!(f, "{row}")?
    }
    Ok(Trace::read(&path)?)
}
#[test]
fn complete_legacy_and_incomplete_prefixes_never_conflate_state_with_recorded_state() -> Result<()>
{
    let rows = legacy_trace()?;
    let done = inspect_rows(&rows)?.report();
    assert_eq!(done["state"], "completed");
    assert_eq!(done["verification_state"], "verified");
    assert_eq!(done["confirmed_steps"], 1);
    assert_eq!(done["expected_steps"], 1);
    assert!(done["last_confirmed_at"].is_null());
    for i in 0..rows.len() {
        let t = inspect_rows(&rows[..i])?;
        assert_eq!(t.valid_complete_trace(), i > 0);
        let v = t.report();
        assert_eq!(v["state"], "unknown");
        assert_eq!(v["verification_state"], "incomplete");
    }
    let lone = inspect_rows(&rows[5..])?;
    assert!(!lone.valid_complete_trace());
    let v = lone.report();
    assert_eq!(v["recorded_state"], "completed");
    assert_eq!(v["state"], "unknown");
    assert_eq!(v["confirmed_steps"], 0);
    assert!(v["expected_steps"].is_null());
    assert_eq!(v["events"], json!([]));
    Ok(())
}
#[test]
fn mismatched_evidence_or_illegal_transition_fails_closed_for_inspect_and_handoff() -> Result<()> {
    let rows = legacy_trace()?;
    let mut mutations = Vec::new();
    for (i, pointer, new) in [
        (0, "/plan/title", json!("other plan")),
        (0, "/target_fingerprint", json!("")),
        (1, "/review/session_id", json!(SessionId::new())),
        (1, "/review/plan_id", json!(RequestId::new())),
        (1, "/review/steps/0/action_name", json!("other-action")),
        (1, "/review/steps/0/definition_sha256", json!("")),
        (2, "/action", json!("different")),
        (3, "/request_id", json!(RequestId::new())),
        (4, "/receipt/task_id", json!(TaskId::new())),
        (4, "/receipt/evidence/request_id", json!(RequestId::new())),
        (4, "/receipt/evidence/action_name", json!("other")),
        (4, "/receipt/evidence/approval_confirmed", json!(false)),
        (4, "/receipt/evidence/process_started_at", Value::Null),
        (4, "/receipt/evidence/terminal_recorded_at", Value::Null),
        (4, "/receipt/evidence", Value::Null),
        (4, "/receipt/exit_code", json!(1)),
        (5, "/plan_id", json!(RequestId::new())),
        (5, "/completed_steps", json!(0)),
    ] {
        let mut m = rows.clone();
        *m[i].pointer_mut(pointer).ok_or("fixture pointer")? = new;
        mutations.push(m);
    }
    for i in 1..5 {
        let mut m = rows.clone();
        m.remove(i);
        mutations.push(m);
    }
    let mut duplicate = rows.clone();
    duplicate.insert(3, rows[2].clone());
    mutations.push(duplicate);
    let mut mixed = rows.clone();
    mixed[2]["journal_version"] = json!(2);
    mutations.push(mixed);
    let mut extra = rows.clone();
    extra[1]["receipt"] = rows[4]["receipt"].clone();
    mutations.push(extra);
    let mut terminal = rows.clone();
    terminal.push(rows[3].clone());
    mutations.push(terminal);
    for (i, m) in mutations.iter().enumerate() {
        let t = inspect_rows(m)?;
        assert!(!t.valid_complete_trace(), "mutation {i}");
        let v = t.report();
        assert_eq!(v["state"], "unknown", "mutation {i}");
        assert_ne!(v["verification_state"], "verified", "mutation {i}");
    }
    let dir = tempfile::tempdir()?;
    let p = dir.path().join("partial");
    let raw = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for text in [
        raw.clone(),
        format!("{raw}\n{{"),
        format!("{raw}\ninvalid\n"),
    ] {
        std::fs::write(&p, text)?;
        let t = Trace::read(&p)?;
        assert!(!t.valid_complete_trace());
        assert_ne!(t.report()["state"], "completed");
    }
    Ok(())
}
#[tokio::test]
async fn exclusive_journal_records_each_synced_binding_and_rejects_swaps() -> Result<()> {
    let rows = legacy_trace()?;
    let dir = tempfile::tempdir()?;
    let p = dir.path().join("workflow");
    let h: Header = serde_json::from_value(rows[0].clone())?;
    let mut w = Writer::new(&p, h.plan.plan_id, h.session_id, h.target_device_id).await?;
    assert!(
        Writer::new(&p, h.plan.plan_id, h.session_id, h.target_device_id)
            .await
            .is_err()
    );
    for (seq, row) in rows.into_iter().enumerate() {
        w.record(row).await?;
        let v = inspect_journal_async(&p).await?;
        assert_eq!(v["events"][seq]["seq"], seq);
        assert!(v["last_confirmed_at"].as_str().is_some());
        assert_eq!(v["events"][seq]["session_id"], json!(h.session_id));
    }
    let v = inspect_journal_async(&p).await?;
    assert_eq!(v["state"], "completed");
    let events: Vec<Value> = serde_json::from_value(v["events"].clone())?;
    for (key, value) in [
        ("seq", json!(0)),
        ("plan_id", json!(RequestId::new())),
        ("target_device_id", json!(DeviceId::new())),
        ("session_id", json!(SessionId::new())),
        ("recorded_at", json!("bad")),
    ] {
        let mut m = events.clone();
        m[3][key] = value;
        assert!(!inspect_rows(&m)?.valid_complete_trace());
    }
    let mut partial = events.clone();
    partial[2]
        .as_object_mut()
        .ok_or("event")?
        .remove("journal_version");
    assert!(!inspect_rows(&partial)?.valid_complete_trace());
    Ok(())
}
