//! A grant lives inside exactly one host loop (one peer, session and fixed scope).
use super::*;
use tokio::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadDecision {
    Deny,
    Once,
    Pages,
    Project,
}

pub(crate) struct Grant {
    generation: Option<u64>,
    until: Instant,
    remaining: u8,
    next: Option<WorkspaceRequest>,
    project: bool,
}

impl Grant {
    pub(crate) fn permits(&self, req: &WorkspaceRequest, generation: Option<u64>) -> bool {
        if self.remaining == 0 || !self.live(generation) {
            return false;
        }
        if self.project {
            return matches!(
                req.query,
                WorkspaceQuery::Tree { .. }
                    | WorkspaceQuery::Glob { .. }
                    | WorkspaceQuery::Search { .. }
                    | WorkspaceQuery::Read { .. }
            );
        }
        req.revision.is_some() && self.next.as_ref() == Some(req)
    }
    pub(crate) fn live(&self, generation: Option<u64>) -> bool {
        self.generation == generation && Instant::now() < self.until
    }
    pub(crate) fn new(mode: ReadDecision, generation: Option<u64>) -> Option<Self> {
        match mode {
            ReadDecision::Pages | ReadDecision::Project => Some(Self {
                generation,
                until: Instant::now() + Duration::from_secs(300),
                remaining: 32,
                next: None,
                project: mode == ReadDecision::Project,
            }),
            _ => None,
        }
    }
    pub(crate) fn consume(&mut self, mut req: WorkspaceRequest, page: &WorkspacePage) {
        self.remaining = self.remaining.saturating_sub(1);
        self.next = page.next_offset.map(|offset| {
            req.offset = offset;
            req.revision = page.revision.clone();
            req
        });
    }
}
/// The ordinary file-read grant covers only bounded in-root file queries.
/// Git history, diff and other separately reviewed sources remain excluded.
pub(crate) fn session_read_permits(req: &WorkspaceRequest) -> bool {
    matches!(
        req.query,
        WorkspaceQuery::Tree { .. }
            | WorkspaceQuery::Glob { .. }
            | WorkspaceQuery::Search { .. }
            | WorkspaceQuery::Read { .. }
    )
}

pub(crate) struct ReadOperation<'a> {
    pub peer: DeviceId,
    pub session: SessionId,
    pub scope: Option<Arc<FileScope>>,
    pub prompt: &'a dyn crate::ApprovalPrompt,
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub generation: Option<u64>,
    /// During an unrelated owner review the existing exact grant may be used,
    /// but its expiry between admission and execution must not open a new prompt.
    pub allow_owner_prompt: bool,
    pub session_read_preauthorized: bool,
}
impl ReadOperation<'_> {
    pub async fn run(
        &self,
        request: &WorkspaceRequest,
        project_grant: &mut Option<Grant>,
        revoke: &mut tokio::sync::watch::Receiver<bool>,
        allowed: &(dyn Fn() -> bool + Sync),
        record_workspace: &(dyn Fn(&str, &str) -> Result<(), DomainError> + Sync),
    ) -> Result<WorkspacePage, DomainError> {
        use chrono::Utc;
        let Self {
            deadline,
            prompt,
            generation,
            ..
        } = *self;
        request.validate()?;
        if !allowed() || *revoke.borrow() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "project read not authorized",
            ));
        }
        let scope = self.scope.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "no authorized project directory",
            )
        })?;
        let pending = crate::workspace_explore::PendingWorkspaceRead {
            peer: self.peer,
            session: self.session,
            project_directory: scope.canonical_root(),
            request,
        };
        let inherited = project_grant
            .as_ref()
            .is_some_and(|g| g.permits(request, generation));
        let session_read = self.session_read_preauthorized && session_read_permits(request);
        let decision = if session_read {
            *project_grant = None;
            ReadDecision::Once
        } else if inherited {
            ReadDecision::Once
        } else if !self.allow_owner_prompt {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "目标端正在审批其他操作，未取得本次读取授权",
            ));
        } else {
            *project_grant = None;
            tokio::select! { biased;
                _=revoke.changed()=>ReadDecision::Deny,
                v=tokio::time::timeout((deadline-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(90)),prompt.workspace_decision(&pending))=>v.unwrap_or(ReadDecision::Deny),
            }
        };
        if matches!(decision, ReadDecision::Deny) || !allowed() || *revoke.borrow() {
            record_workspace("denied", "no result released")?;
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "project read denied or no longer authorized",
            ));
        }
        if !inherited && !session_read {
            *project_grant = Grant::new(decision, generation);
        }
        let label = match decision {
            ReadDecision::Project => "project read 5m 32 pages",
            ReadDecision::Pages => "exact query 5m 32 pages",
            _ if session_read => "session scoped project file read",
            _ if inherited => "continued local read grant",
            _ => "single read",
        };
        record_workspace("approved", label)?;
        tokio::select! {biased;
            _=revoke.changed()=>Err(DomainError::new(ErrorCode::SessionRevoked,"project read revoked")),
            v=tokio::time::timeout((deadline-Utc::now()).to_std().unwrap_or_default().min(std::time::Duration::from_secs(20)),crate::workspace_explore::inspect(scope,request.clone()))=>v.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::Timeout,"project read timed out"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_require_exact_continuations_and_current_admission(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut r = WorkspaceRequest {
            query: WorkspaceQuery::Read {
                path: "src/a".into(),
            },
            revision: None,
            scan_from: None,
            offset: 0,
            limit: 1,
        };
        let mut page = Page::new(&r)?.page;
        page.revision = Some("a".repeat(64));
        page.next_offset = Some(1);
        let mut g = Grant::new(ReadDecision::Pages, Some(2)).ok_or("no grant")?;
        g.consume(r.clone(), &page);
        r.offset = 1;
        assert!(!g.permits(&r, Some(2)));
        r.revision = page.revision.clone();
        assert!(g.permits(&r, Some(2)));
        assert!(!g.permits(&r, Some(4)));
        r.query = WorkspaceQuery::Tree {
            path: String::new(),
        };
        assert!(!g.permits(&r, Some(2)));
        let mut g = Grant::new(ReadDecision::Project, None).ok_or("no grant")?;
        assert!(g.permits(&r, None));
        r.query = WorkspaceQuery::GitStatus {};
        assert!(!g.permits(&r, None));
        r.query = WorkspaceQuery::Tree {
            path: String::new(),
        };
        for _ in 0..32 {
            g.consume(r.clone(), &page);
        }
        assert!(!g.permits(&r, None));
        g.remaining = 1;
        g.until = Instant::now();
        assert!(!g.permits(&r, None));
        Ok(())
    }
}
