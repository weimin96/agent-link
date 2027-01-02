//! Default exclusions for scoped file operations. Match whole path components
//! (and only final extensions), not arbitrary substrings in ordinary projects.
use agentlink_domain::{DomainError, ErrorCode};
use std::path::{Component, Path};

const NAMES: &[&str] = &[
    ".env",
    ".git",
    ".ssh",
    ".aws",
    ".docker",
    ".kube",
    ".gnupg",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "id_ecdsa_sk",
    "id_ed25519_sk",
    "credentials",
    "credentials.toml",
    "secrets.json",
    // AgentLink local vault (Unix and Windows). Includes DB and transient sidecars.
    ".agentlink",
    // Retired profiles remain private even though the app never adopts them.
    ".devbridge",
    ".devbridge-ipc",
    ".devbridge-local-ipc",
    ".devbridge-credentials-v2",
    "devbridge-credentials-v2",
    ".devbridge-profile-v1",
    ".devbridge-vault-initialized-v1",
    ".devbridge-keychain-era-isolated-v1",
    ".agentlink-legacy-vault-v1",
    ".agentlink-ipc",
    ".agentlink-profile-init-v1.lock",
    ".agentlink-credentials-v2",
    "agentlink-credentials-v2",
    ".agentlink-profile-v1",
    ".agentlink-vault-initialized-v1",
    ".agentlink-local-ipc",
];
const EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "kdbx", "jks", "keystore", "ovpn", "p8", "ppk",
];

pub(crate) fn is_sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    NAMES.contains(&lower.as_str())
        || lower.starts_with(".env.")
        || lower.starts_with(".devbridge-part-")
        || lower.starts_with(".devbridge-meta-")
        || lower.starts_with(".agentlink-part-")
        || lower.starts_with(".agentlink-meta-")
        || lower.starts_with(".agentlink-dir-stage-")
        || lower.starts_with(".agentlink-dir-spool-")
        || lower.starts_with("controller-pushes.sqlite")
        || lower.starts_with("controller-pulls.sqlite")
        || lower
            .rsplit_once('.')
            .is_some_and(|(_, ext)| EXTENSIONS.contains(&ext))
}

pub(crate) fn ensure_shareable_path(path: &Path) -> Result<(), DomainError> {
    let forbidden = || DomainError::new(ErrorCode::PermissionDenied, "path is not shareable");
    let mut components = path.components().peekable();
    while let Some(part) = components.next() {
        let Component::Normal(name) = part else {
            continue;
        };
        let name = name.to_str().ok_or_else(forbidden)?;
        if name.eq_ignore_ascii_case(".agentlink") {
            // The designated workspace is intentionally shareable. All other
            // siblings and the app-data parent itself are private.
            if !matches!(components.peek(),Some(Component::Normal(child)) if child.to_str()==Some("workspace"))
            {
                return Err(forbidden());
            }
        } else if is_sensitive_name(name) {
            return Err(forbidden());
        }
    }
    #[cfg(windows)]
    {
        // Windows also stores private app data in actual AppData roots (not
        // arbitrary user projects named AgentLink). Use the resolved profile
        // path of these known OS-scoped roots, including case aliases.
        let normalized = |p: &Path| {
            p.to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches("//?/")
                .to_lowercase()
        };
        let candidate = normalized(path);
        for variable in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(variable)
                .map(std::path::PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                let root = root.canonicalize().unwrap_or(root);
                for app in ["AgentLink", "AgentLink-data", "DevBridge"] {
                    let private = normalized(&root.join(app));
                    if candidate == private
                        || candidate
                            .strip_prefix(&private)
                            .is_some_and(|s| s.starts_with('/'))
                    {
                        return Err(forbidden());
                    }
                }
            }
        }
    }
    Ok(())
}
