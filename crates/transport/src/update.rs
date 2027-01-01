//! Version-bound signed artifacts for the explicitly invoked online updater.
use agentlink_domain::{DomainError, ErrorCode};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use reqwest::{redirect::Policy, Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, time::Duration};

pub const MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;
const MAX_FEED_BYTES: usize = 128 * 1024;

fn denied(message: impl Into<String>) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, message)
}
fn network() -> DomainError {
    DomainError::new(ErrorCode::NetworkFailure, "update service unavailable")
}
pub fn endpoint_url(raw: &str) -> Result<Url, DomainError> {
    let url = Url::parse(raw).map_err(|_| denied("invalid release URL"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(denied("verified HTTPS release endpoint required"));
    }
    Ok(url)
}
pub fn artifact_url(feed: &Url, raw: &str) -> Result<Url, DomainError> {
    let url = endpoint_url(raw)?;
    if url.origin() != feed.origin() {
        return Err(denied(
            "artifact origin differs from trusted release endpoint",
        ));
    }
    Ok(url)
}
fn decoded(raw: &str) -> Result<String, DomainError> {
    String::from_utf8(
        STANDARD
            .decode(raw.trim())
            .map_err(|_| denied("invalid update signature"))?,
    )
    .map_err(|_| denied("invalid update signature encoding"))
}
/// Tauri's signer binds the app version in the signed trusted comment. Check
/// that after cryptographic verification, not just the server's JSON version.
pub fn verify_signed_version(
    key: &str,
    signature: &str,
    version: &str,
    bytes: &[u8],
) -> Result<(), DomainError> {
    let (pk, sig) = update_verification(key, signature)?;
    pk.verify(bytes, &sig, true)
        .map_err(|_| denied("update signature verification failed"))?;
    verify_version_comment(&sig, version)
}

fn update_verification(key: &str, signature: &str) -> Result<(PublicKey, Signature), DomainError> {
    let pk = PublicKey::decode(&decoded(key)?).map_err(|_| denied("invalid pinned update key"))?;
    let sig =
        Signature::decode(&decoded(signature)?).map_err(|_| denied("invalid update signature"))?;
    Ok((pk, sig))
}

fn verify_version_comment(sig: &Signature, version: &str) -> Result<(), DomainError> {
    let mut fields = sig
        .trusted_comment()
        .split('\t')
        .filter_map(|part| part.strip_prefix("version:"));
    if fields.next() != Some(version) || fields.next().is_some() {
        return Err(denied(
            "signed release version differs from announced version",
        ));
    }
    Ok(())
}
/// Verify a staged artifact without loading an entire modern, prehashed
/// Minisign release into memory. Exactly the same trusted key/comment contract
/// as the byte-slice verifier; nothing is trusted until both checks succeed.
pub fn verify_signed_version_reader(
    key: &str,
    signature: &str,
    version: &str,
    reader: impl Read,
) -> Result<(), DomainError> {
    let (pk, sig) = update_verification(key, signature)?;
    let mut reader = reader.take(MAX_ARTIFACT_BYTES as u64 + 1);
    match pk.verify_stream(&sig) {
        Ok(mut verifier) => {
            let mut buffer = [0; 64 * 1024];
            let mut count = 0usize;
            loop {
                let n = match reader.read(&mut buffer) {
                    Ok(n) => n,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(network()),
                };
                if n == 0 {
                    break;
                }
                count += n;
                if count > MAX_ARTIFACT_BYTES {
                    return Err(denied("update exceeds configured size bound"));
                }
                verifier.update(&buffer[..n]);
            }
            verifier
                .finalize()
                .map_err(|_| denied("update signature verification failed"))?;
        }
        // Preserve the existing verified legacy signature contract. Older,
        // non-prehashed signatures cannot be streamed by minisign-verify.
        Err(minisign_verify::Error::UnsupportedLegacyMode) => {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(|_| network())?;
            if bytes.len() > MAX_ARTIFACT_BYTES {
                return Err(denied("update exceeds configured size bound"));
            }
            pk.verify(&bytes, &sig, true)
                .map_err(|_| denied("update signature verification failed"))?;
        }
        Err(_) => return Err(denied("update signature verification failed")),
    }
    verify_version_comment(&sig, version)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliArtifact {
    pub url: String,
    pub sha256: String,
    pub signature: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateFeed {
    pub version: String,
    pub channel: String,
    #[serde(default)]
    pub cli_packages: BTreeMap<String, Vec<CliArtifact>>,
}
pub fn expected_channel() -> &'static str {
    option_env!("AGENTLINK_UPDATE_CHANNEL")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("signed-release")
}
pub fn validate_channel(offered: &str) -> Result<(), DomainError> {
    let expected = expected_channel();
    if !matches!(expected, "signed-release" | "internal-update") || offered != expected {
        return Err(denied(
            "update channel does not match the installed release",
        ));
    }
    Ok(())
}

pub fn newer(current: &str, offered: &str) -> Result<bool, DomainError> {
    let version =
        |value: &str| semver::Version::parse(value).map_err(|_| denied("invalid release version"));
    Ok(version(offered)? > version(current)?)
}

pub fn release_client(policy: crate::NetworkPolicy) -> Result<Client, DomainError> {
    if matches!(
        policy,
        crate::NetworkPolicy::Offline | crate::NetworkPolicy::RelayOnly
    ) {
        return Err(denied("network policy forbids independent update requests"));
    }
    Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| network())
}
async fn bounded_get(client: &Client, url: Url, limit: usize) -> Result<Vec<u8>, DomainError> {
    let mut response = client.get(url).send().await.map_err(|_| network())?;
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return Err(network());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| network())? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(denied("update exceeds configured size bound"));
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}
pub async fn fetch_feed(client: &Client, endpoint: &Url) -> Result<UpdateFeed, DomainError> {
    let bytes = bounded_get(client, endpoint.clone(), MAX_FEED_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| denied("invalid release manifest"))
}
pub async fn fetch_cli_artifact(
    client: &Client,
    endpoint: &Url,
    key: &str,
    version: &str,
    item: &CliArtifact,
) -> Result<(String, Vec<u8>), DomainError> {
    let url = artifact_url(endpoint, &item.url)?;
    let filename = url
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .filter(|name| {
            !name.is_empty()
                && *name != "."
                && *name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .ok_or_else(|| denied("invalid release artifact name"))?
        .to_owned();
    let bytes = bounded_get(client, url, MAX_ARTIFACT_BYTES).await?;
    if hex_digest(&bytes) != item.sha256 {
        return Err(denied("release artifact checksum mismatch"));
    }
    verify_signed_version(key, &item.signature, version, &bytes)?;
    Ok((filename, bytes))
}
fn hex_digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
#[cfg(test)]
mod tests {
    use super::*;
    // Public-only fixture generated by Tauri CLI 2.13.1 signer sign
    // --app-version 0.2.0 with an ephemeral key subsequently destroyed.
    const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDNGQTQ1MUUwRDFBRDk4MUIKUldRYm1LM1I0RkdrUDNIUmtoQkpiMnB3UzVBWjU0eG9qNmFkcUxBVHpNUm5KRytJaFc5YjdaSUIK";
    const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRYm1LM1I0RkdrUHphWDczU1hzRlhnQ3FIWE1Pd01OR3NKWnYzMkozOC9FQjJwZDVhZjJPVk42QmY3U2EwUXJOUE1XejhPQVY1bS9WMitNVnRpMmw2UGtJc2hBUHNadndzPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4Mzc1NzQyCWZpbGU6Zml4dHVyZS5iaW4JdmVyc2lvbjowLjIuMApzYkdLQkxscDJVNkV4THFXc2k2dW5WSm51bGpVY3p6dUVaQVN1YUNTVFdwNVU4RG1GT1MwaitnU05tSXRId2M4bDV1eEE3bFpMWXVEOXQzcTYrcmhBQT09Cg==";
    // Bytes of an existing signed test payload; a rename invalidates the signature.
    const PAYLOAD: &[u8] = b"devbridge synthetic release payload v0.2.0";
    #[test]
    fn streamed_tauri_signature_preserves_key_version_and_content_verification(
    ) -> Result<(), DomainError> {
        // Force many partial reads, just like a staged file read in chunks.
        struct ShortReads<'a>(&'a [u8]);
        impl Read for ShortReads<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let size = out.len().min(3);
                self.0.read(&mut out[..size])
            }
        }
        verify_signed_version_reader(KEY, SIGNATURE, "0.2.0", ShortReads(PAYLOAD))?;
        assert!(verify_signed_version_reader(KEY, SIGNATURE, "0.3.0", PAYLOAD).is_err());
        assert!(verify_signed_version_reader(KEY, SIGNATURE, "0.2.0", &b"tampered"[..]).is_err());
        assert!(verify_signed_version_reader("wrong key", SIGNATURE, "0.2.0", PAYLOAD).is_err());
        assert!(verify_signed_version_reader(
            KEY,
            SIGNATURE,
            "0.2.0",
            &PAYLOAD[..PAYLOAD.len() - 1]
        )
        .is_err());
        Ok(())
    }
    #[test]
    fn actual_tauri_signature_rejects_tampered_bytes_key_or_version() -> Result<(), DomainError> {
        verify_signed_version(KEY, SIGNATURE, "0.2.0", PAYLOAD)?;
        assert!(verify_signed_version(KEY, SIGNATURE, "0.3.0", PAYLOAD).is_err());
        assert!(verify_signed_version(KEY, SIGNATURE, "0.2.0", b"tampered").is_err());
        assert!(verify_signed_version("wrong key", SIGNATURE, "0.2.0", PAYLOAD).is_err());
        let signature =
            STANDARD.encode(decoded(SIGNATURE)?.replace("version:0.2.0", "version:0.3.0"));
        assert!(verify_signed_version(KEY, &signature, "0.3.0", PAYLOAD).is_err());
        Ok(())
    }
    #[test]
    fn versions_and_origin_and_policy() -> Result<(), DomainError> {
        let base = endpoint_url("https://example.com/latest.json")?;
        assert!(artifact_url(&base, "https://example.com/0.2.0/setup.exe").is_ok());
        assert!(artifact_url(&base, "http://example.com/setup.exe").is_err());
        assert!(artifact_url(&base, "https://other.example.com/setup.exe").is_err());
        assert!(artifact_url(&base, "https://example.com:444/setup.exe").is_err());
        assert!(newer("0.1.0-dev", "0.1.0")?);
        assert!(!newer("0.2.0", "0.1.0")?);
        assert!(!newer("0.2.0", "0.2.0")?);
        assert!(newer("0.2.0", "bad").is_err());
        assert!(release_client(crate::NetworkPolicy::Offline).is_err());
        assert!(release_client(crate::NetworkPolicy::RelayOnly).is_err());
        Ok(())
    }
}
