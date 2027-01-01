//! AgentLink tools update with the desktop; historical standalone releases
//! may still be downloaded as a verified version-matched signed set.
//! No executable or running daemon is overwritten automatically.
use agentlink_domain::{DomainError, ErrorCode};
use agentlink_transport::{update, NetworkPolicy};
use clap::Subcommand;
use serde_json::{json, Value};
use std::{collections::BTreeSet, io::Write, path::PathBuf};

#[derive(Debug, Subcommand)]
pub enum UpdateCommand {
    /// Check the trusted update service, without downloading executables.
    Check,
    /// Download an existing historical signed CLI/MCP set, if offered.
    /// New releases update these bundled tools with the desktop.
    Download {
        #[arg(long)]
        out: PathBuf,
    },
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
    let items = feed
        .cli_packages
        .get(platform)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let distribution = cli_distribution(items, available)?;
    if !available || matches!(command, UpdateCommand::Check) {
        return Ok(
            json!({"current_version": current,"latest_version":feed.version,"available":available,
            "platform":platform,"install_method":distribution,
            "standalone_available":!items.is_empty()}),
        );
    }
    let UpdateCommand::Download { out } = command else {
        return Err(denied("unsupported update operation"));
    };
    if items.is_empty() {
        return Err(denied(
            "AgentLink CLI/MCP are bundled with the desktop. Use the desktop software update; no standalone download is provided.",
        ));
    }
    if !out.is_dir() {
        return Err(denied("select an existing output directory"));
    }
    let mut names = BTreeSet::new();
    let mut staged = Vec::new();
    for item in items {
        let (name, bytes) =
            update::fetch_cli_artifact(&client, &endpoint, key, &feed.version, item).await?;
        if !names.insert(name.clone()) || out.join(&name).exists() {
            return Err(denied(
                "release output already exists; no overwrite permitted",
            ));
        }
        let mut temp =
            tempfile::NamedTempFile::new_in(&out).map_err(|_| denied("cannot stage update"))?;
        temp.write_all(&bytes)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|_| denied("cannot persist update"))?;
        staged.push((name, temp));
    }
    // All bytes and signed versions have been verified before any final file is
    // published. Each final file uses no-clobber; never replace live binaries.
    let mut files = Vec::new();
    for (name, temp) in staged {
        let path = out.join(name);
        temp.persist_noclobber(&path)
            .map_err(|_| denied("output conflict; existing file preserved"))?;
        files.push(path);
    }
    Ok(
        json!({"downloaded":true,"verified":true,"version":feed.version,"files":files,
        "installed":false,"next":"stop all CLI/MCP sessions and install both matching release components"}),
    )
}

fn cli_distribution(
    items: &[update::CliArtifact],
    available: bool,
) -> Result<&'static str, DomainError> {
    if available && items.len() > 3 {
        return Err(denied("invalid CLI release artifact set"));
    }
    Ok(if items.is_empty() {
        "desktop software update (bundled AgentLink CLI/MCP)"
    } else {
        "explicit local replacement of matching legacy CLI/MCP pair"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_desktop_only_feed_reports_available_distribution_without_invented_cli_files(
    ) -> Result<(), DomainError> {
        assert!(cli_distribution(&[], true)?.starts_with("desktop"));
        // Historical standalone CLI feed; retain the old published artifact name.
        let old = update::CliArtifact {
            url: "https://fixture.invalid/devbridge.exe".into(),
            sha256: "a".repeat(64),
            signature: "fixture".into(),
        };
        assert!(cli_distribution(&[old.clone(), old.clone()], true)?.contains("legacy"));
        assert!(cli_distribution(&[old.clone(), old.clone(), old.clone(), old], true).is_err());
        Ok(())
    }
}
