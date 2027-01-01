//! Independent CLI adapter for local, immutable templates. Instantiation
//! obtains the actual current target action directory and never runs a plan.
use agentlink_application::workflow_runner::save_new_plan_async;
use agentlink_application::workflow_store::templates::{
    create_template, instantiate_template, list_templates, read_template, revise_template,
    WorkflowTemplateDraft, WorkflowTemplateSelection,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use clap::{Args, Subcommand};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_INPUT_BYTES: u64 = 64 * 1024;

#[derive(Debug, Args)]
pub struct TemplateArgs {
    /// Existing application-private data root (same as desktop, or explicit separate local profile).
    #[arg(long)]
    pub store: PathBuf,
    #[command(subcommand)]
    pub action: TemplateCommand,
}

#[derive(Debug, Subcommand)]
pub enum TemplateCommand {
    /// Store a bounded, validated local template from a JSON draft.
    Create { draft: PathBuf },
    /// Append a revision only if the expected latest identity and digest still match.
    Revise {
        template_id: String,
        #[arg(long)]
        revision: u32,
        #[arg(long)]
        sha256: String,
        draft: PathBuf,
    },
    /// List the latest revision of each local template.
    List,
    /// Read an explicit local revision.
    Read {
        template_id: String,
        #[arg(long)]
        revision: u32,
    },
    /// Generate a new, unapproved plan using the current authenticated target's action directory.
    Instantiate {
        template_id: String,
        #[arg(long)]
        revision: u32,
        #[arg(long)]
        sha256: String,
        /// JSON array of the constrained selections, one per step.
        #[arg(long)]
        selections: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// New output file; existing files are never overwritten.
        #[arg(long)]
        out: PathBuf,
    },
}

fn read_bounded<T: DeserializeOwned>(path: &Path) -> Result<T, DomainError> {
    let invalid =
        || DomainError::invalid_argument("template input must be a bounded regular JSON file");
    let before = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !before.is_file() || before.file_type().is_symlink() {
        return Err(invalid());
    }
    let file = fs::File::open(path).map_err(|_| invalid())?;
    let actual = file.metadata().map_err(|_| invalid())?;
    if !actual.is_file() || actual.len() > MAX_INPUT_BYTES {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != actual.dev() || before.ino() != actual.ino() {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if before.file_attributes() & 0x400 != 0 || actual.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(invalid());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

async fn load<T: DeserializeOwned + Send + 'static>(path: PathBuf) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(move || read_bounded(&path))
        .await
        .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "template input read interrupted"))?
}

fn json<T: Serialize>(data: T) -> Result<Value, DomainError> {
    serde_json::to_value(data).map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "template response serialization failed",
        )
    })
}

pub async fn command(args: TemplateArgs) -> Result<Value, DomainError> {
    match args.action {
        TemplateCommand::Create { draft } => {
            json(create_template(args.store, load::<WorkflowTemplateDraft>(draft).await?).await?)
        }
        TemplateCommand::Revise {
            template_id,
            revision,
            sha256,
            draft,
        } => json(
            revise_template(
                args.store,
                RequestId::parse(&template_id)?,
                revision,
                sha256,
                load::<WorkflowTemplateDraft>(draft).await?,
            )
            .await?,
        ),
        TemplateCommand::List => json(list_templates(args.store).await?),
        TemplateCommand::Read {
            template_id,
            revision,
        } => json(read_template(args.store, RequestId::parse(&template_id)?, revision).await?),
        TemplateCommand::Instantiate {
            template_id,
            revision,
            sha256,
            selections,
            session,
            socket,
            out,
        } => {
            let id = RequestId::parse(&template_id)?;
            let sid = SessionId::parse(&session)?;
            let selections = load::<Vec<WorkflowTemplateSelection>>(selections).await?;
            let client = agentlink_cli::shared_daemon::SharedDaemonClient::at(
                socket.unwrap_or_else(agentlink_cli::daemon::default_socket_path),
            );
            let actions = client.actions(sid).await?;
            // This is the compatibility check against the current authenticated
            // session's actual directory. No caller-provided registry or grant.
            let plan =
                instantiate_template(args.store, id, revision, sha256, selections, actions).await?;
            save_new_plan_async(&out, &plan).await
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Parser)]
    struct Harness {
        #[command(flatten)]
        args: TemplateArgs,
    }

    #[tokio::test]
    async fn explicit_store_and_bounded_cli_inputs() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().to_str().ok_or("invalid fixture path")?;
        let input = dir.path().join("draft.json");
        let draft = serde_json::json!({"title":"build", "steps":[{"label":"check","action_choices":["build"],"wait":
            {"min_seconds":1,"max_seconds":30,"default_seconds":2}}]});
        fs::write(&input, serde_json::to_vec(&draft)?)?;
        let input_arg = input.to_str().ok_or("invalid input path")?;
        assert!(Harness::try_parse_from(["test", "list"]).is_err());
        let create = Harness::try_parse_from(["test", "--store", path, "create", input_arg])?;
        let first = command(create.args).await?;
        let list = Harness::try_parse_from(["test", "--store", path, "list"])?;
        assert_eq!(
            command(list.args).await?,
            serde_json::json!([first.clone()])
        );
        let id = first["template_id"].as_str().ok_or("missing template id")?;
        let read =
            Harness::try_parse_from(["test", "--store", path, "read", id, "--revision", "1"])?;
        assert_eq!(command(read.args).await?, first);
        let rev = Harness::try_parse_from([
            "test",
            "--store",
            path,
            "revise",
            id,
            "--revision",
            "1",
            "--sha256",
            first["sha256"].as_str().ok_or("missing digest")?,
            input_arg,
        ])?;
        let second = command(rev.args).await?;
        assert_eq!(second["revision"], 2);
        fs::write(&input, vec![b'x'; MAX_INPUT_BYTES as usize + 1])?;
        let rejected = Harness::try_parse_from(["test", "--store", path, "create", input_arg])?;
        assert!(command(rejected.args).await.is_err());
        assert!(Harness::try_parse_from([
            "test",
            "--store",
            path,
            "instantiate",
            id,
            "--revision",
            "2"
        ])
        .is_err());
        Ok(())
    }
}
