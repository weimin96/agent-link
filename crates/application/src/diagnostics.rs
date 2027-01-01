//! Offline, user-initiated diagnostics. No identities, addresses, environment values,
//! file contents, logs or arbitrary commands enter the export format.
pub mod history;

use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;

const MAX_REPORT_BYTES: u64 = 64 * 1024;
const PROBES: &[(&str, &[&str])] = &[
    ("node", &["--version"]),
    ("java", &["-version"]),
    ("git", &["--version"]),
    ("cargo", &["--version"]),
    ("go", &["version"]),
    ("python3", &["--version"]),
];
const LOCKFILES: &[(&str, &str)] = &[
    ("npm", "package-lock.json"),
    ("pnpm", "pnpm-lock.yaml"),
    ("yarn", "yarn.lock"),
    ("cargo", "Cargo.lock"),
    ("go", "go.sum"),
    ("python", "poetry.lock"),
    ("uv", "uv.lock"),
];
const PRESENCE: &[(&str, &str)] = &[
    ("config.env", ".env"),
    ("config.env_example", ".env.example"),
    ("artifact.dist", "dist"),
    ("artifact.build", "build"),
    ("artifact.target", "target"),
];
const MAX_LOCK_BYTES: u64 = 8 * 1024 * 1024;
const PROJECT_MARKERS: &[(&str, &str)] = &[
    ("rust", "Cargo.toml"),
    ("node", "package.json"),
    ("maven", "pom.xml"),
    ("gradle", "build.gradle"),
    ("gradle_kotlin", "build.gradle.kts"),
    ("python", "pyproject.toml"),
    ("go", "go.mod"),
    ("git", ".git"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingEnvironmentApproval {
    pub retain_baseline: bool,
    pub peer: agentlink_domain::DeviceId,
    pub session: agentlink_domain::SessionId,
    pub request: agentlink_protocol::EnvironmentRequest,
    pub local_project: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticContent {
    pub collected_at: chrono::DateTime<chrono::Utc>,
    pub platform: String,
    pub architecture: String,
    pub pointer_bits: u32,
    pub app_version: String,
    pub tool_versions: BTreeMap<String, ToolProbe>,
    pub project_markers: Option<BTreeMap<String, bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_facts: Option<BTreeMap<String, ProjectFact>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loopback_ports: Option<BTreeMap<u16, LoopbackProbe>>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortReachability {
    Reachable,
    Refused,
    Timeout,
    Unavailable,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LoopbackProbe {
    pub ipv4: PortReachability,
    pub ipv6: PortReachability,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectFact {
    Missing,
    Present,
    Unavailable,
    TooLarge,
    Fingerprint { sha256: String },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolProbe {
    NotRequested,
    Unavailable,
    Failed,
    Timeout,
    Unrecognized,
    Version { value: String },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticBundle {
    pub schema_version: u32,
    pub content: DiagnosticContent,
    pub content_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticDifference {
    pub item: String,
    pub left: serde_json::Value,
    pub right: serde_json::Value,
}

fn canonical_hash(content: &DiagnosticContent) -> Result<String, DomainError> {
    let bytes = serde_json::to_vec(content).map_err(|_| {
        DomainError::new(ErrorCode::InternalError, "cannot encode diagnostic content")
    })?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn valid_version_token(value: &str) -> bool {
    let mut chars = value.chars();
    value.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_digit())
        && value.contains('.')
        && chars.all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '_' | '+'))
}
fn extract_version(output: &[u8]) -> Option<String> {
    std::str::from_utf8(output)
        .ok()?
        .split_whitespace()
        .find_map(|word| {
            let token = word.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')' | ','));
            let token = token
                .strip_prefix("go")
                .or_else(|| token.strip_prefix('v'))
                .unwrap_or(token);
            valid_version_token(token).then(|| token.to_owned())
        })
}

/// Explicitly opted-in probes use fixed executable/arguments, a fresh empty cwd,
/// only absolute PATH entries, no inherited environment values or shell.
async fn probe(tool: &str, args: &[&str], cwd: &Path) -> ToolProbe {
    let Some(path) = std::env::var_os("PATH") else {
        return ToolProbe::Unavailable;
    };
    let dirs = std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .collect::<Vec<_>>();
    let Ok(path) = std::env::join_paths(dirs) else {
        return ToolProbe::Unavailable;
    };
    let mut command = tokio::process::Command::new(tool);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return ToolProbe::Unavailable;
    };
    let Some(stdout) = child.stdout.take() else {
        return ToolProbe::Failed;
    };
    let Some(stderr) = child.stderr.take() else {
        return ToolProbe::Failed;
    };
    let task = async {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut out = stdout.take(1025);
        let mut err = stderr.take(1025);
        let (ra, rb) = tokio::join!(out.read_to_end(&mut a), err.read_to_end(&mut b));
        if ra.is_err() || rb.is_err() || a.len() > 1024 || b.len() > 1024 {
            return ToolProbe::Failed;
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return ToolProbe::Failed;
        }
        a.push(b'\n');
        a.extend(b);
        extract_version(&a).map_or(ToolProbe::Unrecognized, |value| ToolProbe::Version {
            value,
        })
    };
    match tokio::time::timeout(Duration::from_secs(3), task).await {
        Ok(status) => status,
        Err(_) => ToolProbe::Timeout,
    }
}

pub async fn collect_diagnostics(
    project: Option<&Path>,
    probe_tools: bool,
) -> Result<DiagnosticBundle, DomainError> {
    let project_markers = if let Some(root) = project {
        let root = root
            .canonicalize()
            .map_err(|_| DomainError::invalid_argument("project directory inaccessible"))?;
        if !root.is_dir() {
            return Err(DomainError::invalid_argument("project must be a directory"));
        }
        Some(
            PROJECT_MARKERS
                .iter()
                .map(|(key, marker)| {
                    (
                        (*key).to_owned(),
                        std::fs::symlink_metadata(root.join(marker))
                            .is_ok_and(|m| !m.file_type().is_symlink()),
                    )
                })
                .collect(),
        )
    } else {
        None
    };
    let empty = tempfile::tempdir().map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "cannot create isolated probe directory",
        )
    })?;
    let mut tool_versions = BTreeMap::new();
    for &(tool, args) in PROBES {
        let status = if probe_tools {
            probe(tool, args, empty.path()).await
        } else {
            ToolProbe::NotRequested
        };
        tool_versions.insert(tool.to_owned(), status);
    }
    let content = DiagnosticContent {
        collected_at: chrono::Utc::now(),
        platform: std::env::consts::OS.to_owned(),
        architecture: std::env::consts::ARCH.to_owned(),
        pointer_bits: usize::BITS,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        tool_versions,
        project_markers,
        project_facts: None,
        loopback_ports: None,
    };
    Ok(DiagnosticBundle {
        schema_version: 1,
        content_sha256: canonical_hash(&content)?,
        content,
    })
}
/// Explicit enhanced inspection. Fixed catalog only; hash regular lockfiles
/// through the anchored scope and inspect only existence of configuration/artifact markers.
pub async fn collect_environment_snapshot(
    project: Option<&Path>,
    probe_tools: bool,
) -> Result<DiagnosticBundle, DomainError> {
    let mut bundle = collect_diagnostics(project, probe_tools).await?;
    if let Some(root) = project {
        let root = root.to_path_buf();
        let facts = tokio::task::spawn_blocking(
            move || -> Result<BTreeMap<String, ProjectFact>, DomainError> {
                let scope = agentlink_files::FileScope::new("DIAGNOSTICS", &root, None)?;
                let mut facts = BTreeMap::new();
                let presence =
                    |name: &str| match std::fs::symlink_metadata(scope.canonical_root().join(name))
                    {
                        Ok(meta) if !meta.file_type().is_symlink() => ProjectFact::Present,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ProjectFact::Missing,
                        _ => ProjectFact::Unavailable,
                    };
                for &(name, path) in PRESENCE {
                    facts.insert(name.into(), presence(path));
                }
                for &(name, path) in LOCKFILES {
                    let fact = if presence(path) == ProjectFact::Missing {
                        ProjectFact::Missing
                    } else {
                        match scope.open_read(path) {
                            Ok((_, mut file)) => match file.metadata() {
                                Ok(meta) if meta.is_file() && meta.len() <= MAX_LOCK_BYTES => {
                                    let mut reader =
                                        Read::by_ref(&mut file).take(MAX_LOCK_BYTES + 1);
                                    let mut hash = Sha256::new();
                                    let mut buf = [0u8; 64 * 1024];
                                    let mut count = 0u64;
                                    let mut failed = false;
                                    loop {
                                        match reader.read(&mut buf) {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                count += n as u64;
                                                hash.update(&buf[..n]);
                                            }
                                            Err(_) => {
                                                failed = true;
                                                break;
                                            }
                                        }
                                    }
                                    if count > MAX_LOCK_BYTES {
                                        ProjectFact::TooLarge
                                    } else if failed
                                        || count != meta.len()
                                        || !file.metadata().is_ok_and(|after| {
                                            after.len() == meta.len()
                                                && after.modified().ok() == meta.modified().ok()
                                        })
                                    {
                                        ProjectFact::Unavailable
                                    } else {
                                        ProjectFact::Fingerprint {
                                            sha256: hex::encode(hash.finalize()),
                                        }
                                    }
                                }
                                Ok(meta) if meta.len() > MAX_LOCK_BYTES => ProjectFact::TooLarge,
                                _ => ProjectFact::Unavailable,
                            },
                            Err(_) => ProjectFact::Unavailable,
                        }
                    };
                    facts.insert(format!("lock.{name}"), fact);
                }
                Ok(facts)
            },
        )
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "project inspection interrupted")
        })??;
        bundle.content.project_facts = Some(facts);
        bundle.schema_version = 2;
        bundle.content_sha256 = canonical_hash(&bundle.content)?;
    }
    bundle.validate()?;
    Ok(bundle)
}

/// Only exact approved local loopback endpoints are probed; no scanning,
/// no host parameter, no application payload or service health claim.
async fn probe_port(address: std::net::SocketAddr) -> PortReachability {
    match tokio::time::timeout(
        Duration::from_millis(250),
        tokio::net::TcpStream::connect(address),
    )
    .await
    {
        Ok(Ok(stream)) => {
            drop(stream);
            PortReachability::Reachable
        }
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            PortReachability::Refused
        }
        Ok(Err(_)) => PortReachability::Unavailable,
        Err(_) => PortReachability::Timeout,
    }
}
pub async fn collect_live_snapshot(
    project: Option<&Path>,
    probe_tools: bool,
    ports: &[u16],
) -> Result<DiagnosticBundle, DomainError> {
    agentlink_protocol::EnvironmentRequest {
        probe_tools,
        include_project: project.is_some(),
        loopback_ports: ports.to_vec(),
    }
    .validate()?;
    let mut bundle = collect_environment_snapshot(project, probe_tools).await?;
    if !ports.is_empty() {
        let mut observed = BTreeMap::new();
        for &port in ports {
            let (ipv4, ipv6) = tokio::join!(
                probe_port(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
                probe_port(std::net::SocketAddr::from((
                    std::net::Ipv6Addr::LOCALHOST,
                    port
                )))
            );
            observed.insert(port, LoopbackProbe { ipv4, ipv6 });
        }
        bundle.content.loopback_ports = Some(observed);
        bundle.schema_version = 2;
        bundle.content_sha256 = canonical_hash(&bundle.content)?;
    }
    bundle.validate()?;
    Ok(bundle)
}
impl DiagnosticBundle {
    pub fn validate(&self) -> Result<(), DomainError> {
        let c = &self.content;
        let valid_symbol = |v: &str| {
            !v.is_empty()
                && v.len() <= 40
                && v.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        };
        let valid_facts = match (self.schema_version, c.project_facts.as_ref()) {
            (1, None) => c.loopback_ports.is_none(),
            (2, None) => c.loopback_ports.is_some(),
            (2, Some(facts)) => {
                facts.len() == LOCKFILES.len() + PRESENCE.len()
                    && facts.iter().all(|(key, value)| {
                        if LOCKFILES
                            .iter()
                            .any(|(name, _)| key == &format!("lock.{name}"))
                        {
                            match value {
                                ProjectFact::Present => false,
                                ProjectFact::Fingerprint { sha256 } => {
                                    sha256.len() == 64
                                        && sha256.bytes().all(|b| {
                                            b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
                                        })
                                }
                                _ => true,
                            }
                        } else {
                            PRESENCE.iter().any(|(name, _)| key == name)
                                && matches!(
                                    value,
                                    ProjectFact::Missing
                                        | ProjectFact::Present
                                        | ProjectFact::Unavailable
                                )
                        }
                    })
            }
            _ => false,
        };
        if !valid_facts
            || c.loopback_ports
                .as_ref()
                .is_some_and(|ports| ports.is_empty() || ports.len() > 8 || ports.contains_key(&0))
            || !valid_symbol(&c.platform)
            || !valid_symbol(&c.architecture)
            || !valid_symbol(&c.app_version)
            || !matches!(c.pointer_bits, 32 | 64)
            || c.tool_versions.len() != PROBES.len()
            || c.tool_versions.iter().any(|(k, v)| {
                !PROBES.iter().any(|(name, _)| name == k)
                    || matches!(v,ToolProbe::Version {value} if !valid_version_token(value))
            })
            || c.project_markers.as_ref().is_some_and(|m| {
                m.len() != PROJECT_MARKERS.len()
                    || m.keys()
                        .any(|k| !PROJECT_MARKERS.iter().any(|(name, _)| name == k))
            })
            || canonical_hash(c)? != self.content_sha256
        {
            return Err(DomainError::invalid_argument(
                "diagnostic format or content digest invalid",
            ));
        }
        Ok(())
    }
    pub fn save_new(&self, path: &Path) -> Result<(), DomainError> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "cannot create diagnostic staging file",
            )
        })?;
        let output = serde_json::to_vec_pretty(self).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "cannot serialize diagnostic")
        })?;
        temp.write_all(&output)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot persist diagnostic"))?;
        temp.persist_noclobber(path).map_err(|_| {
            DomainError::new(
                ErrorCode::RequestConflict,
                "destination exists or cannot be committed",
            )
        })?;
        Ok(())
    }
    pub fn read(path: &Path) -> Result<Self, DomainError> {
        let file = std::fs::File::open(path)
            .map_err(|_| DomainError::invalid_argument("diagnostic file inaccessible"))?;
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_REPORT_BYTES)
        {
            return Err(DomainError::invalid_argument(
                "diagnostic must be a regular file under 64 KiB",
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_REPORT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| DomainError::invalid_argument("cannot read diagnostic"))?;
        if bytes.len() as u64 > MAX_REPORT_BYTES {
            return Err(DomainError::invalid_argument("diagnostic too large"));
        }
        let bundle: Self = serde_json::from_slice(&bytes)
            .map_err(|_| DomainError::invalid_argument("invalid diagnostic JSON"))?;
        bundle.validate()?;
        Ok(bundle)
    }
}

pub fn compare_diagnostics(
    left: &DiagnosticBundle,
    right: &DiagnosticBundle,
) -> Result<Vec<DiagnosticDifference>, DomainError> {
    left.validate()?;
    right.validate()?;
    let mut diffs = Vec::new();
    let mut add = |item: String, left: serde_json::Value, right: serde_json::Value| {
        if left != right {
            diffs.push(DiagnosticDifference { item, left, right });
        }
    };
    use serde_json::json;
    add(
        "platform".to_owned(),
        json!(left.content.platform),
        json!(right.content.platform),
    );
    add(
        "architecture".to_owned(),
        json!(left.content.architecture),
        json!(right.content.architecture),
    );
    add(
        "pointer_bits".to_owned(),
        json!(left.content.pointer_bits),
        json!(right.content.pointer_bits),
    );
    add(
        "app_version".to_owned(),
        json!(left.content.app_version),
        json!(right.content.app_version),
    );
    for &(tool, _) in PROBES {
        add(
            format!("tool.{tool}"),
            json!(left.content.tool_versions.get(tool)),
            json!(right.content.tool_versions.get(tool)),
        );
    }
    for &(name, _) in PROJECT_MARKERS {
        add(
            format!("project.{name}"),
            json!(left
                .content
                .project_markers
                .as_ref()
                .and_then(|m| m.get(name))),
            json!(right
                .content
                .project_markers
                .as_ref()
                .and_then(|m| m.get(name))),
        );
    }
    let facts = LOCKFILES
        .iter()
        .map(|(name, _)| format!("lock.{name}"))
        .chain(PRESENCE.iter().map(|(name, _)| (*name).to_owned()));
    for name in facts {
        add(
            format!("project.{name}"),
            json!(left
                .content
                .project_facts
                .as_ref()
                .and_then(|m| m.get(&name))),
            json!(right
                .content
                .project_facts
                .as_ref()
                .and_then(|m| m.get(&name))),
        );
    }
    let ports: BTreeMap<u16, ()> = left
        .content
        .loopback_ports
        .iter()
        .flat_map(|m| m.keys())
        .chain(right.content.loopback_ports.iter().flat_map(|m| m.keys()))
        .map(|&port| (port, ()))
        .collect();
    for port in ports.keys() {
        add(
            format!("loopback.{port}"),
            json!(left
                .content
                .loopback_ports
                .as_ref()
                .and_then(|m| m.get(port))),
            json!(right
                .content
                .loopback_ports
                .as_ref()
                .and_then(|m| m.get(port))),
        );
    }
    Ok(diffs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn exact_loopback_probe_reports_actual_connectivity_and_rejects_invalid_scope(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let report = collect_live_snapshot(None, false, &[port]).await?;
        let ports = report
            .content
            .loopback_ports
            .as_ref()
            .ok_or("missing ports")?;
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[&port].ipv4, PortReachability::Reachable);
        assert!(report.content.project_facts.is_none());
        assert!(collect_live_snapshot(None, false, &[port, port])
            .await
            .is_err());
        assert!(collect_live_snapshot(None, false, &[0]).await.is_err());
        assert!(
            collect_live_snapshot(None, false, &[1, 2, 3, 4, 5, 6, 7, 8, 9])
                .await
                .is_err()
        );
        Ok(())
    }
    #[tokio::test]
    async fn enhanced_project_snapshot_reports_only_catalog_and_bounded_hashes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join(".env"), "SECRET_SYNTHETIC")?;
        std::fs::write(root.path().join("package-lock.json"), "lock fixture")?;
        let huge = std::fs::File::create(root.path().join("Cargo.lock"))?;
        huge.set_len(MAX_LOCK_BYTES + 1)?;
        let legacy = collect_diagnostics(Some(root.path()), false).await?;
        assert_eq!(legacy.schema_version, 1);
        assert!(legacy.content.project_facts.is_none());
        let enhanced = collect_environment_snapshot(Some(root.path()), false).await?;
        let facts = enhanced
            .content
            .project_facts
            .as_ref()
            .ok_or("missing facts")?;
        assert_eq!(facts.get("config.env"), Some(&ProjectFact::Present));
        assert_eq!(
            facts.get("lock.npm"),
            Some(&ProjectFact::Fingerprint {
                sha256: hex::encode(Sha256::digest(b"lock fixture"))
            })
        );
        assert_eq!(facts.get("lock.cargo"), Some(&ProjectFact::TooLarge));
        assert!(!serde_json::to_string(&enhanced)?.contains("SECRET_SYNTHETIC"));
        assert!(!serde_json::to_string(&enhanced)?.contains("lock fixture"));
        let diff = compare_diagnostics(&legacy, &enhanced)?;
        assert!(diff.iter().any(|d| d.item == "project.lock.npm"));
        let mut changed = enhanced.clone();
        let map = changed
            .content
            .project_facts
            .as_mut()
            .ok_or("missing facts")?;
        map.remove("lock.npm");
        map.insert("attacker_key".into(), ProjectFact::Present);
        changed.content_sha256 = canonical_hash(&changed.content)?;
        assert!(changed.validate().is_err());
        Ok(())
    }
    #[tokio::test]
    async fn offline_bundle_has_no_identity_paths_or_contents_and_detects_tampering(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("package.json"), "SECRET_SENTINEL_123")?;
        let report = collect_diagnostics(Some(root.path()), false).await?;
        let json = serde_json::to_string(&report)?;
        assert!(!json.contains("SECRET_SENTINEL_123"));
        assert!(!json.contains(root.path().to_string_lossy().as_ref()));
        assert_eq!(
            report
                .content
                .project_markers
                .as_ref()
                .and_then(|m| m.get("node")),
            Some(&true)
        );
        assert!(report
            .content
            .tool_versions
            .values()
            .all(|v| *v == ToolProbe::NotRequested));
        let target = root.path().join("diagnostics.json");
        report.save_new(&target)?;
        assert_eq!(DiagnosticBundle::read(&target)?, report);
        assert!(report.save_new(&target).is_err());
        let mut changed = report.clone();
        changed.content.platform = "tampered".to_owned();
        assert!(compare_diagnostics(&report, &changed).is_err());
        assert!(compare_diagnostics(&report, &report)?.is_empty());
        let other = collect_diagnostics(None, false).await?;
        assert!(compare_diagnostics(&report, &other)?
            .iter()
            .any(|diff| diff.item == "project.node"));
        assert_eq!(
            extract_version(b"git version 2.40.0 SECRET=abcdef"),
            Some("2.40.0".to_owned())
        );
        assert_eq!(extract_version(b"SECRET=not-a-version"), None);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveEnvironmentComparison {
    pub session_id: agentlink_domain::SessionId,
    pub target_device_id: agentlink_domain::DeviceId,
    pub local: DiagnosticBundle,
    pub target: DiagnosticBundle,
    pub differences: Vec<DiagnosticDifference>,
}
/// Local project path never enters the remote protocol. The target chooses
/// its own configured file scope and explicitly approves the snapshot.
pub async fn compare_live_environment(
    session: &crate::ControllerSession,
    request: agentlink_protocol::EnvironmentRequest,
    local_project: Option<&Path>,
) -> Result<LiveEnvironmentComparison, DomainError> {
    let (local, target) = tokio::join!(
        collect_live_snapshot(local_project, request.probe_tools, &request.loopback_ports),
        session.query_environment(request.clone())
    );
    let local = local?;
    let target = target?;
    if session.is_closed() {
        return Err(DomainError::new(
            ErrorCode::SessionRevoked,
            "environment comparison session stopped",
        ));
    }
    let differences = compare_diagnostics(&local, &target)?;
    Ok(LiveEnvironmentComparison {
        session_id: session.session_id,
        target_device_id: session.target_device_id,
        local,
        target,
        differences,
    })
}
