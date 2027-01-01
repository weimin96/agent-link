//! Baseline IDs are owner-local locators; captures always query the real target.
#[path = "cli_engineering.rs"]
mod engineering;
use agentlink_application::diagnostics::history::{
    repair::{Artifact, Configuration, IpFamily, RepairCriterion, RepairSelection},
    verification::ValidationSelection,
};
use agentlink_cli::daemon::{
    default_socket_path, send_daemon_request, DaemonRequest, EnvironmentBaselineOperation as Op,
};
use agentlink_domain::{DomainError, RequestId, SessionId, TaskId};
use agentlink_protocol::{ChangeReference, EnvironmentRequest};
use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CriterionArg {
    ArtifactDist,
    ArtifactBuild,
    ArtifactTarget,
    ConfigEnv,
    ConfigEnvExample,
    Ipv4Reachable,
    Ipv6Reachable,
}
fn parse_criterion(arg: CriterionArg, port: Option<u16>) -> Result<RepairCriterion, DomainError> {
    use CriterionArg::*;
    Ok(match (arg, port) {
        (ArtifactDist, None) => RepairCriterion::ArtifactPresent {
            artifact: Artifact::Dist,
        },
        (ArtifactBuild, None) => RepairCriterion::ArtifactPresent {
            artifact: Artifact::Build,
        },
        (ArtifactTarget, None) => RepairCriterion::ArtifactPresent {
            artifact: Artifact::Target,
        },
        (ConfigEnv, None) => RepairCriterion::ConfigurationPresent {
            configuration: Configuration::Env,
        },
        (ConfigEnvExample, None) => RepairCriterion::ConfigurationPresent {
            configuration: Configuration::EnvExample,
        },
        (Ipv4Reachable, Some(port)) if port != 0 => RepairCriterion::LoopbackReachable {
            port,
            family: IpFamily::Ipv4,
        },
        (Ipv6Reachable, Some(port)) if port != 0 => RepairCriterion::LoopbackReachable {
            port,
            family: IpFamily::Ipv6,
        },
        _ => {
            return Err(DomainError::invalid_argument(
                "select a nonzero port only for a loopback reachability criterion",
            ))
        }
    })
}
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Ask the target to approve retention of this redacted capture (newest 64 retained).
    Capture {
        #[arg(long)]
        session: String,
        #[arg(long)]
        probe_tools: bool,
        #[arg(long)]
        target_project: bool,
        #[arg(long = "port")]
        ports: Vec<u16>,
    },
    /// List recent locally retained captures without contacting a target.
    List,
    Read {
        id: String,
    },
    /// Compare observations only when target identity and the exact scope match.
    Compare {
        before: String,
        after: String,
    },
    /// Inspect a technical-assistance case without dispatching or replaying any action.
    CaseInspect {
        #[arg(long)]
        session: String,
        #[arg(long)]
        selection: PathBuf,
    },
    /// Evaluate a selected profile against authorized baseline(s), never run checks.
    Health {
        #[arg(long)]
        session: String,
        #[arg(long)]
        selection: PathBuf,
    },
    /// Compare exact reviewed candidates using actual target validation receipts.
    CandidateCompare {
        #[arg(long)]
        session: String,
        #[arg(long)]
        selection: PathBuf,
    },
    /// Prepare owner-local support preview for a human to inspect and confirm.
    SupportPreview {
        #[arg(long)]
        session: String,
        #[arg(long)]
        selection: PathBuf,
    },
    /// Export the exact previously confirmed private preview to a new local file.
    SupportSave {
        digest: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        confirm_preview: bool,
    },
    /// Inspect a portable report locally; it is not new remote authority.
    SupportInspect {
        path: PathBuf,
    },
    /// Verify a reviewed offline package against a newly owner-approved observation. Never applies a change.
    SupportRecheck {
        path: PathBuf,
        #[arg(long)]
        package_sha256: String,
        #[arg(long)]
        original: String,
        #[arg(long)]
        fresh: String,
        #[arg(long)]
        session: String,
    },
    /// Compare separately approved, equivalent-scope observations from two to four active devices.
    CompareDevices {
        #[arg(long)]
        selection: PathBuf,
    },
    /// List permitted registered fixed checks; nothing is run automatically.
    Options {
        #[arg(long)]
        session: String,
    },
    /// Read-only result evidence: explicitly selected transaction, staged check,
    /// independent check and before/after criterion. It does not execute repairs.
    RepairReport {
        #[arg(long)]
        session: String,
        #[arg(long)]
        before: String,
        #[arg(long)]
        after: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        request: String,
        #[arg(long)]
        action: String,
        #[arg(long)]
        change: String,
        #[arg(long)]
        review_sha256: String,
        #[arg(long)]
        change_validation_task: String,
        #[arg(long, value_enum)]
        criterion: CriterionArg,
        #[arg(long)]
        port: Option<u16>,
    },
    /// Inspect a real approved task bracketed by two observations; never assert a cause.
    Verify {
        #[arg(long)]
        session: String,
        #[arg(long)]
        before: String,
        #[arg(long)]
        after: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        request: String,
        #[arg(long)]
        action: String,
    },
}
pub async fn run(
    action: Command,
    socket: Option<PathBuf>,
) -> Result<serde_json::Value, DomainError> {
    let op = match action {
        Command::Capture {
            session,
            probe_tools,
            target_project,
            ports,
        } => Op::Capture {
            session_id: SessionId::parse(&session)?,
            request: EnvironmentRequest {
                probe_tools,
                include_project: target_project,
                loopback_ports: ports,
            },
        },
        Command::List => Op::List,
        Command::Read { id } => Op::Read {
            id: RequestId::parse(&id)?,
        },
        Command::Compare { before, after } => Op::Compare {
            before: RequestId::parse(&before)?,
            after: RequestId::parse(&after)?,
        },
        Command::SupportRecheck {
            path,
            package_sha256,
            original,
            fresh,
            session,
        } => {
            let package=agentlink_application::diagnostics::history::engineering::support::inspect_support_package(path).await?;
            let selection = package.select_recheck(
                &package_sha256,
                RequestId::parse(&original)?,
                RequestId::parse(&fresh)?,
            )?;
            return engineering::invoke(
                &socket,
                Op::OfflineRecheck {
                    session_id: SessionId::parse(&session)?,
                    selection,
                },
            )
            .await;
        }
        Command::CompareDevices { selection } => {
            return engineering::invoke(
                &socket,
                Op::CompareDevices {
                    selection: engineering::selection(selection).await?,
                },
            )
            .await
        }
        Command::CaseInspect { session, selection } => {
            return engineering::invoke(
                &socket,
                Op::AssistanceCase {
                    session_id: SessionId::parse(&session)?,
                    selection: engineering::selection(selection).await?,
                },
            )
            .await
        }
        Command::Health { session, selection } => {
            return engineering::invoke(
                &socket,
                Op::EngineeringHealth {
                    session_id: SessionId::parse(&session)?,
                    selection: engineering::selection(selection).await?,
                },
            )
            .await
        }
        Command::CandidateCompare { session, selection } => {
            return engineering::invoke(
                &socket,
                Op::CompareCandidates {
                    session_id: SessionId::parse(&session)?,
                    selection: engineering::selection(selection).await?,
                },
            )
            .await
        }
        Command::SupportPreview { session, selection } => {
            return engineering::invoke(
                &socket,
                Op::SupportPackage {
                    session_id: SessionId::parse(&session)?,
                    selection: engineering::selection(selection).await?,
                },
            )
            .await
        }
        Command::SupportSave {
            digest,
            out,
            confirm_preview,
        } => return engineering::export(&socket, digest, out, confirm_preview).await,
        Command::SupportInspect { path } => return engineering::inspect(path).await,
        Command::Options { session } => Op::Options {
            session_id: SessionId::parse(&session)?,
        },
        Command::RepairReport {
            session,
            before,
            after,
            task,
            request,
            action,
            change,
            review_sha256,
            change_validation_task,
            criterion,
            port,
        } => Op::RepairReport {
            session_id: SessionId::parse(&session)?,
            selection: RepairSelection {
                validation: ValidationSelection {
                    before: RequestId::parse(&before)?,
                    after: RequestId::parse(&after)?,
                    task_id: TaskId::parse(&task)?,
                    request_id: RequestId::parse(&request)?,
                    action_name: action,
                },
                change: ChangeReference {
                    change_id: RequestId::parse(&change)?,
                    review_sha256,
                },
                change_validation_task_id: TaskId::parse(&change_validation_task)?,
                criterion: parse_criterion(criterion, port)?,
            },
        },
        Command::Verify {
            session,
            before,
            after,
            task,
            request,
            action,
        } => Op::Verify {
            session_id: SessionId::parse(&session)?,
            selection: ValidationSelection {
                before: RequestId::parse(&before)?,
                after: RequestId::parse(&after)?,
                task_id: TaskId::parse(&task)?,
                request_id: RequestId::parse(&request)?,
                action_name: action,
            },
        },
    };
    send_daemon_request(
        &socket.unwrap_or_else(default_socket_path),
        &DaemonRequest::EnvironmentBaseline { operation: op },
    )
    .await
}
