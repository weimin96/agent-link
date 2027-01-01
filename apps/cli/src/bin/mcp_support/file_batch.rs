//! Optional local source envelope, enabled only by the process owner at launch.
//! It does not select a remote filesystem path and cannot approve import.
use agentlink_cli::batch_send::{deliver, BatchSource};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use agentlink_files::batch::MAX_MEMBERS;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone)]
pub(super) struct FileBatchTools {
    source: BatchSource,
    attempted: Arc<Mutex<BTreeSet<RequestId>>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    paths: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    session_id: SessionId,
    request_id: RequestId,
    manifest_sha256: String,
    paths: Vec<String>,
}

impl FileBatchTools {
    pub(super) fn new(path: &Path) -> Result<Self, DomainError> {
        Ok(Self {
            source: BatchSource::new(path)?,
            attempted: Arc::new(Mutex::new(BTreeSet::new())),
        })
    }
    pub(super) async fn call(
        &self,
        endpoint: &Path,
        name: &str,
        args: Value,
    ) -> Result<Value, DomainError> {
        let invalid = |_| DomainError::invalid_argument("batch arguments do not match schema");
        match name {
            "file.batch.preview" => {
                let input: Preview = serde_json::from_value(args).map_err(invalid)?;
                let batch = self.source.pack(input.paths).await?;
                Ok(json!({"manifest_sha256":batch.manifest_sha256(),
                    "members":batch.members(),"dispatched":false}))
            }
            "file.batch.send" => {
                let input: Send = serde_json::from_value(args).map_err(invalid)?;
                let batch = self.source.pack(input.paths).await?;
                if batch.manifest_sha256() != input.manifest_sha256 {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "batch manifest changed; inspect again before sending",
                    ));
                }
                // Dispatch at most once per request ID in this MCP process. The
                // remote path is deterministic across restarts; if the receipt
                // is unknown, inspect that actual path rather than replaying.
                {
                    let mut ids = self.attempted.lock().await;
                    if ids.contains(&input.request_id) {
                        return Err(DomainError::new(
                            ErrorCode::RequestConflict,
                            "package already attempted; inspect its receipt/path",
                        ));
                    }
                    if ids.len() >= 1024 {
                        return Err(DomainError::new(
                            ErrorCode::RateLimited,
                            "batch request capacity reached",
                        ));
                    }
                    ids.insert(input.request_id);
                }
                let to = format!("batch-{}.dbbatch", input.request_id);
                deliver(endpoint, input.session_id, batch, "PROJECT".into(), to).await
            }
            _ => Err(DomainError::invalid_argument("unknown batch tool")),
        }
    }
}
pub(super) fn catalogue() -> [Value; 2] {
    let paths = json!({"type":"array","minItems":1,"maxItems":MAX_MEMBERS,"uniqueItems":true,
        "items":{"type":"string","minLength":1,"maxLength":512}});
    let uuid = json!({"type":"string","format":"uuid"});
    [
        json!({"name":"file.batch.preview",
            "description":"Read the manifest (relative paths, sizes and digests, never file content) of explicitly chosen small files within the owner-selected local source directory. Does not send anything.",
            "inputSchema":{"type":"object","properties":{"paths":paths.clone()},"required":["paths"],"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}}),
        json!({"name":"file.batch.send",
            "description":"Send the exact previously reviewed manifest as one .dbbatch file in the current target's approved PROJECT root; requires existing file-write authority and ordinary target file authorization. The result proves only package delivery. Recipient must inspect and explicitly import locally. On an unknown receipt inspect batch-<request_id>.dbbatch; no automatic replay.",
            "inputSchema":{"type":"object","properties":{"paths":paths,"session_id":uuid.clone(),"request_id":uuid,
                "manifest_sha256":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"required":["session_id","request_id","manifest_sha256","paths"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true}}),
    ]
}
