//! Directory cursors are scoped to this session and immutable snapshot.
//! A request without a cursor is a fresh scan; TTL/eviction requires refresh.
use super::*;
use agentlink_files::FileEntry;
use std::{
    collections::VecDeque,
    time::{Duration as StdDuration, Instant},
};

const MAX_SNAPSHOTS: usize = 4;
const TTL: StdDuration = StdDuration::from_secs(120);
// The narrower payload budget leaves room for the bounded cursor, envelope
// fields and Noise overhead; account for actual JSON escaping, not path.len().
const ENTRY_BUDGET: usize = agentlink_protocol::MAX_CONTROL_MESSAGE_BYTES - 2048;
const MAX_LIMIT: u16 = 256;

#[derive(Default)]
pub(super) struct Snapshots(VecDeque<Snapshot>);
struct Snapshot {
    id: RequestId,
    path: String,
    root: String,
    entries: Vec<FileEntry>,
    partial: bool,
    created: Instant,
}
impl Snapshots {
    pub(super) async fn page(
        &mut self,
        scope: Arc<FileScope>,
        request: FileListRequestBody,
        revoke: watch::Receiver<bool>,
        deadline: chrono::DateTime<Utc>,
    ) -> Result<FileListResponseBody, DomainError> {
        if request.limit.is_some_and(|n| n == 0 || n > MAX_LIMIT) {
            return Err(DomainError::invalid_argument(
                "directory page limit must be 1..256",
            ));
        }
        self.0.retain(|snapshot| snapshot.created.elapsed() < TTL);
        let stale = || {
            DomainError::new(
                ErrorCode::RequestConflict,
                "directory cursor expired or belongs to a different listing; refresh the directory",
            )
        };
        let legacy = request.limit.is_none();
        let (snapshot, start) = if let Some(cursor) = &request.cursor {
            if legacy || cursor.len() > 48 {
                return Err(stale());
            }
            let (id, offset) = cursor.split_once(':').ok_or_else(stale)?;
            let id = RequestId::parse(id).map_err(|_| stale())?;
            let offset = offset.parse::<usize>().map_err(|_| stale())?;
            let snapshot = self
                .0
                .iter()
                .find(|item| {
                    item.id == id && item.path == request.path && item.root == request.root_id
                })
                .ok_or_else(stale)?;
            if offset >= snapshot.entries.len() {
                return Err(stale());
            }
            (snapshot, offset)
        } else {
            let path = request.path.clone();
            let (entries, partial) = tokio::task::spawn_blocking(move || {
                scope.list_snapshot(&path, || {
                    if *revoke.borrow() || revoke.has_changed().is_err() {
                        return Err(DomainError::new(
                            ErrorCode::SessionRevoked,
                            "directory listing stopped",
                        ));
                    }
                    if Utc::now() >= deadline {
                        return Err(DomainError::new(
                            ErrorCode::Timeout,
                            "directory listing deadline elapsed",
                        ));
                    }
                    Ok(())
                })
            })
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "directory enumeration failed")
            })??;
            self.0
                .retain(|s| s.path != request.path || s.root != request.root_id);
            if self.0.len() >= MAX_SNAPSHOTS {
                self.0.pop_front();
            }
            self.0.push_back(Snapshot {
                id: RequestId::new(),
                path: request.path,
                root: request.root_id,
                entries,
                partial,
                created: Instant::now(),
            });
            (self.0.back().ok_or_else(stale)?, 0)
        };
        let mut result = FileListResponseBody {
            entries: Vec::new(),
            next_cursor: None,
            has_more: false,
            partial: snapshot.partial,
        };
        let count = request.limit.map_or(usize::MAX, usize::from);
        let mut bytes = 0;
        for item in snapshot.entries.iter().skip(start).take(count) {
            let entry = FileEntryDto {
                relative_path: item.relative_path.clone(),
                is_dir: item.is_dir,
                size_bytes: item.size_bytes,
            };
            let len = serde_json::to_vec(&entry)
                .map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "cannot encode directory entry")
                })?
                .len()
                + 1;
            if len > ENTRY_BUDGET {
                return Err(DomainError::new(
                    ErrorCode::MessageTooLarge,
                    "directory entry exceeds the encoded page budget",
                ));
            }
            if bytes + len > ENTRY_BUDGET {
                break;
            }
            bytes += len;
            result.entries.push(entry);
        }
        let next = start + result.entries.len();
        result.has_more = next < snapshot.entries.len();
        if legacy && (result.has_more || result.partial) {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "complete directory unavailable; upgrade client for paged results",
            ));
        }
        result.next_cursor = result.has_more.then(|| format!("{}:{next}", snapshot.id));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn legacy_complete_or_correlated_error_and_cross_path_cursor_rejected(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let scope = Arc::new(FileScope::new("PROJECT", tmp.path(), None)?);
        let (_hold, rx) = watch::channel(false);
        let mut snapshots = Snapshots::default();
        let expires = Utc::now() + Duration::seconds(10);
        let request = |path: &str, limit, cursor| FileListRequestBody {
            root_id: "PROJECT".into(),
            path: path.into(),
            limit,
            cursor,
        };
        std::fs::create_dir(tmp.path().join("sub"))?;
        assert_eq!(
            snapshots
                .page(scope.clone(), request(".", None, None), rx.clone(), expires)
                .await?
                .entries
                .len(),
            1
        );
        for i in 0..1101 {
            std::fs::write(tmp.path().join(format!("long-name-fixture-{i:04}.txt")), "")?;
        }
        assert_eq!(
            snapshots
                .page(scope.clone(), request(".", None, None), rx.clone(), expires)
                .await
                .err()
                .ok_or("legacy oversized frame unexpectedly accepted")?
                .code(),
            ErrorCode::MessageTooLarge
        );
        let page = snapshots
            .page(
                scope.clone(),
                request(".", Some(1), None),
                rx.clone(),
                expires,
            )
            .await?;
        assert_eq!(
            snapshots
                .page(
                    scope,
                    request("sub", Some(1), page.next_cursor),
                    rx,
                    expires
                )
                .await
                .err()
                .ok_or("cross-path cursor unexpectedly accepted")?
                .code(),
            ErrorCode::RequestConflict
        );
        let old = snapshots.0.back_mut().ok_or("missing snapshot")?;
        let cursor = format!("{}:1", old.id);
        old.created = Instant::now().checked_sub(TTL).ok_or("test fixture time")?;
        let scope = Arc::new(FileScope::new("PROJECT", tmp.path(), None)?);
        let (_hold, rx) = watch::channel(false);
        assert_eq!(
            snapshots
                .page(scope, request(".", Some(1), Some(cursor)), rx, expires)
                .await
                .err()
                .ok_or("expired cursor unexpectedly accepted")?
                .code(),
            ErrorCode::RequestConflict
        );
        Ok(())
    }
}
