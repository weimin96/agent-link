//! Common typed workspace routing. Direct and shared sessions never fall
//! back to one another; only the selected, exact session can receive work.
use super::*;
use agentlink_session_core::shared_daemon::SharedWorkspaceOperation as Op;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum WorkspaceTarget {
    Direct { session_id: SessionId },
    Shared { session_id: SessionId },
}

impl DesktopAppCore {
    pub async fn workspace(
        &self,
        caller: &str,
        target: WorkspaceTarget,
        operation: Op,
    ) -> Result<serde_json::Value, DomainError> {
        let sid = match target {
            WorkspaceTarget::Direct { session_id } | WorkspaceTarget::Shared { session_id } => {
                session_id
            }
        };
        match operation {
            Op::ExportEngineeringSupport {
                content_sha256,
                out,
            } => {
                return self
                    .export_engineering_support(caller, content_sha256, out)
                    .await
            }
            Op::WorkflowTemplate(op) => {
                return self.workflow_template_local(caller, target, op).await
            }
            Op::EnvironmentBaseline(op) => {
                return Box::pin(self.environment_baseline_bound(caller, target, op)).await
            }
            _ => {}
        }
        // Local journal allocation and history discovery are independent of network
        // state and the selected session source. Same-user guard is still mandatory.
        if matches!(
            &operation,
            Op::AllocateWorkflowJournal { .. }
                | Op::ListWorkflowJournals
                | Op::InspectWorkflow { .. }
        ) {
            return self.workflow_journal_local(caller, operation).await;
        }
        if let Op::StopWorkflowAfterCurrent { journal, plan_id } = &operation {
            // Durable local intent must remain available even while network
            // state is unknown. It does not cancel/revoke or make a remote RPC.
            self.guard.verify_caller(caller)?;

            return agentlink_application::workflow_runner::request_stop_after_current(
                journal, sid, *plan_id,
            )
            .await;
        }
        match target {
            WorkspaceTarget::Direct { session_id } => {
                Box::pin(self.direct_workspace(caller, session_id, operation)).await
            }
            WorkspaceTarget::Shared { session_id } => {
                Box::pin(self.shared_workspace_bound(caller, session_id, operation)).await
            }
        }
    }

    async fn export_engineering_support(
        &self,
        caller: &str,
        content_sha256: String,
        out: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        // Only the same local owner, and only the exact privately cached,
        // unexpired digest from an explicitly scoped preview; never a caller
        // supplied arbitrary report or remote file path.
        self.guard.verify_caller(caller)?;
        if !out.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local output file",
            ));
        }
        let store = self.shared_daemon(caller)?.baseline_store().await?;
        let preview = store.read_support_preview(content_sha256.clone()).await?;
        agentlink_application::diagnostics::history::engineering::support::export_support_package(
            out.clone(),
            preview,
            content_sha256.clone(),
        )
        .await?;
        Ok(serde_json::json!({"saved":true,"content_sha256":content_sha256,"path":out}))
    }
    async fn workflow_template_local(
        &self,
        caller: &str,
        target: WorkspaceTarget,
        op: agentlink_session_core::shared_daemon::WorkflowTemplateOperation,
    ) -> Result<serde_json::Value, DomainError> {
        self.guard.verify_caller(caller)?;
        use agentlink_application::workflow_store::templates::*;
        use agentlink_session_core::shared_daemon::WorkflowTemplateOperation::*;
        let root = self.data_dir.clone();
        let value = match op {
            Create { draft } => serde_json::to_value(create_template(root, draft).await?),
            Revise {
                template_id,
                expected_revision,
                expected_sha256,
                draft,
            } => serde_json::to_value(
                revise_template(root, template_id, expected_revision, expected_sha256, draft)
                    .await?,
            ),
            List => serde_json::to_value(list_templates(root).await?),
            Read {
                template_id,
                revision,
            } => serde_json::to_value(read_template(root, template_id, revision).await?),
            Instantiate {
                template_id,
                revision,
                expected_sha256,
                selections,
            } => {
                // Exact selected session only, freshly authenticated fixed-action catalog.
                let actions = match target {
                    WorkspaceTarget::Direct { session_id } => {
                        self.controller_for(caller, Some(session_id))?
                            .list_actions()
                            .await?
                    }
                    WorkspaceTarget::Shared { session_id } => {
                        self.shared_network_daemon(caller)?
                            .actions(session_id)
                            .await?
                    }
                };
                serde_json::to_value(
                    instantiate_template(
                        root,
                        template_id,
                        revision,
                        expected_sha256,
                        selections,
                        actions,
                    )
                    .await?,
                )
            }
        };
        value.map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "cannot encode workflow template result",
            )
        })
    }

    async fn environment_baseline_bound(
        &self,
        caller: &str,
        target: WorkspaceTarget,
        op: agentlink_session_core::daemon::EnvironmentBaselineOperation,
    ) -> Result<serde_json::Value, DomainError> {
        self.guard.verify_caller(caller)?;
        use agentlink_application::diagnostics::history::verification::validation_options;
        use agentlink_session_core::daemon::EnvironmentBaselineOperation::*;
        use agentlink_session_core::shared_daemon::{
            baseline_needs_session, verify_baseline_session,
        };
        let sid = match target {
            WorkspaceTarget::Direct { session_id } | WorkspaceTarget::Shared { session_id } => {
                session_id
            }
        };
        verify_baseline_session(&op, sid)?;
        if !baseline_needs_session(&op) {
            return self
                .shared_daemon(caller)?
                .environment_baseline(sid, op)
                .await;
        }
        if matches!(target, WorkspaceTarget::Shared { .. }) {
            return self
                .shared_network_daemon(caller)?
                .environment_baseline(sid, op)
                .await;
        }
        // The endpoint metadata directory is shared across desktop sources,
        // even when no daemon process is started. Only explicit capture asks
        // the actual target user to consent to local retention.
        let c = self.controller_for(caller, Some(sid))?;
        let store = self.shared_daemon(caller)?.baseline_store().await?;
        let value = match op {
            Capture { request, .. } => {
                serde_json::to_value(store.capture(c.as_ref(), request).await?)
            }
            Options { .. } => serde_json::to_value(validation_options(c.as_ref()).await?),
            Verify { selection, .. } => {
                serde_json::to_value(store.inspect_validation(c.as_ref(), selection).await?)
            }
            AssistanceCase { selection, .. } => {
                serde_json::to_value(Box::pin(store.assistance_case(c.as_ref(), *selection)).await?)
            }
            RepairReport { selection, .. } => {
                serde_json::to_value(store.repair_report(c.as_ref(), selection).await?)
            }
            EngineeringHealth { selection, .. } => serde_json::to_value(
                Box::pin(store.engineering_health(c.as_ref(), selection)).await?,
            ),
            CompareCandidates { selection, .. } => serde_json::to_value(
                Box::pin(store.compare_candidates(c.as_ref(), selection)).await?,
            ),
            SupportPackage { selection, .. } => {
                serde_json::to_value(Box::pin(store.support_package(c.as_ref(), *selection)).await?)
            }
            _ => {
                return Err(DomainError::invalid_argument(
                    "unsupported direct baseline operation",
                ))
            }
        };
        value
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "cannot encode baseline result"))
    }
    async fn workflow_journal_local(
        &self,
        caller: &str,
        operation: Op,
    ) -> Result<serde_json::Value, DomainError> {
        self.guard.verify_caller(caller)?;
        use agentlink_application::workflow_store::{allocate_journal, list_journals};
        let value = match operation {
            Op::AllocateWorkflowJournal { plan_id } => {
                serde_json::to_value(allocate_journal(self.data_dir.clone(), plan_id).await?)
            }
            Op::ListWorkflowJournals => {
                serde_json::to_value(list_journals(self.data_dir.clone()).await?)
            }
            Op::InspectWorkflow { journal } => {
                return agentlink_application::workflow_runner::inspect_journal_async(&journal)
                    .await;
            }
            _ => {
                return Err(DomainError::invalid_argument(
                    "not a local workflow journal operation",
                ))
            }
        };
        value.map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "cannot encode workflow journal locator",
            )
        })
    }

    async fn shared_workspace_bound(
        &self,
        caller: &str,
        session_id: SessionId,
        operation: Op,
    ) -> Result<serde_json::Value, DomainError> {
        use agentlink_session_core::daemon::{
            ChangeDaemonOperation as Change, TerminalDaemonOperation as Terminal,
        };
        let client = if matches!(operation, Op::Transfers | Op::TransferObservations) {
            self.shared_daemon(caller)?
        } else {
            self.shared_network_daemon(caller)?
        };
        let request_correlation = match &operation {
            Op::Run { request_id, .. } => Some(*request_id),
            Op::Change(Change::Propose(plan)) => Some(plan.change_id),
            Op::Change(Change::Validate { request_id, .. }) => Some(*request_id),
            _ => None,
        };
        let receipt = match &operation {
            Op::Run { request_id, .. } => Some(("shared_task.request", request_id.to_string())),
            Op::PushResumable { transfer_id, .. } | Op::PullResumable { transfer_id, .. } => {
                Some(("shared_transfer.request", transfer_id.to_string()))
            }
            Op::Terminal(Terminal::Open(r)) => {
                Some(("shared_terminal.request", r.terminal_id.to_string()))
            }
            Op::Change(Change::Propose(plan)) => Some((
                "shared_change.request",
                format!("{} {}", plan.change_id, plan.validated_digest()?),
            )),
            Op::Change(Change::Validate { request_id, .. }) => {
                Some(("shared_change.validation.request", request_id.to_string()))
            }
            _ => None,
        };
        if let Some((action, result)) = receipt {
            let audit = self.audit.clone();
            tokio::task::spawn_blocking(move || {
                audit.record_scoped(
                    AuditEvent {
                        event_id: Uuid::new_v4(),
                        actor: "local-controller".into(),
                        action: action.into(),
                        decision: "prepared_not_confirmed".into(),
                        result,
                        at: Utc::now(),
                    },
                    session_id,
                    request_correlation,
                )
            })
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "local audit receipt unavailable")
            })??;
        }
        client.workspace(session_id, operation).await
    }

    pub async fn direct_workspace(
        &self,
        caller: &str,
        sid: SessionId,
        operation: Op,
    ) -> Result<serde_json::Value, DomainError> {
        let expected = Some(sid);
        match operation {
            Op::PrecheckWorkflow { plan, budget } => {
                let controller = self.controller_for(caller, expected)?;
                let report = Box::pin(
                    agentlink_session_core::preflight::precheck_controller_session(
                        controller.as_ref(),
                        &plan,
                        budget.unwrap_or_default(),
                    ),
                )
                .await?;
                // A view/session change before the read result is returned cannot
                // make old observations appear to authorize the current device.
                self.controller_for(caller, expected)?;
                serde_json::to_value(report).map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "cannot encode precheck report")
                })
            }
            Op::ExportEngineeringSupport {
                content_sha256,
                out,
            } => {
                self.export_engineering_support(caller, content_sha256, out)
                    .await
            }
            Op::WorkflowTemplate(op) => {
                self.workflow_template_local(
                    caller,
                    WorkspaceTarget::Direct { session_id: sid },
                    op,
                )
                .await
            }
            Op::EnvironmentBaseline(op) => {
                self.environment_baseline_bound(
                    caller,
                    WorkspaceTarget::Direct { session_id: sid },
                    op,
                )
                .await
            }
            Op::AllocateWorkflowJournal { .. } | Op::ListWorkflowJournals => {
                self.workflow_journal_local(caller, operation).await
            }
            Op::WorkflowHandoff {
                journal,
                request_id,
                remaining_plan,
            } => {
                let c = self.controller_for(caller, expected)?;
                if request_id.is_some() && remaining_plan.is_some() {
                    return Err(DomainError::invalid_argument(
                        "select one handoff operation",
                    ));
                }
                let value = if let Some(id) = request_id {
                    serde_json::to_value(
                        Box::pin(
                            agentlink_application::workflow_runner::recover_handoff_step(
                                c.as_ref(),
                                &journal,
                                id,
                            ),
                        )
                        .await?,
                    )
                } else if let Some(out) = remaining_plan {
                    serde_json::to_value(
                        Box::pin(
                            agentlink_application::workflow_runner::prepare_remaining_plan(
                                c.as_ref(),
                                &journal,
                                &out,
                            ),
                        )
                        .await?,
                    )
                } else {
                    serde_json::to_value(
                        agentlink_application::workflow_runner::preview_handoff_async(
                            c.as_ref(),
                            &journal,
                        )
                        .await?,
                    )
                };
                value.map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "cannot encode handoff")
                })
            }
            Op::RunWorkflow { plan, journal } => {
                Box::pin(agentlink_application::workflow_runner::run_workflow(
                    self.controller_for(caller, expected)?.as_ref(),
                    plan,
                    &journal,
                ))
                .await
            }
            Op::RunBudgetedWorkflow {
                plan,
                journal,
                budget,
            } => {
                Box::pin(
                    agentlink_application::workflow_runner::run_workflow_with_budget(
                        self.controller_for(caller, expected)?.as_ref(),
                        plan,
                        &journal,
                        budget,
                    ),
                )
                .await
            }
            Op::StopWorkflowAfterCurrent { journal, plan_id } => {
                self.guard.verify_caller(caller)?;
                agentlink_application::workflow_runner::request_stop_after_current(
                    &journal, sid, plan_id,
                )
                .await
            }
            Op::CancelWorkflowCurrentTask {
                journal,
                plan_id,
                task_id,
            } => {
                let c = self.controller_for(caller, expected)?;
                let active = agentlink_application::workflow_runner::current_workflow_task(
                    &journal, sid, plan_id, task_id,
                )
                .await?;
                use agentlink_session_core::shared_daemon::{
                    verify_workflow_cancel_receipt, verify_workflow_cancel_target,
                };
                let status = c.task_status(task_id).await?;
                if !verify_workflow_cancel_target(&active, &status)? {
                    return Ok(serde_json::json!({"cancel_requested":false,"status":status}));
                }
                let result = c.cancel_task(task_id).await?;
                verify_workflow_cancel_receipt(&active, &result)?;
                Ok(serde_json::json!({"cancel_requested":true,"status":result}))
            }
            Op::InspectWorkflow { .. } => self.workflow_journal_local(caller, operation).await,
            Op::CompareEnvironment {
                request,
                local_project,
            } => Ok(serde_json::json!(
                agentlink_application::diagnostics::compare_live_environment(
                    self.controller_for(caller, expected)?.as_ref(),
                    request,
                    local_project.as_deref()
                )
                .await?
            )),
            Op::ComputerOperate {
                request_id,
                operation,
            } => Ok(serde_json::json!(
                self.controller_for(caller, expected)?
                    .computer_operate(request_id, operation)
                    .await?
            )),
            Op::Network(operation) => {
                let session = self.controller_for(caller, expected)?;
                agentlink_session_core::network::dispatch(session.as_ref(), operation).await
            }
            Op::BrowserCheckTools { request_id } => Ok(serde_json::json!(
                self.controller_for(caller, expected)?
                    .browser_check_tools(request_id)
                    .await?
            )),
            Op::BrowserOperate {
                request_id,
                operation,
            } => Ok(serde_json::json!(
                self.controller_for(caller, expected)?
                    .browser_operate(request_id, operation)
                    .await?
            )),
            Op::BrowserRead {
                request_id,
                request,
            } => Ok(serde_json::json!(
                self.controller_for(caller, expected)?
                    .browser_read(request_id, request)
                    .await?
            )),
            Op::Info => Ok(serde_json::json!(
                self.controller_for(caller, expected)?.query_info().await?
            )),
            Op::Actions => Ok(serde_json::json!(
                self.controller_for(caller, expected)?
                    .list_actions()
                    .await?
            )),
            Op::Run {
                request_id,
                action_name,
            } => Ok(serde_json::json!(
                self.remote_run_task_for(caller, expected, action_name, request_id)
                    .await?
            )),
            Op::History { task_id } => Ok(
                serde_json::json!({"task_id":self.remote_request_task_history_for(caller,expected,task_id).await?}),
            ),
            Op::HistoryByRequest { request_id } => Ok(
                serde_json::json!({"task_id":self.remote_request_task_history_by_request_for(caller,expected,request_id).await?}),
            ),
            Op::ListFiles {
                path,
                cursor,
                limit,
            } => {
                self.remote_list_files_for(caller, expected, &path, cursor, limit)
                    .await
            }
            Op::Push {
                local,
                remote,
                preview,
            } => {
                self.remote_push_for(caller, expected, local, &remote, preview)
                    .await
            }
            Op::PushDirectoryAuto {
                local,
                remote,
                local_relative: _,
            } => {
                self.remote_directory_push_for(caller, expected, local, &remote)
                    .await
            }
            Op::PullDirectoryAuto {
                local,
                remote,
                local_relative: _,
            } => {
                self.remote_directory_pull_for(caller, expected, &remote, local)
                    .await
            }
            Op::PushAuto { local, remote } => {
                self.remote_push_auto_for(caller, expected, local, &remote)
                    .await
            }
            Op::PushResumable {
                local,
                remote,
                transfer_id,
                resume,
                pause_after_bytes,
            } => {
                self.remote_push_resumable_for(
                    caller,
                    expected,
                    local,
                    &remote,
                    agentlink_application::ResumablePush {
                        transfer_id,
                        resume,
                        pause_after_bytes,
                    },
                )
                .await
            }
            Op::Pull { remote, local } => {
                self.remote_pull_for(caller, expected, &remote, local).await
            }
            Op::PullAuto { remote, local } => {
                self.remote_pull_auto_for(caller, expected, &remote, local)
                    .await
            }
            Op::PullResumable {
                remote,
                local,
                transfer_id,
                resume,
                pause_after_bytes,
            } => {
                self.remote_pull_resumable_for(
                    caller,
                    expected,
                    &remote,
                    local,
                    agentlink_application::ResumablePull {
                        transfer_id,
                        resume,
                        pause_after_bytes,
                    },
                )
                .await
            }
            Op::Terminal(operation) => self.remote_terminal_for(caller, expected, operation).await,
            Op::Change(operation) => self.remote_change_for(caller, expected, operation).await,
            Op::Transfers => self.remote_transfer_list_for(caller, expected, true).await,
            Op::TransferObservations => {
                self.remote_transfer_list_for(caller, expected, false).await
            }
            Op::TransferControl(operation) => {
                Box::pin(self.remote_transfer_control_for(caller, expected, operation)).await
            }
        }
    }
}
