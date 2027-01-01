//! AgentLink tools update with the desktop. Inspect the trusted release
//! channel and verify version-bound signed artifacts; no standalone download
//! or executable replacement is supported.
use agentlink_domain::{DomainError, ErrorCode};
use agentlink_transport::{update, NetworkPolicy};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Subcommand)]
pub enum UpdateCommand {
    /// Check the trusted update service, without downloading executables.
    Check,
    /// Inspect the release-bound signature of a local artifact (no execution).
    Verify {
        #[arg(long)]
        artifact: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        #[arg(long)]
        version: String,
    },
}
fn denied(message: &str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, message)
}
pub async fn run(command: UpdateCommand, policy: NetworkPolicy) -> Result<Value, DomainError> {
    let key = option_env!("AGENTLINK_UPDATE_PUBLIC_KEY")
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| denied("this build has no configured signed update channel"))?;
    let current = env!("CARGO_PKG_VERSION");
    if let UpdateCommand::Verify {
        artifact,
        signature,
        version,
    } = command
    {
        if std::fs::metadata(&artifact)
            .map_err(|_| denied("artifact unavailable"))?
            .len()
            > update::MAX_ARTIFACT_BYTES as u64
        {
            return Err(denied("artifact too large"));
        }
        let bytes = std::fs::read(artifact).map_err(|_| denied("artifact unavailable"))?;
        let signature =
            std::fs::read_to_string(signature).map_err(|_| denied("signature unavailable"))?;
        update::verify_signed_version(key, &signature, &version, &bytes)?;
        return Ok(json!({"verified": true, "version": version}));
    }
    let endpoint = update::endpoint_url(
        option_env!("AGENTLINK_UPDATE_ENDPOINT")
            .ok_or_else(|| denied("this build has no configured signed update channel"))?,
    )?;
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => return Err(denied("no supported native CLI update platform")),
    };
    let client = update::release_client(policy)?;
    let feed = update::fetch_feed(&client, &endpoint).await?;
    update::validate_channel(&feed.channel)?;
    let available = update::newer(current, &feed.version)?;
    Ok(json!({
        "current_version": current,
        "latest_version": feed.version,
        "available": available,
        "platform": platform,
        "install_method": "desktop software update (bundled AgentLink CLI/MCP)",
        "standalone_available": false,
    }))
}
