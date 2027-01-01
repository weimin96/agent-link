//! Bounded read-only queries. No client-supplied root, program, flags or revision.
use agentlink_domain::DomainError;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceQuery {
    Tree {
        #[serde(default)]
        path: String,
    },
    Glob {
        #[serde(default)]
        path: String,
        pattern: String,
    },
    Search {
        #[serde(default)]
        path: String,
        query: String,
    },
    Read {
        path: String,
    },
    GitStatus {},
    GitDiff {
        path: String,
    },
}
impl WorkspaceQuery {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Tree { .. } => "workspace.tree",
            Self::Glob { .. } => "workspace.glob",
            Self::Search { .. } => "workspace.search",
            Self::Read { .. } => "workspace.read",
            Self::GitStatus { .. } => "workspace.git_status",
            Self::GitDiff { .. } => "workspace.git_diff",
        }
    }
}
impl std::fmt::Debug for WorkspaceQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRequest {
    pub query: WorkspaceQuery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_limit")]
    pub limit: usize,
}
pub fn default_limit() -> usize {
    32
}
pub fn workspace_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.contains(['\\', ':'])
        && !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && path
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != ".." && !s.ends_with(['.', ' ']))
}
fn valid_revision(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
impl WorkspaceRequest {
    pub fn validate(&self) -> Result<(), DomainError> {
        let term =
            |s: &str| !s.trim().is_empty() && s.len() <= 160 && !s.chars().any(char::is_control);
        let dir = |s: &str| s.is_empty() || workspace_path(s);
        let valid = match &self.query {
            WorkspaceQuery::Tree { path } => dir(path),
            WorkspaceQuery::Glob { path, pattern } => {
                dir(path)
                    && term(pattern)
                    && !pattern.contains(['\\', ':'])
                    && !pattern.starts_with('/')
                    && !pattern.split('/').any(|s| s == "..")
            }
            WorkspaceQuery::Search { path, query } => dir(path) && term(query),
            WorkspaceQuery::Read { path } | WorkspaceQuery::GitDiff { path } => {
                workspace_path(path)
            }
            WorkspaceQuery::GitStatus {} => true,
        };
        if self.scan_from.as_deref().is_some_and(|p| {
            !workspace_path(p) || !matches!(self.query, WorkspaceQuery::Search { .. })
        }) || self.revision.as_deref().is_some_and(|v| !valid_revision(v))
            || !valid
            || self.offset > 262144
            || !(1..=64).contains(&self.limit)
        {
            return Err(DomainError::invalid_argument(
                "invalid workspace query, relative path or page budget",
            ));
        }
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub path: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePage {
    pub entries: Vec<WorkspaceEntry>,
    #[serde(default)]
    pub coverage: WorkspaceCoverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub next_offset: Option<usize>,
    /// The bounded traversal or source/line budget omitted data, not an exhaustive result.
    pub incomplete: bool,
}
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCoverage {
    pub visited_files: usize,
    pub scanned_bytes: usize,
    pub skipped_files: usize,
    pub reasons: Vec<WorkspaceOmission>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_scan_from: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceOmission {
    ScanBudget,
    EntryBudget,
    DepthLimit,
    FileTooLarge,
    Unreadable,
    NonText,
    TruncatedLine,
    OffsetLimit,
}
impl WorkspacePage {
    pub fn omit(&mut self, reason: WorkspaceOmission) {
        self.incomplete = true;
        if !self.coverage.reasons.contains(&reason) {
            self.coverage.reasons.push(reason);
        }
    }
}
impl std::fmt::Debug for WorkspaceEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceEntry")
            .field("kind", &self.kind)
            .field("line", &self.line)
            .field("text_present", &self.text.is_some())
            .finish_non_exhaustive()
    }
}
impl std::fmt::Debug for WorkspacePage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspacePage")
            .field("entries", &self.entries.len())
            .field("next_offset", &self.next_offset)
            .field("incomplete", &self.incomplete)
            .finish()
    }
}
impl WorkspacePage {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.revision.as_deref().is_some_and(|v| !valid_revision(v))
            || self
                .coverage
                .next_scan_from
                .as_deref()
                .is_some_and(|s| !workspace_path(s))
            || self.coverage.reasons.len() > 8
            || self.entries.len() > 64
            || self.entries.iter().any(|e| {
                !workspace_path(&e.path)
                    || e.kind.len() > 32
                    || e.text.as_ref().is_some_and(|v| v.len() > 4096)
            })
            || self.next_offset.is_some_and(|n| n > 262144)
            || serde_json::to_vec(self).map_or(true, |v| v.len() > 24576)
        {
            return Err(DomainError::invalid_argument(
                "workspace page exceeds bounds",
            ));
        }
        Ok(())
    }
}
