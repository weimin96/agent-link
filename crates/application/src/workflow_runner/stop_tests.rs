use super::*;
use agentlink_protocol::{
    ReviewedWorkflowStep, TaskExecutionEvidence, TaskHistoryGrantBody, WorkflowStep,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
type TestResult = Result<(), Box<dyn std::error::Error>>;
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateAt {
    None,
    Review,
    Submit,
    Status,
    Fail,
}
struct Fixture {
    plan: WorkflowPlan,
    session: SessionId,
    device: DeviceId,
    task_ids: Vec<TaskId>,
    gate: GateAt,
    enters: Notify,
    resumes: Notify,
    reviewed: AtomicUsize,
    dispatched: AtomicUsize,
}
impl Fixture {
    fn new(n: usize, gate: GateAt) -> Self {
        Self {
            plan: WorkflowPlan {
                plan_id: RequestId::new(),
                title: "Local synthetic workflow".into(),
                steps: (0..n)
                    .map(|i| WorkflowStep {
                        request_id: RequestId::new(),
                        action_name: format!("fixture-{i}"),
                        wait_seconds: 10,
                    })
                    .collect(),
            },
            session: SessionId::new(),
            device: DeviceId::new(),
            task_ids: (0..n).map(|_| TaskId::new()).collect(),
            gate,
            enters: Notify::new(),
            resumes: Notify::new(),
            reviewed: AtomicUsize::new(0),
            dispatched: AtomicUsize::new(0),
        }
    }
    async fn pause(&self) {
        self.enters.notify_one();
        self.resumes.notified().await
    }
    async fn stop(&self, p: &Path) -> Result<Value, DomainError> {
        request_stop_after_current(p, self.session, self.plan.plan_id).await
    }
}
#[async_trait]
impl WorkflowExecutor for Fixture {
    fn session_id(&self) -> SessionId {
        self.session
    }
    fn target_identity(&self) -> (DeviceId, String) {
        (self.device, "fixture-target".into())
    }
    async fn review(&self, plan: WorkflowPlan) -> Result<WorkflowReviewReceipt, DomainError> {
        assert_eq!(plan, self.plan);
        self.reviewed.fetch_add(1, Ordering::SeqCst);
        if self.gate == GateAt::Review {
            self.pause().await;
        }
        Ok(WorkflowReviewReceipt {
            session_id: self.session,
            plan_id: plan.plan_id,
            plan_sha256: plan.digest()?,
            steps: plan
                .steps
                .iter()
                .map(|s| ReviewedWorkflowStep {
                    request_id: s.request_id,
                    action_name: s.action_name.clone(),
                    definition_sha256: "d".repeat(64),
                    runtime_timeout_seconds: 5,
                    required_capability: agentlink_domain::Capability::PredefinedAction,
                })
                .collect(),
        })
    }
    async fn submit(
        &self,
        id: RequestId,
        action: &str,
        ctx: WorkflowStepContext,
    ) -> Result<WorkflowDispatch, DomainError> {
        let i = self.dispatched.fetch_add(1, Ordering::SeqCst);
        assert_eq!(ctx.plan_id, self.plan.plan_id);
        assert_eq!(id, self.plan.steps[i].request_id);
        assert_eq!(action, self.plan.steps[i].action_name);
        if i == 0 && self.gate == GateAt::Submit {
            self.pause().await;
        }
        Ok(WorkflowDispatch::Accepted(TaskAcceptedBody {
            task_id: self.task_ids[i],
            state: TaskState::Accepted,
        }))
    }
    async fn status(&self, id: TaskId) -> Result<TaskStatusBody, DomainError> {
        let i = self
            .task_ids
            .iter()
            .position(|t| *t == id)
            .ok_or_else(|| io_error("unknown fixture task"))?;
        if i == 0 && matches!(self.gate, GateAt::Status | GateAt::Fail) {
            self.pause().await
        }
        if self.gate == GateAt::Fail {
            return Err(io_error("fixture lost task outcome"));
        }
        Ok(TaskStatusBody {
            task_id: id,
            state: TaskState::Succeeded,
            exit_code: Some(0),
            evidence: Some(TaskExecutionEvidence {
                ordinary_fixed_action: None,
                request_id: self.plan.steps[i].request_id,
                action_name: self.plan.steps[i].action_name.clone(),
                approval_confirmed: Some(true),
                process_started_at: Some(chrono::Utc::now()),
                state_matches_persisted: true,
                terminal_recorded_at: Some(chrono::Utc::now()),
                successful_exit: Some(true),
                saved_output_bytes: Some(0),
                output_truncated: Some(false),
            }),
        })
    }
    async fn recover_read_only(&self, _: RequestId) -> Result<TaskHistoryGrantBody, DomainError> {
        Err(io_error("fixture does not grant recovery"))
    }
}

#[tokio::test]
async fn before_start_marker_is_exact_durable_idempotent_and_non_replayable() -> TestResult {
    let root = tempfile::tempdir()?;
    let p = root.path().join("run");
    let f = Fixture::new(2, GateAt::None);
    let first = f.stop(&p).await?;
    assert_eq!(first["identity_confirmed"], false);
    assert_eq!(f.stop(&p).await?["state"], "stop_requested");
    let unrelated = Fixture::new(2, GateAt::None);
    let other = root.path().join("other");
    // Same pair bound to different journal does not stop the active path.
    request_stop_after_current(&other, f.session, f.plan.plan_id).await?;
    let done = run_workflow(&f, f.plan.clone(), &p).await?;
    assert_eq!(done["state"], "stopped_after_current");
    assert_eq!(f.reviewed.load(Ordering::SeqCst), 0);
    assert_eq!(f.dispatched.load(Ordering::SeqCst), 0);
    let inspected = inspect_journal_async(&p).await?;
    assert_eq!(inspected["verification_state"], "verified");
    assert_eq!(inspected["confirmed_steps"], 0);
    assert_eq!(inspected["stop_requested"], true);
    assert_eq!(f.stop(&p).await?["state"], "already_terminal");
    let copied = root.path().join("imported");
    std::fs::create_dir(&copied)?;
    let copied = copied.join("run");
    std::fs::copy(&p, &copied)?;
    assert!(f.stop(&copied).await.is_err());
    assert!(inspect_journal_async(&copied).await?["stop_requested"].is_null());

    assert!(unrelated.stop(&p).await.is_err());
    assert!(run_workflow(&f, f.plan.clone(), &p).await.is_err());
    let fresh = root.path().join("fresh");
    request_stop_after_current(&fresh, unrelated.session, unrelated.plan.plan_id).await?;
    assert_eq!(
        run_workflow(&f, f.plan.clone(), &fresh).await?["state"],
        "completed"
    );
    Ok(())
}
#[tokio::test]
async fn stop_during_review_or_claimed_step_waits_without_cancelling_or_dispatching_suffix(
) -> TestResult {
    for gate in [GateAt::Review, GateAt::Submit, GateAt::Status, GateAt::Fail] {
        let root = tempfile::tempdir()?;
        let p = root.path().join("run");
        let f = Fixture::new(3, gate);
        let execute = run_workflow(&f, f.plan.clone(), &p);
        let stop = async {
            tokio::time::timeout(Duration::from_secs(5), f.enters.notified()).await?;
            assert_eq!(f.reviewed.load(Ordering::SeqCst), 1);
            let receipt = f.stop(&p).await?;
            assert_eq!(receipt["identity_confirmed"], true);
            assert_eq!(receipt["state"], "stop_requested");
            let current = inspect_journal_async(&p).await?;
            assert_eq!(current["stop_requested"], true);
            assert_eq!(current["state"], "unknown");
            if matches!(gate, GateAt::Status | GateAt::Fail) {
                let active =
                    current_workflow_task(&p, f.session, f.plan.plan_id, f.task_ids[0]).await?;
                assert_eq!(active.request_id, f.plan.steps[0].request_id);
                assert_eq!(active.action_name, f.plan.steps[0].action_name);
            } else {
                assert!(
                    current_workflow_task(&p, f.session, f.plan.plan_id, f.task_ids[0])
                        .await
                        .is_err()
                );
            }
            assert!(
                current_workflow_task(&p, f.session, f.plan.plan_id, f.task_ids[1])
                    .await
                    .is_err()
            );
            assert!(
                current_workflow_task(&p, SessionId::new(), f.plan.plan_id, f.task_ids[0])
                    .await
                    .is_err()
            );
            assert!(
                current_workflow_task(&p, f.session, RequestId::new(), f.task_ids[0])
                    .await
                    .is_err()
            );

            assert!(
                request_stop_after_current(&p, SessionId::new(), f.plan.plan_id)
                    .await
                    .is_err()
            );
            assert!(request_stop_after_current(&p, f.session, RequestId::new())
                .await
                .is_err());
            f.resumes.notify_one();
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        let (result, stop) = tokio::join!(execute, stop);
        stop?;
        let expected = usize::from(gate != GateAt::Review);
        assert_eq!(f.dispatched.load(Ordering::SeqCst), expected);
        let inspected = inspect_journal_async(&p).await?;
        assert!(
            current_workflow_task(&p, f.session, f.plan.plan_id, f.task_ids[0])
                .await
                .is_err()
        );
        if gate == GateAt::Fail {
            assert!(result.is_err());
            assert_eq!(inspected["state"], "unknown");
            assert_eq!(inspected["verification_state"], "incomplete");
        } else {
            assert_eq!(result?["state"], "stopped_after_current");
            assert_eq!(inspected["state"], "stopped_after_current");
            assert_eq!(inspected["verification_state"], "verified");
            assert_eq!(inspected["confirmed_steps"], expected);
        }
    }
    Ok(())
}
#[tokio::test]
async fn last_claim_can_finish_and_report_all_actual_completed_steps() -> TestResult {
    let root = tempfile::tempdir()?;
    let p = root.path().join("run");
    let f = Fixture::new(1, GateAt::Status);
    let (result, stop) = tokio::join!(run_workflow(&f, f.plan.clone(), &p), async {
        tokio::time::timeout(Duration::from_secs(5), f.enters.notified()).await?;
        assert_eq!(f.stop(&p).await?["state"], "stop_requested");
        f.resumes.notify_one();
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    stop?;
    assert_eq!(result?["state"], "completed");
    let inspected = inspect_journal_async(&p).await?;
    assert_eq!(inspected["state"], "completed");
    assert_eq!(inspected["confirmed_steps"], 1);
    assert_eq!(f.stop(&p).await?["terminal_state"], "completed");
    Ok(())
}
#[tokio::test]
async fn budget_bounds_new_claims_and_retains_real_results() -> TestResult {
    let root = tempfile::tempdir()?;
    let p = root.path().join("run");
    let f = Fixture::new(3, GateAt::None);
    let invalid = WorkflowBudget {
        max_actions: Some(0),
        ..Default::default()
    };
    assert!(run_workflow_with_budget(&f, f.plan.clone(), &p, invalid)
        .await
        .is_err());
    assert!(!p.exists());
    let budget = WorkflowBudget {
        max_actions: Some(1),
        max_elapsed_seconds: None,
    };
    let result = run_workflow_with_budget(&f, f.plan.clone(), &p, budget).await?;
    assert_eq!(result["state"], "budget_exhausted");
    assert_eq!(result["stop_reason"], "max_actions");
    assert_eq!(f.dispatched.load(Ordering::SeqCst), 1);
    let v = inspect_journal_async(&p).await?;
    assert_eq!(v["verification_state"], "verified");
    assert_eq!(v["confirmed_steps"], 1);
    assert_eq!(v["budget"]["max_actions"], 1);
    let clock = WorkflowBudget {
        max_actions: None,
        max_elapsed_seconds: Some(1),
    };
    assert_eq!(clock.exhausted(0, 999), None);
    assert_eq!(clock.exhausted(0, 1000), Some("max_elapsed_seconds"));
    // Time spent on approval counts. Real deadline crossed before resuming
    // the synthetic target review; synchronization is by Notify, not sleep.
    let delayed = Fixture::new(2, GateAt::Review);
    let p2 = root.path().join("elapsed");
    let (result, review) = tokio::join!(
        run_workflow_with_budget(&delayed, delayed.plan.clone(), &p2, clock),
        async {
            tokio::time::timeout(Duration::from_secs(5), delayed.enters.notified()).await?;
            let until = tokio::time::Instant::now() + Duration::from_secs(1);
            tokio::time::sleep_until(until).await;
            delayed.resumes.notify_one();
            Ok::<(), Box<dyn std::error::Error>>(())
        }
    );
    review?;
    assert_eq!(result?["stop_reason"], "max_elapsed_seconds");
    assert_eq!(delayed.dispatched.load(Ordering::SeqCst), 0);
    assert_eq!(
        inspect_journal_async(&p2).await?["verification_state"],
        "verified"
    );
    Ok(())
}
#[cfg(unix)]
#[tokio::test]
async fn invalid_marker_fails_closed_and_does_not_alter_link_target() -> TestResult {
    let root = tempfile::tempdir()?;
    let p = root.path().join("run");
    let f = Fixture::new(2, GateAt::None);
    let flag = stop::StopIntent::open(&p, f.session, f.plan.plan_id).await?;
    let unrelated = root.path().join("unrelated");
    std::fs::write(&unrelated, b"fixture")?;
    std::os::unix::fs::symlink(
        &unrelated,
        root.path().join(format!(".devbridge-stop-{}", flag.key)),
    )?;
    assert!(f.stop(&p).await.is_err());
    assert!(run_workflow(&f, f.plan.clone(), &p).await.is_err());
    assert_eq!(f.reviewed.load(Ordering::SeqCst), 0);
    assert_eq!(f.dispatched.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&unrelated)?, b"fixture");
    Ok(())
}
