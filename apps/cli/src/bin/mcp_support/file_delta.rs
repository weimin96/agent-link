//! One owner-selected immutable package, never a source directory or remote import grant.
use agentlink_cli::batch_send::send_checked_file;
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use agentlink_files::{batch::delta, FileScope};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

fn bad() -> DomainError {
    DomainError::invalid_argument("invalid or changed owner-selected delta package")
}
#[derive(Clone)]
pub(super) struct FileDeltaTools {
    snapshot: Arc<Snapshot>,
    attempted: Arc<Mutex<BTreeSet<RequestId>>>,
}
struct Snapshot {
    _private: tempfile::TempDir,
    path: PathBuf,
    digest: String,
    size: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    session_id: SessionId,
    request_id: RequestId,
    package_sha256: String,
}
impl FileDeltaTools {
    pub(super) fn new(path: &Path) -> Result<Self, DomainError> {
        if path.extension().and_then(|s| s.to_str()) != Some("dbdelta") {
            return Err(bad());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let scope = FileScope::new("DELTA_SOURCE", parent, None)?;
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(bad)?;
        let (_, mut input) = scope.open_read(name)?;
        let n = input.metadata().map_err(|_| bad())?.len();
        if !(12..=delta::MAX_PACKAGE_BYTES).contains(&n) {
            return Err(bad());
        }
        // The package is inert; only the target holding the local anchor can inspect/import.
        if !delta::has_package_prefix(&mut input)? {
            return Err(bad());
        }
        input.seek(SeekFrom::Start(0)).map_err(|_| bad())?;
        let private = tempfile::tempdir().map_err(|_| bad())?;
        let dest = private.path().join("data.dbdelta");
        let mut output = File::create_new(&dest).map_err(|_| bad())?;
        if std::io::copy(&mut input.take(n + 1), &mut output).map_err(|_| bad())? != n {
            return Err(bad());
        }
        output.sync_all().map_err(|_| bad())?;
        let (size, digest) = agentlink_files::sha256_file(&dest)?;
        let (_, original) = scope.open_read(name)?;
        if !delta::matches_package(original, size, &digest)? {
            return Err(bad());
        }
        Ok(Self {
            snapshot: Arc::new(Snapshot {
                _private: private,
                path: dest,
                digest,
                size,
            }),
            attempted: Default::default(),
        })
    }
    pub(super) async fn call(
        &self,
        endpoint: &Path,
        name: &str,
        args: Value,
    ) -> Result<Value, DomainError> {
        let s = &self.snapshot;
        match name {
            "file.delta.inspect" if args.as_object().is_some_and(|a| a.is_empty()) => {
                Ok(json!({"package_sha256":s.digest,"package_bytes":s.size,"dispatched":false}))
            }
            "file.delta.send" => {
                let a: Send = serde_json::from_value(args).map_err(|_| bad())?;
                if a.package_sha256 != s.digest {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "different reviewed package",
                    ));
                }
                {
                    let mut ids = self.attempted.lock().await;
                    if ids.contains(&a.request_id) {
                        return Err(DomainError::new(
                            ErrorCode::RequestConflict,
                            "already attempted; inspect target before retrying",
                        ));
                    }
                    if ids.len() >= 1024 {
                        return Err(DomainError::new(
                            ErrorCode::RateLimited,
                            "delta send request capacity reached",
                        ));
                    }
                    ids.insert(a.request_id);
                }
                let to = format!("delta-{}.dbdelta", a.request_id);
                let receipt = send_checked_file(
                    endpoint,
                    a.session_id,
                    s.path.clone(),
                    "PROJECT".to_string(),
                    &to,
                    s.size,
                    &s.digest,
                )
                .await?;
                Ok(
                    json!({"state":"package_delivered","bundle":to,"member_import_verified":false,"transfer":receipt}),
                )
            }
            _ => Err(bad()),
        }
    }
}
pub(super) fn catalogue() -> [Value; 2] {
    let uuid = json!({"type":"string","format":"uuid"});
    [
        json!({"name":"file.delta.inspect","description":"Inspect the exact immutable package selected at MCP launch, not its contents or recipient state.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}}),
        json!({"name":"file.delta.send","description":"Deliver that exact package to the authorized target PROJECT root. Members are never imported remotely; on uncertain delivery inspect the exact delta-<request_id>.dbdelta path instead of replaying.","inputSchema":{"type":"object","properties":{"session_id":uuid,"request_id":uuid,"package_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}},"required":["session_id","request_id","package_sha256"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true}}),
    ]
}
