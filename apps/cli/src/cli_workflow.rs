//! CLI entry for the shared reviewed workflow controller.
use agentlink_application::workflow_runner::{
    inspect_journal_async, load_plan_async, request_stop_after_current, save_new_plan_async,
    WorkflowBudget,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use agentlink_protocol::{WorkflowPlan, WorkflowStep};
use clap::Subcommand;
use serde_json::Value;
use std::path::PathBuf;
#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// Retain and instantiate parameterized local templates, never run without a separate approval.
    Template(crate::cli_templates::TemplateArgs),
    /// Create an inspectable fixed-action plan without running it.
    Init {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        title: String,
        #[arg(long = "action", required = true)]
        actions: Vec<String>,
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
    /// Inspect the exact live session's approved action catalogue and declared budget.
    /// Never approves, dispatches, reads a remote file, or promises recovery.
    Precheck {
        plan: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        max_actions: Option<u8>,
        #[arg(long)]
        max_elapsed_seconds: Option<u64>,
    },
    /// Review the complete plan on the target, then approve each step individually.
    Run {
        plan: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        journal: PathBuf,
        /// Maximum fixed actions dispatched by this new plan (1–8).
        #[arg(long)]
        max_actions: Option<u8>,
        /// Limit elapsed seconds before dispatching a new action (1–28800); does not cancel an already claimed task.
        #[arg(long)]
        max_elapsed_seconds: Option<u64>,
    },
    /// Inspect a previous handoff only on a newly authenticated session.
    Handoff {
        journal: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        request_id: Option<String>,
        /// Create an unapproved new plan for undispatched steps after read-only verification.
        #[arg(long, conflicts_with = "request_id")]
        remaining_plan_out: Option<PathBuf>,
    },
    /// Stop further steps of this exact local workflow; never cancel a claimed task.
    StopAfter {
        journal: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        plan_id: String,
    },
    /// Read prior known progress; never submit, retry or restore authorization.
    Inspect { journal: PathBuf },
}

pub async fn command(action: WorkflowCommand) -> Result<Value, DomainError> {
    match action {
        WorkflowCommand::Template(args) => crate::cli_templates::command(args).await,
        WorkflowCommand::Init {
            out,
            title,
            actions,
            wait_seconds,
        } => {
            save_new_plan_async(
                &out,
                &WorkflowPlan {
                    plan_id: RequestId::new(),
                    title,
                    steps: actions
                        .into_iter()
                        .map(|action_name| WorkflowStep {
                            request_id: RequestId::new(),
                            action_name,
                            wait_seconds,
                        })
                        .collect(),
                },
            )
            .await
        }
        WorkflowCommand::Inspect { journal } => inspect_journal_async(&journal).await,
        WorkflowCommand::StopAfter {
            journal,
            session,
            plan_id,
        } => {
            request_stop_after_current(
                &journal,
                SessionId::parse(&session)?,
                RequestId::parse(&plan_id)?,
            )
            .await
        }

        WorkflowCommand::Handoff {
            journal,
            session,
            socket,
            request_id,
            remaining_plan_out,
        } => {
            let client = agentlink_cli::shared_daemon::SharedDaemonClient::at(
                socket.unwrap_or_else(agentlink_cli::daemon::default_socket_path),
            );
            client
                .workflow_handoff(
                    SessionId::parse(&session)?,
                    &journal,
                    request_id.map(|id| RequestId::parse(&id)).transpose()?,
                    remaining_plan_out.as_deref(),
                )
                .await
        }
        WorkflowCommand::Precheck {
            plan,
            session,
            socket,
            max_actions,
            max_elapsed_seconds,
        } => {
            let plan = load_plan_async(&plan).await?;
            let client = agentlink_cli::shared_daemon::SharedDaemonClient::at(
                socket.unwrap_or_else(agentlink_cli::daemon::default_socket_path),
            );
            serde_json::to_value(
                client
                    .precheck_workflow(
                        SessionId::parse(&session)?,
                        &plan,
                        WorkflowBudget {
                            max_actions,
                            max_elapsed_seconds,
                        },
                    )
                    .await?,
            )
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "cannot encode precheck receipt")
            })
        }
        WorkflowCommand::Run {
            plan,
            session,
            socket,
            journal,
            max_actions,
            max_elapsed_seconds,
        } => {
            let plan = load_plan_async(&plan).await?;
            let client = agentlink_cli::shared_daemon::SharedDaemonClient::at(
                socket.unwrap_or_else(agentlink_cli::daemon::default_socket_path),
            );
            let sid = SessionId::parse(&session)?;
            tokio::select! {
                biased;
                result=client.run_workflow_with_budget(sid,plan,&journal,WorkflowBudget {max_actions,max_elapsed_seconds})=>result,
                _=tokio::signal::ctrl_c()=>Err(DomainError::new(ErrorCode::StateUnknown,"workflow wait interrupted; inspect original journal, no automatic replay")),
            }
        }
    }
}
