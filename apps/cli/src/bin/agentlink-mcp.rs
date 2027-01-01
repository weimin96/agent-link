//! Local-only MCP adapter. Start an authorized AgentLink session separately;
//! every remote operation remains governed by its real daemon and target owner.
#[path = "mcp_support/file_batch.rs"]
mod file_batch;
#[path = "mcp_support/file_delta.rs"]
mod file_delta;
#[path = "mcp_support/protocol.rs"]
mod protocol;
#[path = "mcp_support/tools.rs"]
mod tools;

use clap::{CommandFactory, FromArgMatches, Parser};
use std::{io, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "agentlink-mcp",
    version,
    about = "AgentLink local stdio MCP (existing authorized sessions only)"
)]
struct Options {
    /// Existing same-user daemon endpoint. Never selected by an MCP caller.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Optional owner-private parent containing managed workflow journals.
    /// This is a launch-time owner choice, not a tool parameter.
    #[arg(long)]
    workflow_dir: Option<PathBuf>,
    /// Optional owner-selected local source directory. Allows MCP to package and send explicitly selected non-sensitive files under this root.
    #[arg(long)]
    batch_source_dir: Option<PathBuf>,
    /// Optional single prepared .dbdelta package, snapshotted at launch. Never grants directory reads or target import.
    #[arg(long)]
    delta_package: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> io::Result<()> {
    // Public MCP server metadata follows the canonical launch name. Existing
    // clients executing an installed old alias retain their old identity.
    // This is descriptive only; it never alters any tool, grant or IPC path.
    let legacy = std::env::args_os()
        .next()
        .and_then(|arg| PathBuf::from(arg).file_name().map(|name| name.to_owned()))
        .and_then(|name| name.into_string().ok())
        .is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "devbridge-mcp" | "devbridge-mcp.exe"
            )
        });
    let server_name = if legacy { "devbridge-mcp" } else { "agentlink" };
    let command_name = if legacy {
        "devbridge-cli"
    } else {
        "agentlink-mcp"
    };
    let matches = Options::command().name(command_name).get_matches();
    let args = Options::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let delta = if let Some(p) = args.delta_package {
        Some(
            agentlink_cli::batch_send::blocking(move || file_delta::FileDeltaTools::new(&p))
                .await
                .map_err(|_| io::Error::other("invalid owner-selected delta package"))?,
        )
    } else {
        None
    };
    let context = tools::Context::new(
        args.socket
            .unwrap_or_else(agentlink_session_core::daemon::default_socket_path),
        args.workflow_dir,
        args.batch_source_dir
            .as_deref()
            .map(file_batch::FileBatchTools::new)
            .transpose()
            .map_err(|_| io::Error::other("invalid local batch source directory"))?,
        delta,
    );
    protocol::serve(context, server_name).await
}
