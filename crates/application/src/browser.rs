//! A verified adapter port is deliberately distinct from plugin installation.
//! An installed binary or a host-only filter does not establish the security
//! guarantees needed to expose browser navigation on the target.
mod document;
mod live;
pub mod observation_plan;
pub use live::{LiveBrowserSurface, LiveSnapshot, PendingLiveBrowser};
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(windows, target_arch = "x86_64")
))]
pub mod managed;
pub use document::{ApprovedDocumentAddress, PublicDocument};
pub mod origin_proxy;
mod reader;

use crate::{ApprovalPrompt, ControllerSession, PendingReceipt};
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, MessageId, RequestId, SessionId,
};
use agentlink_identity::{AuditEvent, AuditSink, LocalSessionAuthority};
use agentlink_protocol::{
    BrowserNavigationReceipt, BrowserNavigationRequest, BrowserReadRequest, InnerMessage,
    MessageBody,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeSet,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone, serde::Serialize)]
pub struct PendingBrowserNavigation {
    pub peer: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    pub request: BrowserNavigationRequest,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, serde::Serialize)]
pub struct PendingBrowserCheck {
    pub peer: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    pub expires_at: DateTime<Utc>,
}

pub(crate) enum Operation {
    Navigate(BrowserNavigationRequest),
    FormCheck,
    Read(BrowserReadRequest),
    Live(agentlink_protocol::BrowserOperation),
}

/// Target-supplied, explicitly admitted driver. Implementations MUST establish
/// exact-origin routing before launching any navigation. The sealed self-test
/// and static readers do not execute foreign scripts. The separately admitted
/// live provider allows target-reviewed site JavaScript inside Chrome's native
/// sandbox and a private origin proxy, not a second OS-level network sandbox.
/// Each adapter owns a new disposable browser, never attaches to normal
/// profiles or daemons, and stops in finite time on local disable/abort. The owner
/// approval cannot be substituted by a terminal grant. An unverified adapter
/// must not be mounted, irrespective of whether its binary is installed.
#[async_trait]
pub trait ScopedBrowserNavigator: Send + Sync {
    /// A locally enabled verified plugin lease, not merely a static reader.
    /// Default adapters retain operation-level owner approval.
    fn owner_scope_active(&self) -> bool {
        false
    }
    /// Returns success only after observing precisely the requested URL on the
    /// isolated page. On cancellation, close() must be safe even if launch or
    /// navigation was interrupted before a receipt.
    async fn navigate_exact(&self, request: &BrowserNavigationRequest) -> Result<(), DomainError>;
    fn supports_live(&self) -> bool {
        false
    }
    async fn open_live(
        &self,
        _request: &BrowserNavigationRequest,
    ) -> Result<Arc<dyn LiveBrowserSurface>, DomainError> {
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "managed live browser unavailable",
        ))
    }
    fn supports_static_read(&self) -> bool {
        false
    }
    async fn read_static(&self, _: &BrowserNavigationRequest) -> Result<String, DomainError> {
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "static web reader unavailable",
        ))
    }
    async fn read_document(
        &self,
        _: &ApprovedDocumentAddress,
    ) -> Result<PublicDocument, DomainError> {
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "public document controls unavailable",
        ))
    }
    fn supports_navigation(&self) -> bool {
        true
    }
    fn supports_form_check(&self) -> bool {
        false
    }
    /// Return only after observing the generated non-secret marker in the
    /// input, then a matching result after clicking the reviewed control.
    async fn check_form(&self) -> Result<(), DomainError> {
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "no managed form driver",
        ))
    }
    /// Must confirm ownership-specific cleanup; no bulk/global process exit.
    async fn close(&self) -> Result<(), DomainError>;
}

/// Local-only factory for an enabled, verified managed browser. A factory is
/// supplied by the owner desktop, never by a peer or an operation request.
#[async_trait]
pub trait OwnerBrowserDriverFactory: Send + Sync {
    async fn acquire(&self) -> Result<Option<Arc<dyn ScopedBrowserNavigator>>, DomainError>;
}

fn same_owner_origin(selected: Option<&BrowserNavigationRequest>, destination: &str) -> bool {
    selected
        .and_then(|s| reqwest::Url::parse(&s.url).ok())
        .zip(reqwest::Url::parse(destination).ok())
        .is_some_and(|(scope, target)| scope.origin() == target.origin())
}

/// Standalone anonymous HTTPS reader. It launches no browser, has no profile or
/// cookies and cannot drive a page. Session + both target review prompts are
/// enforced by SessionBrowser, identically to a plugin-backed read.
pub struct StaticDocumentReader;
#[async_trait]
impl ScopedBrowserNavigator for StaticDocumentReader {
    fn supports_static_read(&self) -> bool {
        true
    }
    fn supports_navigation(&self) -> bool {
        false
    }
    async fn read_static(&self, request: &BrowserNavigationRequest) -> Result<String, DomainError> {
        reader::read(request).await
    }
    async fn read_document(
        &self,
        address: &ApprovedDocumentAddress,
    ) -> Result<PublicDocument, DomainError> {
        reader::document(address).await
    }
    async fn navigate_exact(&self, _: &BrowserNavigationRequest) -> Result<(), DomainError> {
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "static reader does not launch a browser",
        ))
    }
    async fn close(&self) -> Result<(), DomainError> {
        Ok(())
    }
}

type LocalSelection = watch::Receiver<Option<BrowserNavigationRequest>>;
pub(crate) struct SessionBrowser {
    selection: Option<LocalSelection>,
    /// Explicit target-owner approval for this session and exact origin only.
    approved_scope: Option<BrowserNavigationRequest>,
    live: Option<Arc<dyn LiveBrowserSurface>>,
    live_controls: Vec<agentlink_protocol::BrowserControl>,
    live_source: Option<String>,
    live_seen: BTreeSet<RequestId>,
    driver: Option<Arc<dyn ScopedBrowserNavigator>>,
    factory: Option<Arc<dyn OwnerBrowserDriverFactory>>,
    owner_managed: bool,
    audit: Arc<dyn AuditSink>,
    session: SessionId,
    peer: DeviceId,
    seen: BTreeSet<RequestId>,
    cleanup_unknown: bool,
    page: Option<document::DocumentView>,
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "browser request denied, paused, expired or revoked",
    )
}
impl SessionBrowser {
    pub(crate) fn new(
        driver: Option<Arc<dyn ScopedBrowserNavigator>>,
        selection: Option<LocalSelection>,
        audit: Arc<dyn AuditSink>,
        session: SessionId,
        peer: DeviceId,
    ) -> Self {
        Self {
            selection,
            approved_scope: None,
            live: None,
            live_controls: vec![],
            live_source: None,
            live_seen: BTreeSet::new(),
            driver,
            factory: None,
            owner_managed: false,
            audit,
            session,
            peer,
            seen: BTreeSet::new(),
            cleanup_unknown: false,
            page: None,
        }
    }
    pub(crate) fn with_owner_factory(
        mut self,
        factory: Option<Arc<dyn OwnerBrowserDriverFactory>>,
    ) -> Self {
        self.factory = factory;
        self
    }

    /// Reacquire only a new valid LOCAL enable lease; do not carry page handles
    /// or fall back to a different driver after the owner disables a plugin.
    async fn refresh_owner_driver(&mut self) -> Result<(), DomainError> {
        let Some(factory) = self.factory.clone() else {
            return Ok(());
        };
        if self.owner_managed && self.driver.as_ref().is_some_and(|d| d.owner_scope_active()) {
            return Ok(());
        }
        if self.owner_managed {
            self.approved_scope = None;
            self.page = None;
            self.close_live().await?;
            if let Some(prior) = self.driver.as_ref() {
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(10), prior.close()).await,
                    Ok(Ok(()))
                ) {
                    self.cleanup_unknown = true;
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "browser adapter cleanup unconfirmed",
                    ));
                }
            }
            self.driver = None;
        }
        if self.cleanup_unknown {
            return Err(denied());
        }
        if let Some(driver) = factory.acquire().await? {
            if !driver.owner_scope_active() {
                return Err(denied());
            }
            self.page = None;
            self.close_live().await?;
            self.driver = Some(driver);
            self.owner_managed = true;
        } else if self.owner_managed {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "target managed browser disabled",
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute(
        &mut self,
        request_id: RequestId,
        operation: Operation,
        prompt: &dyn ApprovalPrompt,
        authority: &LocalSessionAuthority,
        expires: DateTime<Utc>,
        revoke: &mut watch::Receiver<bool>,
        admitted: impl Fn() -> bool,
    ) -> Result<MessageBody, DomainError> {
        // Close is always available for this exact session's resources.
        if !matches!(
            &operation,
            Operation::Live(agentlink_protocol::BrowserOperation::Close {})
        ) {
            if *revoke.borrow()
                || revoke.has_changed().is_err()
                || !admitted()
                || Utc::now() >= expires
            {
                return Err(denied());
            }
            authority.authorize(self.session, self.peer, Capability::Browser)?;
            // Acquisition never grants a capability, and it performs only
            // local driver validation/copy. Each subsequent phase re-checks.
            let remaining = (expires - Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(Duration::from_secs(15));
            tokio::select! {biased; _=revoke.changed()=>return Err(denied()),
                result=tokio::time::timeout(remaining, self.refresh_owner_driver())=>result.map_err(|_|denied())??,
            }
        }
        let mut selected = None;
        let mut change = None;
        if let Some(rx) = self.selection.as_ref() {
            if rx.has_changed().map_err(|_| denied())? {
                self.approved_scope = None;
                self.page = None;
                self.close_live().await?;
            }
        }
        if let Some(rx) = self.selection.as_mut() {
            selected = rx.borrow_and_update().clone();
            change = Some(rx.clone());
        }
        let result = tokio::select! {
            biased;
            _=async {
                match change.as_mut() {Some(rx)=>{let _=rx.changed().await;},None=>std::future::pending::<()>().await}
            }=>None,
            r=self.execute_selected(request_id,operation,prompt,authority,expires,revoke,admitted,selected.as_ref())=>Some(r),
        };
        if let Some(r) = result {
            return r;
        }
        // A local change/clear invalidates the entire old observation, even while
        // the address/disclosure dialog is open. Never release a stale result.
        self.approved_scope = None;
        self.page = None;
        self.close_live().await?;
        if let Some(driver) = self.driver.as_ref() {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(10), driver.close()).await,
                Ok(Ok(()))
            ) {
                self.cleanup_unknown = true;
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "browser cleanup unconfirmed after local selection changed",
                ));
            }
        }
        Err(denied())
    }
    #[allow(clippy::too_many_arguments)]
    async fn execute_selected(
        &mut self,
        request_id: RequestId,
        operation: Operation,
        prompt: &dyn ApprovalPrompt,
        authority: &LocalSessionAuthority,
        expires: DateTime<Utc>,
        revoke: &mut watch::Receiver<bool>,
        admitted: impl Fn() -> bool,
        selected: Option<&BrowserNavigationRequest>,
    ) -> Result<MessageBody, DomainError> {
        if let Operation::Read(request) = &operation {
            request.validate()?;
        }
        if let Operation::Navigate(request) = &operation {
            request.validate()?;
        }
        let check = |revoke: &watch::Receiver<bool>| {
            if *revoke.borrow()
                || revoke.has_changed().is_err()
                || !admitted()
                || Utc::now() >= expires
            {
                return Err(denied());
            }
            authority.authorize(self.session, self.peer, Capability::Browser)
        };
        let mut scoped = selected.cloned().or_else(|| self.approved_scope.clone());
        if self.owner_managed && scoped.is_none() {
            let candidate = match &operation {
                Operation::Navigate(request) => Some(request.clone()),
                Operation::Read(request) if matches!(request.action, None | Some(agentlink_protocol::DocumentAction::Inspect)) => Some(request.page()),
                Operation::Live(agentlink_protocol::BrowserOperation::Navigate {url}) => Some(BrowserNavigationRequest {url:url.clone()}),
                _ => None,
            };
            if let Some(candidate) = candidate {
                candidate.validate()?;
                check(revoke)?;
                if self.cleanup_unknown || !self.driver.as_ref().is_some_and(|d|d.owner_scope_active()) { return Err(denied()); }
                let pending = PendingBrowserNavigation {peer:self.peer,session:self.session,request_id,request:candidate.clone(),expires_at:expires};
                let limit = (expires-Utc::now()).to_std().unwrap_or_default().min(Duration::from_secs(60));
                let approved = tokio::select! {biased;_=revoke.changed()=>false,r=tokio::time::timeout(limit,prompt.approve_browser_scope(&pending))=>r.unwrap_or(false)};
                if !approved || check(revoke).is_err() || !self.driver.as_ref().is_some_and(|d|d.owner_scope_active()) { return Err(denied()); }
                self.approved_scope = Some(candidate.clone());
                scoped = Some(candidate);
            }
        }
        let selected = scoped.as_ref();
        if let Operation::Live(op) = operation {
            return self
                .perform_live(
                    request_id, op, prompt, authority, expires, revoke, admitted, selected,
                )
                .await
                .map(MessageBody::BrowserObserved);
        }
        check(revoke)?;
        let driver = self.driver.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "no verified isolated browser adapter installed on target",
            )
        })?;
        match &operation {
            Operation::Navigate(_) if !driver.supports_navigation() => {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "external site navigation not available on target",
                ))
            }
            Operation::Read(_) if !driver.supports_static_read() => {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "static web reader unavailable",
                ))
            }
            Operation::FormCheck if !driver.supports_form_check() => {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "no verified managed form adapter on target",
                ))
            }
            _ => {}
        }
        if self.cleanup_unknown || self.seen.len() >= 16 || !self.seen.insert(request_id) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "browser request was already seen or adapter cleanup is unconfirmed",
            ));
        }
        // A selection belongs only to the current approved view on this session.
        // Consume it even on denial/timeout; an unknown request must not be replayed.
        let view = self.page.take();
        let address = match &operation {
            Operation::Read(r)
                if matches!(r.action, Some(agentlink_protocol::DocumentAction::Current)) =>
            {
                let current = view
                    .as_ref()
                    .filter(|v| v.observed.elapsed() < Duration::from_secs(120))
                    .map(|v| v.source.as_str())
                    .or_else(|| selected.map(|v| v.url.as_str()))
                    .ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::CapabilityUnavailable,
                            "no target-selected document or recent reviewed page in this session",
                        )
                    })?;
                Some(ApprovedDocumentAddress::from_control(
                    &BrowserReadRequest {
                        url: current.to_string(),
                        action: Some(agentlink_protocol::DocumentAction::Inspect),
                    },
                    None,
                )?)
            }
            Operation::Read(r) => Some(ApprovedDocumentAddress::from_control(r, view.as_ref())?),
            _ => None,
        };
        let record = |decision: &str, result: &str| {
            self.audit.record(AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: match operation {
                    Operation::Navigate(_) => "browser.navigate",
                    Operation::FormCheck => "browser.form_check",
                    Operation::Read(_) => "browser.read",
                    Operation::Live(_) => "browser.operate",
                }
                .into(),
                decision: decision.into(),
                result: format!(
                    "session={} peer={} request={request_id} {result}",
                    self.session, self.peer
                ),
                at: Utc::now(),
            })
        };
        let owner_scope = self.owner_managed;
        if owner_scope
            && (!driver.owner_scope_active()
                || !match &operation {
                    Operation::Read(_) => address
                        .as_ref()
                        .is_some_and(|dest| same_owner_origin(selected, dest.as_str())),
                    Operation::Navigate(r) => same_owner_origin(selected, &r.url),
                    Operation::FormCheck => true, // synthetic private local form only
                    Operation::Live(_) => false,
                })
        {
            record("denied", "outside current locally enabled plugin scope")?;
            return Err(denied());
        }
        let approval = async {
            if owner_scope {
                return driver.owner_scope_active();
            }
            match &operation {
                Operation::Navigate(request) => {
                    prompt
                        .approve_browser_navigation(&PendingBrowserNavigation {
                            peer: self.peer,
                            session: self.session,
                            request_id,
                            request: request.clone(),
                            expires_at: expires,
                        })
                        .await
                }
                Operation::Read(_) => {
                    let Some(dest) = address.as_ref() else {
                        return false;
                    };
                    prompt
                        .approve_browser_read(
                            &PendingBrowserNavigation {
                                peer: self.peer,
                                session: self.session,
                                request_id,
                                request: BrowserNavigationRequest {
                                    url: dest.as_str().to_owned(),
                                },
                                expires_at: expires,
                            },
                            None,
                        )
                        .await
                }
                Operation::Live(_) => false,
                Operation::FormCheck => {
                    prompt
                        .approve_browser_check(&PendingBrowserCheck {
                            peer: self.peer,
                            session: self.session,
                            request_id,
                            expires_at: expires,
                        })
                        .await
                }
            }
        };
        let limit = (expires - Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(Duration::from_secs(60));
        let approved = tokio::select! {biased; _=revoke.changed()=>false, result=tokio::time::timeout(limit,approval)=>result.unwrap_or(false)};
        if !approved || check(revoke).is_err() || (owner_scope && !driver.owner_scope_active()) {
            record("denied", "no driver launched")?;
            return Err(denied());
        }
        record(
            "approved",
            if owner_scope {
                "owner-enabled same-origin plugin scope; no page content recorded"
            } else {
                "exact operation; no page content recorded"
            },
        )?;
        check(revoke)?;
        // Use a short bounded operation; no replay of an unconfirmed request.
        let budget = (expires - Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(Duration::from_secs(20));
        let outcome = tokio::select! {biased; _=revoke.changed()=>Err(denied()),
        result=tokio::time::timeout(budget,async { match &operation { Operation::Live(_)=>Err(denied()),Operation::Navigate(r)=>driver.navigate_exact(r).await.map(|_|None),Operation::FormCheck=>driver.check_form().await.map(|_|None), Operation::Read(r)=> {
            if r.action.is_some() { driver.read_document(address.as_ref().ok_or_else(denied)?).await.map(Some) } else {
                driver.read_static(&r.page()).await.map(|text|Some(PublicDocument{text,controls:vec![]}))
            }
        } } })=>result.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::StateUnknown,"navigation result unconfirmed")))};
        let closed = matches!(
            tokio::time::timeout(Duration::from_secs(10), driver.close()).await,
            Ok(Ok(()))
        );
        if !closed {
            self.cleanup_unknown = true;
            record("unknown", "adapter cleanup unconfirmed")?;
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "browser cleanup unconfirmed; inspect target before retrying",
            ));
        }
        check(revoke)?;
        if owner_scope && !driver.owner_scope_active() {
            return Err(denied());
        }
        let preview = match outcome {
            Ok(text) => text,
            Err(error) => {
                record("failed", "no confirmed page observation")?;
                // Avoid untrusted upstream error text/URLs crossing the session.
                return Err(DomainError::new(
                    error.code(),
                    "isolated page observation not confirmed",
                ));
            }
        };
        if let Operation::Read(_) = &operation {
            let dest = address.ok_or_else(denied)?;
            let doc = preview.ok_or_else(denied)?;
            let review = agentlink_protocol::BrowserExcerpt {
                request_id,
                untrusted_document_text: doc.text,
                controls: doc.controls,
                source_url: dest.share_controls.then(|| dest.as_str().to_owned()),
            };
            review.validate()?;
            let pending = PendingBrowserNavigation {
                peer: self.peer,
                session: self.session,
                request_id,
                request: BrowserNavigationRequest {
                    url: dest.as_str().to_owned(),
                },
                expires_at: expires,
            };
            let limit = (expires - Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(Duration::from_secs(60));
            let mut disclosure = review.untrusted_document_text.clone();
            if let Some(source) = &review.source_url {
                disclosure.push_str("\n来源：");
                disclosure.push_str(source);
            }
            for c in &review.controls {
                disclosure.push('\n');
                disclosure.push_str(c.label());
                disclosure.push_str(" → ");
                disclosure.push_str(c.target());
                if let agentlink_protocol::DocumentControl::Search { field, .. } = c {
                    disclosure.push_str("（GET 参数：");
                    disclosure.push_str(field);
                    disclosure.push('）');
                }
            }
            let consent = if owner_scope {
                driver.owner_scope_active() && same_owner_origin(selected, dest.as_str())
            } else {
                tokio::select! {biased;_=revoke.changed()=>false,r=tokio::time::timeout(limit,prompt.approve_browser_read(&pending,Some(&disclosure)))=>r.unwrap_or(false)}
            };
            if !consent
                || check(revoke).is_err()
                || !driver.supports_static_read()
                || (owner_scope && !driver.owner_scope_active())
            {
                record("denied", "excerpt not shared")?;
                return Err(denied());
            }
            record(
                "completed",
                if owner_scope {
                    "owner-enabled same-origin excerpt; contents omitted"
                } else {
                    "owner reviewed exact excerpt; contents omitted"
                },
            )?;
            self.page = review
                .source_url
                .as_ref()
                .map(|source| document::DocumentView {
                    source: source.clone(),
                    controls: review.controls.clone(),
                    observed: std::time::Instant::now(),
                });
            return Ok(MessageBody::BrowserReadExcerpt(review));
        }
        record("completed", "exact page observed; resources closed")?;
        Ok(match operation {
            Operation::Read(_) | Operation::Live(_) => return Err(denied()),
            Operation::Navigate(_) => MessageBody::BrowserNavigated(BrowserNavigationReceipt {
                request_id,
                isolated_page_observed: true,
                resources_closed: true,
            }),
            Operation::FormCheck => {
                MessageBody::BrowserFormChecked(agentlink_protocol::BrowserFormReceipt {
                    request_id,
                    controls_observed: true,
                    fill_confirmed: true,
                    click_result_observed: true,
                    resources_closed: true,
                })
            }
        })
    }
}

impl ControllerSession {
    pub async fn browser_operate(
        &self,
        request_id: RequestId,
        operation: agentlink_protocol::BrowserOperation,
    ) -> Result<agentlink_protocol::BrowserOperationReceipt, DomainError> {
        use agentlink_protocol::BrowserOperation;
        operation.validate()?;
        let inspect = matches!(operation, BrowserOperation::Inspect {});
        let close = matches!(operation, BrowserOperation::Close {});
        self.browser_call(
            request_id,
            MessageBody::BrowserOperate(operation),
            move |body| match body {
                MessageBody::BrowserObserved(r)
                    if r.request_id == request_id
                        && r.resources_closed == close
                        && r.performed == (!inspect && !close)
                        && (!inspect
                            || (r.source_url.is_some() && r.untrusted_document_text.is_some())) =>
                {
                    r.validate()?;
                    Ok(r)
                }
                _ => Err(invalid_receipt()),
            },
        )
        .await
    }

    pub async fn browser_navigate(
        &self,
        request_id: RequestId,
        request: BrowserNavigationRequest,
    ) -> Result<BrowserNavigationReceipt, DomainError> {
        request.validate()?;
        self.browser_call(
            request_id,
            MessageBody::BrowserNavigate(request),
            |body| match body {
                MessageBody::BrowserNavigated(r)
                    if r.request_id == request_id
                        && r.isolated_page_observed
                        && r.resources_closed =>
                {
                    Ok(r)
                }
                _ => Err(invalid_receipt()),
            },
        )
        .await
    }
    pub async fn browser_read(
        &self,
        request_id: RequestId,
        request: impl Into<BrowserReadRequest>,
    ) -> Result<agentlink_protocol::BrowserExcerpt, DomainError> {
        let request = request.into();
        request.validate()?;
        let target_selected = matches!(
            request.action,
            Some(agentlink_protocol::DocumentAction::Current)
        );
        let expected_source = match &request.action {
            Some(agentlink_protocol::DocumentAction::Inspect) => Some(request.url.clone()),
            Some(agentlink_protocol::DocumentAction::Follow { target }) => Some(target.clone()),
            _ => None,
        };
        self.browser_call(
            request_id,
            MessageBody::BrowserRead(request),
            |body| match body {
                MessageBody::BrowserReadExcerpt(r)
                    if r.request_id == request_id
                        && (if target_selected {
                            r.source_url.is_some()
                        } else {
                            r.source_url == expected_source
                        }) =>
                {
                    r.validate()?;
                    Ok(r)
                }
                _ => Err(invalid_receipt()),
            },
        )
        .await
    }
    pub async fn browser_check_tools(
        &self,
        request_id: RequestId,
    ) -> Result<agentlink_protocol::BrowserFormReceipt, DomainError> {
        self.browser_call(
            request_id,
            MessageBody::BrowserFormCheck(agentlink_protocol::BrowserFormCheck {}),
            |body| match body {
                MessageBody::BrowserFormChecked(r)
                    if r.request_id == request_id
                        && r.controls_observed
                        && r.fill_confirmed
                        && r.click_result_observed
                        && r.resources_closed =>
                {
                    Ok(r)
                }
                _ => Err(invalid_receipt()),
            },
        )
        .await
    }
    async fn browser_call<T>(
        &self,
        request_id: RequestId,
        body: MessageBody,
        decode: impl FnOnce(MessageBody) -> Result<T, DomainError>,
    ) -> Result<T, DomainError> {
        if !self.granted_capabilities.contains(&Capability::Browser) {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "target has not granted the browser capability",
            ));
        }
        let _gate = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let message = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + chrono::Duration::seconds(120),
            body,
        };
        self.send_request(&message, &mut receipt).await?;
        let response = self
            .recv_response_for(message.request_id, message.deadline)
            .await?;
        if response.session_id != self.session_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "browser response session mismatch",
            ));
        }
        if let MessageBody::SessionRevoke(_) = response.body {
            receipt.confirm();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "browser session revoked",
            ));
        }
        if response.request_id != request_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "browser response request mismatch",
            ));
        }
        match response.body {
            MessageBody::Error(e) => {
                receipt.confirm();
                Err(DomainError::new(e.code, e.message))
            }
            body => {
                let result = decode(body)?;
                receipt.confirm();
                Ok(result)
            }
        }
    }
}
fn invalid_receipt() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "unconfirmed or mismatched browser receipt",
    )
}

#[cfg(test)]
mod owner_scope_tests {
    use super::*;
    use crate::{OwnerDecision, PendingApproval};
    use agentlink_identity::{InMemoryAuditSink, SystemClock};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    struct Deny;
    #[async_trait]
    impl ApprovalPrompt for Deny {
        async fn prompt_owner(&self, _: &PendingApproval) -> OwnerDecision {
            unreachable!("test has an explicit existing grant")
        }
    }
    struct Driver {
        enabled: AtomicBool,
        calls: AtomicUsize,
        opens: Arc<AtomicUsize>,
    }
    struct FirstSurface(Arc<AtomicUsize>);
    #[async_trait]
    impl LiveBrowserSurface for FirstSurface {
        fn available(&self) -> bool { true }
        async fn inspect(&self) -> Result<LiveSnapshot,DomainError> { Err(denied()) }
        async fn open_initial(&self) -> Result<(),DomainError> { self.0.fetch_add(1,Ordering::SeqCst);Ok(()) }
        async fn perform(&self,_:&agentlink_protocol::BrowserOperation)->Result<(),DomainError>{ Err(denied()) }
        async fn close(&self)->Result<(),DomainError>{ Ok(()) }
    }
    #[async_trait]
    impl ScopedBrowserNavigator for Driver {
        fn owner_scope_active(&self) -> bool {
            self.enabled.load(Ordering::SeqCst)
        }
        fn supports_live(&self)->bool {true}
        async fn open_live(&self,_:&BrowserNavigationRequest)->Result<Arc<dyn LiveBrowserSurface>,DomainError>{Ok(Arc::new(FirstSurface(self.opens.clone())))}
        async fn navigate_exact(&self, _: &BrowserNavigationRequest) -> Result<(), DomainError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn close(&self) -> Result<(), DomainError> {
            Ok(())
        }
    }
    struct Factory(Arc<Driver>, AtomicUsize);
    #[async_trait]
    impl OwnerBrowserDriverFactory for Factory {
        async fn acquire(&self) -> Result<Option<Arc<dyn ScopedBrowserNavigator>>, DomainError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(self
                .0
                .owner_scope_active()
                .then(|| self.0.clone() as Arc<dyn ScopedBrowserNavigator>))
        }
    }

    struct ApproveScope(AtomicUsize);
    #[async_trait]
    impl ApprovalPrompt for ApproveScope {
        async fn prompt_owner(&self, _: &PendingApproval) -> OwnerDecision { unreachable!() }
        async fn approve_browser_scope(&self, pending: &PendingBrowserNavigation) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst);
            pending.request.url=="https://test.invalid/start"
        }
    }
    #[tokio::test]
    async fn enabled_plugin_still_needs_session_origin_approval_and_revokes_on_pause() -> Result<(),Box<dyn std::error::Error>> {
        let audit=Arc::new(InMemoryAuditSink::new());
        let authority=LocalSessionAuthority::new(Arc::new(SystemClock), audit.clone());
        let session=SessionId::new();let peer=DeviceId::new();
        let grant=authority.approve_connected_session(session,peer,[1;32],[Capability::Browser].into_iter().collect())?;
        let driver=Arc::new(Driver{enabled:AtomicBool::new(true),calls:AtomicUsize::new(0),opens:Arc::new(AtomicUsize::new(0))});
        let factory=Arc::new(Factory(driver.clone(),AtomicUsize::new(0)));
        let (_stop,mut revoke)=watch::channel(false);
        let (_selection,rx)=watch::channel(None);
        let mut scoped=SessionBrowser::new(None,Some(rx),audit,session,peer).with_owner_factory(Some(factory));
        let navigate=|url:&str|Operation::Navigate(BrowserNavigationRequest{url:url.into()});
        let approved=ApproveScope(AtomicUsize::new(0));
        assert!(scoped.execute(RequestId::new(),navigate("https://test.invalid/start"),&Deny,&authority,grant.expires_at,&mut revoke,||true).await.is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst),0);
        scoped.execute(RequestId::new(),navigate("https://test.invalid/start"),&approved,&authority,grant.expires_at,&mut revoke,||true).await?;
        scoped.execute(RequestId::new(),navigate("https://test.invalid/other"),&Deny,&authority,grant.expires_at,&mut revoke,||true).await?;
        assert_eq!(approved.0.load(Ordering::SeqCst),1);
        assert!(scoped.execute(RequestId::new(),navigate("https://other.invalid/"),&approved,&authority,grant.expires_at,&mut revoke,||true).await.is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst),2);
        scoped.settle_live_on_pause(true).await?;
        assert!(scoped.execute(RequestId::new(),navigate("https://test.invalid/other"),&Deny,&authority,grant.expires_at,&mut revoke,||true).await.is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst),2);
        let first=||Operation::Live(agentlink_protocol::BrowserOperation::Navigate{url:"https://test.invalid/start".into()});
        assert!(scoped.execute(RequestId::new(),first(),&Deny,&authority,grant.expires_at,&mut revoke,||true).await.is_err());
        assert_eq!(driver.opens.load(Ordering::SeqCst),0);
        let reply=scoped.execute(RequestId::new(),first(),&approved,&authority,grant.expires_at,&mut revoke,||true).await?;
        assert!(matches!(reply,MessageBody::BrowserObserved(receipt) if receipt.performed && receipt.source_url.as_deref()==Some("https://test.invalid/start")));
        assert_eq!(driver.opens.load(Ordering::SeqCst),1);
        scoped.execute(RequestId::new(),Operation::Live(agentlink_protocol::BrowserOperation::Close{}),&Deny,&authority,grant.expires_at,&mut revoke,||true).await?;
        assert!(scoped.approved_scope.is_none());
        Ok(())
    }
    #[tokio::test]
    async fn only_granted_enabled_same_origin_is_admitted_without_dialog(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let audit = Arc::new(InMemoryAuditSink::new());
        let authority = LocalSessionAuthority::new(Arc::new(SystemClock), audit.clone());
        let session = SessionId::new();
        let peer = DeviceId::new();
        let grant = authority.approve_connected_session(
            session,
            peer,
            [1; 32],
            [Capability::Browser].into_iter().collect(),
        )?;
        let driver = Arc::new(Driver {
            enabled: AtomicBool::new(true),
            calls: AtomicUsize::new(0),
            opens:Arc::new(AtomicUsize::new(0)),
        });
        let factory = Arc::new(Factory(driver.clone(), AtomicUsize::new(0)));
        let (_stop, mut revoke) = watch::channel(false);
        let (scope, selection) = watch::channel(Some(BrowserNavigationRequest {
            url: "https://test.invalid/base".into(),
        }));
        let mut scoped = SessionBrowser::new(None, Some(selection), audit.clone(), session, peer)
            .with_owner_factory(Some(factory.clone()));
        let navigate =
            |url: &str| Operation::Navigate(BrowserNavigationRequest { url: url.into() });
        let call = scoped
            .execute(
                RequestId::new(),
                navigate("https://test.invalid/path"),
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true,
            )
            .await?;
        assert!(matches!(call, MessageBody::BrowserNavigated(_)));
        for foreign in [
            "https://other.invalid/path",
            "https://test.invalid:8443/path",
        ] {
            assert!(scoped
                .execute(
                    RequestId::new(),
                    navigate(foreign),
                    &Deny,
                    &authority,
                    grant.expires_at,
                    &mut revoke,
                    || true
                )
                .await
                .is_err());
        }
        assert_eq!(driver.calls.load(Ordering::SeqCst), 1);
        scope.send_replace(None);
        assert!(scoped
            .execute(
                RequestId::new(),
                navigate("https://test.invalid/path"),
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        scope.send_replace(Some(BrowserNavigationRequest {
            url: "https://test.invalid/base".into(),
        }));
        driver.enabled.store(false, Ordering::SeqCst);
        assert!(scoped
            .execute(
                RequestId::new(),
                navigate("https://test.invalid/path"),
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst), 1);
        let mut ungranted = SessionBrowser::new(None, None, audit, SessionId::new(), peer)
            .with_owner_factory(Some(factory.clone()));
        let before = factory.1.load(Ordering::SeqCst);
        assert!(ungranted
            .execute(
                RequestId::new(),
                navigate("https://test.invalid/path"),
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        assert_eq!(factory.1.load(Ordering::SeqCst), before);
        Ok(())
    }
}
