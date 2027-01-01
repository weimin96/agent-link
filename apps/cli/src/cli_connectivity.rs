//! One-shot owner diagnostics. No implicit session selection or arbitrary probe destination.
use super::{default_socket_path, DomainError, PolicyArg, SessionId};
use devbridge_session_core::shared_daemon::SharedDaemonClient;
use std::path::PathBuf;
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Owner-selected AgentLink relay only. Omit to check local interfaces only.
    #[arg(long)]
    relay: Option<String>,
    /// Optional public STUN IP or hostname:port, only probed in p2p-direct mode.
    #[arg(long, requires = "relay")]
    stun: Option<String>,
    /// Optional TURN UDP IP:port; prompts privately for credentials.
    #[arg(long, requires = "relay")]
    turn: Option<String>,
    #[arg(long, value_enum, default_value = "auto")]
    policy: PolicyArg,
    /// Explicit existing session for one authenticated Info receipt. No new connection.
    #[arg(long)]
    session: Option<String>,
    #[arg(long, requires = "session")]
    socket: Option<PathBuf>,
}
pub async fn run(args: Args) -> Result<serde_json::Value, DomainError> {
    let policy: devbridge_transport::NetworkPolicy = args.policy.into();
    let session = args.session.as_deref().map(SessionId::parse).transpose()?;
    let stun_endpoint =
        devbridge_transport::relay_client::parse_stun_endpoint(args.stun.as_deref().unwrap_or(""))?;
    let turn = super::prompt_turn_config(args.turn, policy).await?;
    let local = devbridge_transport::doctor::connectivity::check_local_with_ice(
        args.relay.as_deref(),
        policy,
        stun_endpoint,
        turn.as_ref(),
    )
    .await;
    let peer = if let Some(id) = session {
        if policy == devbridge_transport::NetworkPolicy::Offline {
            return Err(DomainError::new(
                devbridge_domain::ErrorCode::PermissionDenied,
                "offline policy prevents peer request",
            ));
        }
        let client = SharedDaemonClient::at(args.socket.unwrap_or_else(default_socket_path));
        Some(client.peer_connectivity(id).await?)
    } else {
        None
    };
    Ok(serde_json::json!({"local":local,"peer":peer}))
}
