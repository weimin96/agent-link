//! Admission and disclosure for the target's independent managed browser.
//! A provider must enforce the approved origin via routing and use Chromium's
//! native sandbox; this is not an additional OS network sandbox.
use super::*;
use agentlink_protocol::{
    BrowserControl, BrowserControlRole, BrowserOperation, BrowserOperationReceipt,
};

#[derive(Clone, serde::Serialize)]
pub struct PendingLiveBrowser {
    pub peer: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    pub operation: BrowserOperation,
    pub url: String,
    pub control_label: Option<String>,
    pub preview: Option<String>,
    pub controls: Vec<BrowserControl>,
    pub expires_at: DateTime<Utc>,
}
pub struct LiveSnapshot {
    pub source_url: String,
    pub local_url: String,
    pub text: String,
    pub controls: Vec<BrowserControl>,
}
#[async_trait]
pub trait LiveBrowserSurface: Send + Sync {
    /// No content from the underlying profile may be exposed without approval.
    async fn inspect(&self) -> Result<LiveSnapshot, DomainError>;
    /// Open the exact reviewed starting page and verify it without exposing content.
    async fn open_initial(&self) -> Result<(), DomainError> { Err(unavailable()) }
    async fn perform(&self, op: &BrowserOperation) -> Result<(), DomainError>;
    async fn close(&self) -> Result<(), DomainError>;
    fn available(&self) -> bool;
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "provide a website address for target approval and enable its managed Agent Browser",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "managed browser result or cleanup unconfirmed; do not repeat the action",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "browser control expired, changed, used or outside its approved page",
    )
}
fn origin(url: &str) -> Result<reqwest::Url, DomainError> {
    reqwest::Url::parse(url).map_err(|_| DomainError::invalid_argument("invalid browser origin"))
}
impl SessionBrowser {
    pub(crate) async fn close_live(&mut self) -> Result<(), DomainError> {
        self.live_controls.clear();
        self.live_source = None;
        if let Some(surface) = self.live.clone() {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(10), surface.close()).await,
                Ok(Ok(()))
            ) {
                self.cleanup_unknown = true;
                return Err(unknown());
            }
            self.live = None;
        }
        Ok(())
    }
    /// Session-end teardown: close live surface AND the driver's own preflight
    /// Run (check_form `state` slot is not covered by close_live alone).
    pub(crate) async fn shutdown(&mut self) -> Result<(), DomainError> {
        self.approved_scope = None;
        let live = self.close_live().await;
        let driver_closed = match self.driver.as_ref() {
            Some(driver) => matches!(
                tokio::time::timeout(Duration::from_secs(10), driver.close()).await,
                Ok(Ok(()))
            ),
            None => true,
        };
        live?;
        if !driver_closed {
            self.cleanup_unknown = true;
            return Err(unknown());
        }
        Ok(())
    }
    pub(crate) fn has_live(&self) -> bool {
        self.live.is_some()
    }
    pub(crate) async fn settle_live_on_pause(&mut self, paused: bool) -> Result<(), DomainError> {
        if paused || self.live.as_ref().is_some_and(|s| !s.available()) {
            self.approved_scope = None;
            self.page = None;
            self.close_live().await?;
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn perform_live(
        &mut self,
        id: RequestId,
        op: BrowserOperation,
        prompt: &dyn ApprovalPrompt,
        authority: &LocalSessionAuthority,
        expires: DateTime<Utc>,
        revoke: &mut watch::Receiver<bool>,
        admitted: impl Fn() -> bool,
        selected: Option<&BrowserNavigationRequest>,
    ) -> Result<BrowserOperationReceipt, DomainError> {
        op.validate()?;
        let mut receipt = BrowserOperationReceipt {
            request_id: id,
            source_url: None,
            untrusted_document_text: None,
            controls: vec![],
            performed: false,
            resources_closed: false,
        };
        let audit = |decision: &str, result: &str| {
            self.audit.record(AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: "browser.operate".into(),
                decision: decision.into(),
                result: format!(
                    "session={} peer={} request={} {}",
                    self.session, self.peer, id, result
                ),
                at: Utc::now(),
            })
        };
        // Stop never requires an additional prompt, but cannot stop resources
        // belonging to another session.
        if matches!(op, BrowserOperation::Close {}) {
            self.approved_scope = None;
            self.page = None;
            self.close_live().await?;
            receipt.resources_closed = true;
            return Ok(receipt);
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
        check(revoke)?;
        if self.cleanup_unknown || self.live_seen.len() >= 4096 || !self.live_seen.insert(id) {
            return Err(conflict());
        }
        let driver = self
            .driver
            .clone()
            .filter(|d| d.supports_live())
            .ok_or_else(unavailable)?;
        let selected = selected.ok_or_else(unavailable)?;
        let owner_scope = self.owner_managed;
        if owner_scope && !driver.owner_scope_active() {
            return Err(denied());
        }
        let prior = std::mem::take(&mut self.live_controls);
        let mut scope = self
            .live_source
            .clone()
            .unwrap_or_else(|| selected.url.clone());
        // Only a newly approved session origin can open its first live page via
        // Navigate. Legacy local selections retain the existing Inspect path.
        let first_navigation = self.live.is_none() && owner_scope && self.approved_scope.as_ref()==Some(selected) && matches!(&op,BrowserOperation::Navigate{url} if url==&selected.url);
        let label = match &op {
            BrowserOperation::Inspect {} => None,
            BrowserOperation::Navigate { url } => {
                if (self.live.is_none() && !first_navigation) || origin(url)?.origin() != origin(&selected.url)?.origin() {
                    return Err(conflict());
                }
                scope = url.clone();
                None
            }
            BrowserOperation::Click { control_id } | BrowserOperation::Fill { control_id, .. } => {
                if self.live.is_none() {
                    return Err(conflict());
                }
                let c = prior
                    .into_iter()
                    .find(|c| c.control_id == *control_id)
                    .ok_or_else(conflict)?;
                if matches!(op, BrowserOperation::Fill { .. })
                    != (c.role == BrowserControlRole::Textbox)
                {
                    return Err(conflict());
                }
                Some(c.label)
            }
            BrowserOperation::Close {} => return Err(conflict()),
        };
        let request = PendingLiveBrowser {
            peer: self.peer,
            session: self.session,
            request_id: id,
            operation: op.clone(),
            url: scope,
            control_label: label,
            preview: None,
            controls: vec![],
            expires_at: expires,
        };
        let approved = if owner_scope {
            driver.owner_scope_active()
        } else {
            tokio::select! {biased;_=revoke.changed()=>false,v=tokio::time::timeout(Duration::from_secs(60),prompt.approve_live_browser(&request))=>v.unwrap_or(false)}
        };
        if !approved || check(revoke).is_err() || (owner_scope && !driver.owner_scope_active()) {
            audit("denied", "no browser action")?;
            return Err(denied());
        }
        audit(
            "approved",
            if owner_scope {
                "owner-enabled browser scope; private profile and origin; no content recorded"
            } else {
                "exact browser operation; private profile and origin; no content recorded"
            },
        )?;
        // The monitor owns only this surface. It can never close a browser
        // attached to a different route/profile or touch the user's browser.
        if self.live.is_none() {
            let surface = tokio::select! {biased;_=revoke.changed()=>Err(denied()), r=tokio::time::timeout(Duration::from_secs(20),driver.open_live(selected))=>r.unwrap_or_else(|_|Err(unknown()))}?;
            let mut stop = revoke.clone();
            let mut selection = self.selection.clone();
            let watched = Arc::downgrade(&surface);
            tokio::spawn(async move {
                tokio::select! {
                    _=stop.changed()=>{},
                    _=async{match selection.as_mut(){Some(s)=>{let _=s.changed().await;},None=>std::future::pending::<()>().await}}=>{},

                }
                if let Some(watched) = watched.upgrade() {
                    let _ = watched.close().await;
                }
            });
            self.live = Some(surface);
            self.live_source = Some(selected.url.clone());
        }
        let surface = self.live.clone().ok_or_else(unavailable)?;
        if !surface.available() {
            self.close_live().await?;
            return Err(unknown());
        }
        let result = tokio::select! {biased;_=revoke.changed()=>Err(denied()),r=tokio::time::timeout(Duration::from_secs(20),async {
            if matches!(op,BrowserOperation::Inspect {}){surface.inspect().await.map(Some)}else if first_navigation {surface.open_initial().await.map(|_|None)} else{surface.perform(&op).await.map(|_|None)}
        })=>r.unwrap_or_else(|_|Err(unknown()))};
        let result = match result {
            Ok(v) => v,
            Err(e) => {
                self.close_live().await?;
                return Err(e);
            }
        };
        if check(revoke).is_err()
            || (owner_scope && (!driver.owner_scope_active() || !surface.available()))
        {
            self.close_live().await?;
            return Err(denied());
        }
        if let Some(observed) = result {
            if origin(&observed.source_url)?.origin() != origin(selected.url.as_str())?.origin() {
                self.close_live().await?;
                return Err(conflict());
            }
            receipt.source_url = Some(observed.source_url.clone());
            receipt.untrusted_document_text = Some(observed.text.clone());
            receipt.controls = observed.controls;
            receipt.validate()?;
            let disclose = PendingLiveBrowser {
                url: observed.local_url.clone(),
                preview: Some(observed.text),
                controls: receipt.controls.clone(),
                ..request
            };
            let consent = if owner_scope {
                driver.owner_scope_active()
            } else {
                tokio::select! {biased;_=revoke.changed()=>false,r=tokio::time::timeout(Duration::from_secs(60),prompt.approve_live_browser(&disclose))=>r.unwrap_or(false)}
            };
            if !consent
                || check(revoke).is_err()
                || !surface.available()
                || (owner_scope && !driver.owner_scope_active())
            {
                self.close_live().await?;
                return Err(denied());
            }
            self.live_source = Some(observed.local_url);
            self.live_controls = receipt.controls.clone();
        } else {
            receipt.performed = true;
            if first_navigation { receipt.source_url = Some(selected.url.clone()); }
        }
        audit(
            "completed",
            if receipt.performed {
                "browser action dispatched under owner authorization; fill value or exact navigation verified where applicable; task effect not asserted"
            } else {
                "browser observation under owner authorization; content omitted"
            },
        )?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use agentlink_identity::InMemoryAuditSink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockSurface {
        closes: AtomicUsize,
        fail: bool,
    }
    #[async_trait]
    impl LiveBrowserSurface for MockSurface {
        async fn inspect(&self) -> Result<LiveSnapshot, DomainError> {
            Err(unavailable())
        }
        async fn perform(&self, _: &BrowserOperation) -> Result<(), DomainError> {
            Ok(())
        }
        async fn close(&self) -> Result<(), DomainError> {
            self.closes.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "synthetic surface close failure",
                ))
            } else {
                Ok(())
            }
        }
        fn available(&self) -> bool {
            true
        }
    }

    struct MockDriver {
        closes: AtomicUsize,
        fail: bool,
    }
    #[async_trait]
    impl ScopedBrowserNavigator for MockDriver {
        async fn navigate_exact(&self, _: &BrowserNavigationRequest) -> Result<(), DomainError> {
            Ok(())
        }
        async fn close(&self) -> Result<(), DomainError> {
            self.closes.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "synthetic driver close failure",
                ))
            } else {
                Ok(())
            }
        }
    }

    fn build_browser(
        surface_fail: bool,
        driver_fail: bool,
    ) -> (SessionBrowser, Arc<MockSurface>, Arc<MockDriver>) {
        let audit = Arc::new(InMemoryAuditSink::new());
        let surface = Arc::new(MockSurface {
            closes: AtomicUsize::new(0),
            fail: surface_fail,
        });
        let driver = Arc::new(MockDriver {
            closes: AtomicUsize::new(0),
            fail: driver_fail,
        });
        let mut browser = SessionBrowser::new(
            Some(driver.clone()),
            None,
            audit,
            SessionId::new(),
            DeviceId::new(),
        );
        browser.live = Some(surface.clone());
        (browser, surface, driver)
    }

    #[tokio::test]
    async fn shutdown_closes_both_live_surface_and_driver() -> Result<(), DomainError> {
        let (mut browser, surface, driver) = build_browser(false, false);
        browser.shutdown().await?;
        assert_eq!(surface.closes.load(Ordering::SeqCst), 1);
        assert_eq!(driver.closes.load(Ordering::SeqCst), 1);
        assert!(!browser.has_live());
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_does_not_skip_driver_close_when_surface_close_fails() {
        let (mut browser, surface, driver) = build_browser(true, false);
        assert!(browser.shutdown().await.is_err());
        assert_eq!(surface.closes.load(Ordering::SeqCst), 1);
        assert_eq!(driver.closes.load(Ordering::SeqCst), 1);

        let (mut browser, _surface, driver) = build_browser(false, true);
        assert!(browser.shutdown().await.is_err());
        assert_eq!(driver.closes.load(Ordering::SeqCst), 1);
        assert!(browser.cleanup_unknown);
    }
}
