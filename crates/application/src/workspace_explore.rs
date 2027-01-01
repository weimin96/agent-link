//! Read-only observations of the *host's* selected project. No shell or user-selected root.
mod git;
mod grant;
use devbridge_domain::{DeviceId, DomainError, ErrorCode, SessionId};
use devbridge_files::FileScope;
use devbridge_protocol::{
    workspace_path, WorkspaceEntry, WorkspaceOmission as Omit, WorkspacePage, WorkspaceQuery,
    WorkspaceRequest,
};
use devbridge_runtime::redact_sensitive_output;
pub use grant::ReadDecision;
pub(crate) use grant::{Grant, ReadOperation};
use sha2::{Digest, Sha256};
use std::{io::Read, sync::Arc};
#[derive(serde::Serialize)]
pub struct PendingWorkspaceRead<'a> {
    pub peer: DeviceId,
    pub session: SessionId,
    pub project_directory: &'a std::path::Path,
    pub request: &'a WorkspaceRequest,
}
const FILE_BYTES: usize = 512 * 1024;
const SCAN_BYTES: usize = 8 * 1024 * 1024;
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "project entry is unavailable under target policy",
    )
}
fn bounded() -> DomainError {
    DomainError::invalid_argument(
        "workspace inspection exceeds bounded source budget; narrow the requested scope",
    )
}
fn visible(path: &str) -> bool {
    workspace_path(path)
        && redact_sensitive_output(path) == path
        && path.split('/').all(|s| {
            !s.starts_with('.')
                && !matches!(
                    s,
                    "node_modules" | "target" | "vendor" | "dist" | "__pycache__"
                )
        })
}
fn check_path(scope: &FileScope, path: &str, exists: bool) -> Result<(), DomainError> {
    if !visible(path) {
        return Err(denied());
    }
    scope
        .resolve_safe(path, exists)
        .map(|_| ())
        .map_err(|_| denied())
}
fn read_bytes(
    scope: &FileScope,
    path: &str,
    remaining: &mut usize,
) -> Result<Vec<u8>, DomainError> {
    check_path(scope, path, true)?;
    let (_, file) = scope.open_read(path)?;
    let size =
        usize::try_from(file.metadata().map_err(|_| denied())?.len()).map_err(|_| bounded())?;
    if size > FILE_BYTES || size > *remaining {
        return Err(bounded());
    }
    let mut raw = Vec::with_capacity(size.min(65536));
    file.take((size + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| denied())?;
    *remaining = remaining.saturating_sub(raw.len());
    if raw.len() != size {
        return Err(DomainError::new(
            ErrorCode::RequestConflict,
            "file changed during read",
        ));
    }
    Ok(raw)
}
fn safe_text(bytes: &[u8]) -> Result<String, DomainError> {
    if bytes.contains(&0) {
        return Err(DomainError::invalid_argument(
            "binary project content is not readable text",
        ));
    }
    let s = std::str::from_utf8(bytes)
        .map_err(|_| DomainError::invalid_argument("non-UTF-8 project text"))?;
    // Redact whole source before searching, diffing or selecting a page, including multiline secrets.
    Ok(redact_sensitive_output(s))
}
struct Page {
    digest: Sha256,
    prior: Option<String>,
    skip: usize,
    seen: usize,
    limit: usize,
    bytes: usize,
    page: WorkspacePage,
}
impl Page {
    fn new(r: &WorkspaceRequest) -> Result<Self, DomainError> {
        Ok(Self {
            digest: Sha256::new().chain_update(
                serde_json::to_vec(&(&r.query, &r.scan_from)).map_err(|_| bounded())?,
            ),
            prior: None,
            skip: r.offset,
            seen: 0,
            limit: r.limit,
            bytes: 0,
            page: WorkspacePage {
                revision: None,
                coverage: Default::default(),
                entries: vec![],
                next_offset: None,
                incomplete: false,
            },
        })
    }
    fn bind(&mut self, value: &[u8]) {
        self.digest.update((value.len() as u64).to_le_bytes());
        self.digest.update(value);
    }
    fn bind_entry(&mut self, path: &str, kind: &str, line: Option<usize>, text: Option<&str>) {
        self.bind(path.as_bytes());
        self.bind(kind.as_bytes());
        self.bind(&(line.unwrap_or_default() as u64).to_le_bytes());
        self.bind(text.unwrap_or_default().as_bytes());
    }
    fn version(&self) -> String {
        hex::encode(self.digest.clone().finalize())
    }
    fn finish(mut self, r: &WorkspaceRequest) -> Result<WorkspacePage, DomainError> {
        if let Some(expected) = &r.revision {
            if self.prior.as_ref() != Some(expected) {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "workspace changed during pagination; restart from the first page",
                ));
            }
        }
        self.page.revision = Some(self.version());
        Ok(self.page)
    }
    // False means the current entry starts the next page.
    fn add(&mut self, path: &str, kind: &str, line: Option<usize>, text: Option<&str>) -> bool {
        if self.seen == self.skip {
            self.prior = Some(self.version());
        }
        self.seen += 1;

        if self.seen <= self.skip {
            self.bind_entry(path, kind, line, text);
            return true;
        }
        let raw = text;
        let text = text.map(|s| {
            let mut end = s.len().min(1536);
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            if end < s.len() {
                self.page.omit(Omit::TruncatedLine);
                format!("{}…", &s[..end])
            } else {
                s.to_owned()
            }
        });
        let entry = WorkspaceEntry {
            path: path.to_owned(),
            kind: kind.to_owned(),
            line,
            text,
        };
        let cost = serde_json::to_vec(&entry).map_or(24576, |b| b.len() + 1);
        if self.seen > self.skip
            && (self.page.entries.len() == self.limit || self.bytes + cost > 19900)
        {
            let next = self.skip + self.page.entries.len();
            if next > 262144 {
                self.page.omit(Omit::OffsetLimit);
            } else {
                self.page.next_offset = Some(next);
            }
            return false;
        }
        self.bind_entry(path, kind, line, raw);
        self.bytes += cost;
        self.page.entries.push(entry);
        true
    }
}
/// DP glob: '*' and '?' never cross '/', '**' as a complete segment matches zero or more segments.
fn glob(pattern: &str, path: &str) -> bool {
    fn run<T>(ps: &[T], xs: &[T], star: impl Fn(&T) -> bool, hit: impl Fn(&T, &T) -> bool) -> bool {
        let mut prev = vec![false; xs.len() + 1];
        prev[0] = true;
        for p in ps {
            let mut row = vec![false; xs.len() + 1];
            let many = star(p);
            row[0] = many && prev[0];
            for (j, x) in xs.iter().enumerate() {
                row[j + 1] = if many {
                    row[j] || prev[j + 1]
                } else {
                    prev[j] && hit(p, x)
                };
            }
            prev = row;
        }
        prev[xs.len()]
    }
    let ps: Vec<_> = pattern.split('/').collect();
    let xs: Vec<_> = path.split('/').collect();
    run(
        &ps,
        &xs,
        |s| *s == "**",
        |p, x| {
            run(
                &p.chars().collect::<Vec<_>>(),
                &x.chars().collect::<Vec<_>>(),
                |c| *c == '*',
                |c, t| *c == '?' || c == t,
            )
        },
    )
}
struct Walk<'a> {
    scope: &'a FileScope,
    request: &'a WorkspaceRequest,
    active: std::sync::Weak<()>,
    seeking: bool,
    remaining: usize,
    bytes: usize,
    page: Page,
}
impl Walk<'_> {
    fn check_active(&self) -> Result<(), DomainError> {
        if self.active.strong_count() == 0 {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "project inspection cancelled",
            ));
        }
        Ok(())
    }
    fn dir(&mut self, path: &str, depth: usize, prefix: &str) -> Result<bool, DomainError> {
        self.check_active()?;
        if depth > 12 || self.remaining == 0 {
            self.page.page.omit(if depth > 12 {
                Omit::DepthLimit
            } else {
                Omit::EntryBudget
            });
            return Ok(true);
        }
        let (entries, more) = self.scope.explore_dir(path, &mut self.remaining)?;
        if more {
            self.page.page.omit(Omit::EntryBudget);
        }
        for entry in entries {
            self.check_active()?;
            let path = &entry.relative_path;
            if !visible(path) {
                continue;
            }
            let suffix = path
                .strip_prefix(prefix)
                .unwrap_or(path)
                .trim_start_matches('/');
            match &self.request.query {
                WorkspaceQuery::Tree { .. } | WorkspaceQuery::Glob { .. } => {
                    if !matches!(&self.request.query,WorkspaceQuery::Glob{pattern,..} if !glob(pattern,suffix))
                        && !self.page.add(
                            path,
                            if entry.is_dir { "directory" } else { "file" },
                            None,
                            None,
                        )
                    {
                        return Ok(false);
                    }
                }
                WorkspaceQuery::Search { query, .. } if !entry.is_dir => {
                    if self.seeking {
                        if self.request.scan_from.as_ref() != Some(path) {
                            continue;
                        }
                        self.seeking = false;
                    }
                    if entry.size_bytes > FILE_BYTES as u64 {
                        self.page.page.coverage.skipped_files += 1;
                        self.page.page.omit(Omit::FileTooLarge);
                        continue;
                    }
                    if self.bytes == 0 || entry.size_bytes > self.bytes as u64 {
                        self.page.page.omit(Omit::ScanBudget);
                        self.page.page.coverage.next_scan_from = Some(path.clone());
                        return Ok(false);
                    }
                    self.page.page.coverage.visited_files += 1;
                    match read_bytes(self.scope, path, &mut self.bytes) {
                        Ok(raw) => {
                            if let Ok(text) = safe_text(&raw) {
                                for (i, line) in text.lines().enumerate() {
                                    if i % 128 == 0 {
                                        self.check_active()?;
                                    }
                                    if let Some(at) = line.find(query) {
                                        let mut start = at.saturating_sub(640);
                                        while !line.is_char_boundary(start) {
                                            start += 1;
                                        }
                                        let snippet;
                                        let excerpt = if start > 0 && line.len() > 1536 {
                                            if self.page.seen >= self.page.skip {
                                                self.page.page.omit(Omit::TruncatedLine);
                                            }
                                            let mut end = (start + 1528).min(line.len());
                                            while !line.is_char_boundary(end) {
                                                end -= 1;
                                            }
                                            snippet = format!(
                                                "…{}{}",
                                                &line[start..end],
                                                if end < line.len() { "…" } else { "" }
                                            );
                                            &snippet
                                        } else {
                                            line
                                        };
                                        if !self.page.add(path, "match", Some(i + 1), Some(excerpt))
                                        {
                                            return Ok(false);
                                        }
                                    }
                                }
                            } else {
                                self.page.page.coverage.skipped_files += 1;
                                self.page.page.omit(Omit::NonText);
                            }
                        }
                        Err(_) => {
                            self.page.page.coverage.skipped_files += 1;
                            self.page.page.omit(Omit::Unreadable);
                        }
                    }
                }
                _ => {}
            }
            if entry.is_dir && !self.dir(path, depth + 1, prefix)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(crate) async fn inspect(
    scope: Arc<FileScope>,
    request: WorkspaceRequest,
) -> Result<WorkspacePage, DomainError> {
    request.validate()?;
    // Dropping the RPC future also stops detached blocking workers at the next checkpoint.
    let owner = Arc::new(());
    let active = Arc::downgrade(&owner);
    let page = match &request.query {
        WorkspaceQuery::GitStatus {} | WorkspaceQuery::GitDiff { .. } => {
            git::inspect(scope, &request).await?
        }
        _ => tokio::task::spawn_blocking(move || {
            let mut walk = Walk {
                scope: &scope,
                request: &request,
                active,
                seeking: request.scan_from.is_some(),
                remaining: 4096,
                bytes: SCAN_BYTES,
                page: Page::new(&request)?,
            };
            match &request.query {
                WorkspaceQuery::Read { path } => {
                    let text = safe_text(&read_bytes(&scope, path, &mut walk.bytes)?)?;
                    walk.page.page.coverage.visited_files = 1;
                    walk.page.bind(text.as_bytes());
                    for (i, line) in text.lines().enumerate() {
                        if i % 128 == 0 {
                            walk.check_active()?;
                        }
                        if !walk.page.add(path, "line", Some(i + 1), Some(line)) {
                            break;
                        }
                    }
                }
                WorkspaceQuery::Tree { path }
                | WorkspaceQuery::Glob { path, .. }
                | WorkspaceQuery::Search { path, .. } => {
                    if !path.is_empty() {
                        check_path(&scope, path, true)?;
                    }
                    walk.dir(path, 0, path)?;
                }
                _ => return Err(denied()),
            }
            if walk.seeking {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "scan continuation unavailable; restart or narrow the query",
                ));
            }
            walk.page.page.coverage.scanned_bytes = SCAN_BYTES - walk.bytes;
            walk.page.finish(&request)
        })
        .await
        .map_err(|_| denied())??,
    };
    drop(owner);
    page.validate()?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, fs};
    fn request(query: WorkspaceQuery, offset: usize, limit: usize) -> WorkspaceRequest {
        WorkspaceRequest {
            query,
            scan_from: None,
            revision: None,
            offset,
            limit,
        }
    }
    #[tokio::test]
    async fn revision_checks_redacted_source_between_pages(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let file = d.path().join("a.rs");
        fs::write(&file, "alpha\nbeta\ngamma")?;
        let s = Arc::new(FileScope::new("P", d.path(), None)?);
        let mut r = request(
            WorkspaceQuery::Read {
                path: "a.rs".into(),
            },
            0,
            1,
        );
        let first = inspect(s.clone(), r.clone()).await?;
        r.revision = Some(first.revision.ok_or("missing revision")?);
        r.offset = first.next_offset.ok_or("missing cursor")?;
        assert_eq!(
            inspect(s.clone(), r.clone()).await?.entries[0]
                .text
                .as_deref(),
            Some("beta")
        );
        fs::write(&file, "alpha\nbeta\nchanged")?;
        assert!(inspect(s, r).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn scan_segments_resume_without_rereading_prior_sources(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let s = Arc::new(FileScope::new("P", d.path(), None)?);
        let mut r = request(
            WorkspaceQuery::Search {
                path: String::new(),
                query: "needle".into(),
            },
            0,
            8,
        );
        for i in 0..16 {
            fs::write(d.path().join(format!("{i:02}.rs")), vec![0; FILE_BYTES])?;
        }
        fs::write(d.path().join("z.rs"), "needle")?;
        let first = inspect(s.clone(), r.clone()).await?;
        assert_eq!(first.coverage.scanned_bytes, SCAN_BYTES);
        assert!(first.coverage.reasons.contains(&Omit::ScanBudget));
        r.scan_from = first.coverage.next_scan_from;
        assert_eq!(r.scan_from.as_deref(), Some("z.rs"));
        let last = inspect(s.clone(), r.clone()).await?;
        assert_eq!(last.coverage.scanned_bytes, 6);
        assert_eq!(last.entries[0].path, "z.rs");
        fs::remove_file(d.path().join("z.rs"))?;
        assert!(inspect(s, r).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn long_match_retains_utf8_context() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        fs::write(
            d.path().join("a.rs"),
            format!("{}needle{}", "界".repeat(650), "好".repeat(700)),
        )?;
        let s = Arc::new(FileScope::new("P", d.path(), None)?);
        let p = inspect(
            s,
            request(
                WorkspaceQuery::Search {
                    path: String::new(),
                    query: "needle".into(),
                },
                0,
                1,
            ),
        )
        .await?;
        assert!(p.entries[0]
            .text
            .as_deref()
            .is_some_and(|v| v.contains("needle")));
        Ok(())
    }

    #[test]
    fn scoped_globs_match_relative_components_only() {
        assert!(glob("**/*.rs", "lib.rs"));
        assert!(glob("src/**/登录?.ts", "src/鉴权/登录1.ts"));
        assert!(!glob("*.rs", "src/lib.rs"));
        assert!(!glob("src/?", "src/long"));
        for operation in [
            WorkspaceQuery::Glob {
                path: String::new(),
                pattern: "../private/**".into(),
            },
            WorkspaceQuery::Search {
                path: "../private".into(),
                query: "login".into(),
            },
            WorkspaceQuery::Read {
                path: "C:\\private".into(),
            },
        ] {
            assert!(request(operation, 0, 1).validate().is_err());
        }
    }
    #[tokio::test]
    async fn private_sources_are_not_discoverable_and_secrets_cannot_be_reassembled_across_pages(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/a.rs"),"before\n-----BEGIN PRIVATE KEY-----\nsensitive-marker\n-----END PRIVATE KEY-----\nTOKEN=fixture-secret\nafter\n")?;
        fs::write(root.join(".env"), "fixture-hidden")?;
        fs::write(root.join("cert.pem"), "sensitive-marker")?;
        fs::write(root.join("other.txt"), "sensitive-marker")?;
        fs::write(root.join("src/data.rs"), [0xff, 0])?;
        let scope = Arc::new(FileScope::new(
            "P",
            root,
            Some(BTreeSet::from(["rs".into()])),
        )?);
        let mut all = String::new();
        let mut offset = 0;
        loop {
            let page = inspect(
                scope.clone(),
                request(
                    WorkspaceQuery::Read {
                        path: "src/a.rs".into(),
                    },
                    offset,
                    1,
                ),
            )
            .await?;
            assert_eq!(page.entries.len(), 1);
            all.push_str(page.entries[0].text.as_deref().ok_or("expected text")?);
            if let Some(n) = page.next_offset {
                assert_eq!(n, offset + 1);
                offset = n
            } else {
                break;
            }
        }
        assert!(all.contains("before") && all.contains("after") && all.contains("REDACTED"));
        assert!(!all.contains("fixture-secret") && !all.contains("sensitive-marker"));
        let found = inspect(
            scope.clone(),
            request(
                WorkspaceQuery::Search {
                    path: "".into(),
                    query: "sensitive-marker".into(),
                },
                0,
                32,
            ),
        )
        .await?;
        assert!(found.entries.is_empty());
        let tree = inspect(
            scope.clone(),
            request(WorkspaceQuery::Tree { path: "".into() }, 0, 32),
        )
        .await?;
        assert_eq!(
            tree.entries
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>(),
            ["src", "src/a.rs", "src/data.rs"]
        );
        for path in [
            ".env",
            "cert.pem",
            "other.txt",
            "src/data.rs",
            "../outside",
            "/absolute",
        ] {
            assert!(inspect(
                scope.clone(),
                request(WorkspaceQuery::Read { path: path.into() }, 0, 32)
            )
            .await
            .is_err());
        }
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_entries_are_not_read_listed_or_followed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let project = d.path().join("project");
        fs::create_dir(&project)?;
        let other = d.path().join("other");
        fs::create_dir(&other)?;
        fs::write(other.join("plain.txt"), "do-not-share")?;
        std::os::unix::fs::symlink(&other, project.join("linked"))?;
        fs::hard_link(other.join("plain.txt"), project.join("aliased.txt"))?;
        let s = Arc::new(FileScope::new("P", &project, None)?);
        for q in [
            WorkspaceQuery::Tree { path: "".into() },
            WorkspaceQuery::Glob {
                path: "".into(),
                pattern: "**/*".into(),
            },
            WorkspaceQuery::Search {
                path: "".into(),
                query: "do-not-share".into(),
            },
        ] {
            assert!(inspect(s.clone(), request(q, 0, 32))
                .await?
                .entries
                .is_empty());
        }
        for path in ["aliased.txt", "linked/plain.txt"] {
            assert!(inspect(
                s.clone(),
                request(WorkspaceQuery::Read { path: path.into() }, 0, 32)
            )
            .await
            .is_err());
        }
        Ok(())
    }
    #[tokio::test]
    async fn output_is_byte_bounded_and_cursors_make_progress(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        fs::write(
            d.path().join("long.txt"),
            format!("{}\n", "界".repeat(1500)).repeat(60),
        )?;
        let s = Arc::new(FileScope::new("P", d.path(), None)?);
        let page = inspect(
            s.clone(),
            request(
                WorkspaceQuery::Read {
                    path: "long.txt".into(),
                },
                0,
                64,
            ),
        )
        .await?;
        assert!(page.incomplete);
        assert!(page
            .next_offset
            .is_some_and(|v| v == page.entries.len() && v > 0 && v < 60));
        assert!(serde_json::to_vec(&page)?.len() < 24576);
        fs::write(d.path().join("large.txt"), vec![b'x'; FILE_BYTES + 1])?;
        assert!(inspect(
            s.clone(),
            request(
                WorkspaceQuery::Read {
                    path: "large.txt".into()
                },
                0,
                3
            )
        )
        .await
        .is_err());
        Ok(())
    }
}
