//! Separate native-window authority. No terminal/browser grant substitutes for
//! an initial Computer grant, a chosen window or target approval of this exact action.
use crate::{ApprovalPrompt, ControllerSession, PendingReceipt};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use devbridge_domain::{
    Capability, DeviceId, DomainError, ErrorCode, MessageId, RequestId, SessionId,
};
use devbridge_identity::{AuditEvent, AuditSink, LocalSessionAuthority};
use devbridge_protocol::{
    ComputerEvidence, ComputerFrame, ComputerOperation, ComputerReceipt, InnerMessage, MessageBody,
};
use std::{
    collections::BTreeSet,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::sync::watch;

/// Fixed, content-free native backend diagnostics. Never forward a driver's
/// exception, window title, action text, token, path or screenshot to a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CuaFailure {
    PluginRejected,
    WindowChangedBefore,
    PrivateService,
    ManifestHandshake,
    NativeFocus,
    CaptureUnavailable,
    CaptureInvalid,
    BeforeDispatch,
    DriverBackgroundUnavailable,
    DriverPolicyRefused,
    DriverUipi,
    DriverInputUncertain,
    PostScopeLost,
    CleanupUncertain,
    TimeoutBeforeDispatch,
    TimeoutAfterDispatch,
    NativeScrollUnavailable,
    ScrollBoundary,
}
impl CuaFailure {
    const ALL: [Self; 18] = [
        Self::PluginRejected,
        Self::WindowChangedBefore,
        Self::PrivateService,
        Self::ManifestHandshake,
        Self::NativeFocus,
        Self::CaptureUnavailable,
        Self::CaptureInvalid,
        Self::BeforeDispatch,
        Self::DriverBackgroundUnavailable,
        Self::DriverPolicyRefused,
        Self::DriverUipi,
        Self::DriverInputUncertain,
        Self::PostScopeLost,
        Self::CleanupUncertain,
        Self::TimeoutBeforeDispatch,
        Self::TimeoutAfterDispatch,
        Self::NativeScrollUnavailable,
        Self::ScrollBoundary,
    ];
    pub const fn tag(self) -> &'static str {
        match self {
            Self::PluginRejected => "CUA_PLUGIN_REJECTED",
            Self::WindowChangedBefore => "CUA_WINDOW_CHANGED",
            Self::PrivateService => "CUA_PRIVATE_SERVICE",
            Self::ManifestHandshake => "CUA_MANIFEST_HANDSHAKE",
            Self::NativeFocus => "CUA_NATIVE_FOCUS",
            Self::CaptureUnavailable => "CUA_CAPTURE_UNAVAILABLE",
            Self::CaptureInvalid => "CUA_CAPTURE_INVALID",
            Self::BeforeDispatch => "CUA_BEFORE_DISPATCH",
            Self::DriverBackgroundUnavailable => "CUA_BACKGROUND_UNAVAILABLE",
            Self::DriverPolicyRefused => "CUA_DRIVER_POLICY_REFUSED",
            Self::DriverUipi => "CUA_UIPI_BLOCKED",
            Self::DriverInputUncertain => "CUA_INPUT_UNCERTAIN",
            Self::PostScopeLost => "CUA_POST_SCOPE_LOST",
            Self::CleanupUncertain => "CUA_CLEANUP_UNCERTAIN",
            Self::TimeoutBeforeDispatch => "CUA_TIMEOUT_BEFORE_DISPATCH",
            Self::TimeoutAfterDispatch => "CUA_TIMEOUT_AFTER_DISPATCH",
            Self::NativeScrollUnavailable => "CUA_NATIVE_SCROLL_UNAVAILABLE",
            Self::ScrollBoundary => "CUA_SCROLL_BOUNDARY",
        }
    }
    pub const fn message(self) -> &'static str {
        match self {
            Self::PluginRejected => "CUA_PLUGIN_REJECTED: 官方驱动身份或本机插件状态未通过核验",
            Self::WindowChangedBefore => "CUA_WINDOW_CHANGED: 输入前无法核验原窗口身份，未派发",
            Self::PrivateService => "CUA_PRIVATE_SERVICE: 私有驱动或命名管道未通过核验",
            Self::ManifestHandshake => "CUA_MANIFEST_HANDSHAKE: 受限驱动握手未通过核验",
            Self::NativeFocus => {
                "CUA_NATIVE_FOCUS: 批准后未能核验所选窗口焦点或原生安全上下文，未派发"
            }
            Self::CaptureUnavailable => "CUA_CAPTURE_UNAVAILABLE: 原生窗口画面未取得，未派发",
            Self::CaptureInvalid => "CUA_CAPTURE_INVALID: 画面或可访问性树不能安全核验，未派发",
            Self::BeforeDispatch => "CUA_BEFORE_DISPATCH: 输入前窗口或授权核验不通过，未派发",
            Self::DriverBackgroundUnavailable => {
                "CUA_BACKGROUND_UNAVAILABLE: 驱动明确拒绝该窗口的后台输入，未派发；不会改用全局键鼠"
            }
            Self::DriverPolicyRefused => "CUA_DRIVER_POLICY_REFUSED: 驱动拒绝受限窗口操作，未派发",
            Self::DriverUipi => "CUA_UIPI_BLOCKED: Windows 安全完整性限制拒绝输入，未派发",
            Self::DriverInputUncertain => {
                "CUA_INPUT_UNCERTAIN: 驱动输入效果或派发未获确认，请在本机核实，不要重试"
            }
            Self::PostScopeLost => {
                "CUA_POST_SCOPE_LOST: 输入后不能核验原窗口，请在本机核实，不要重试"
            }
            Self::CleanupUncertain => {
                "CUA_CLEANUP_UNCERTAIN: 私有驱动回收未确认，请在本机核实，不要重试"
            }
            Self::TimeoutBeforeDispatch => "CUA_TIMEOUT_BEFORE_DISPATCH: 输入前核验超时，未派发",
            Self::TimeoutAfterDispatch => {
                "CUA_TIMEOUT_AFTER_DISPATCH: 输入途中超时，结果未知，请在本机核实，不要重试"
            }
            Self::NativeScrollUnavailable => {
                "CUA_NATIVE_SCROLL_UNAVAILABLE: 所选位置没有可核验的原生滚动模式，未派发"
            }
            Self::ScrollBoundary => "CUA_SCROLL_BOUNDARY: 已到达指定方向边界，未派发",
        }
    }
    pub const fn code(self) -> ErrorCode {
        match self {
            Self::DriverInputUncertain
            | Self::PostScopeLost
            | Self::CleanupUncertain
            | Self::TimeoutAfterDispatch => ErrorCode::StateUnknown,
            Self::PluginRejected
            | Self::PrivateService
            | Self::ManifestHandshake
            | Self::CaptureUnavailable
            | Self::DriverBackgroundUnavailable
            | Self::DriverUipi
            | Self::NativeScrollUnavailable
            | Self::ScrollBoundary => ErrorCode::CapabilityUnavailable,
            _ => ErrorCode::PermissionDenied,
        }
    }
    pub const fn recoverable(self) -> bool {
        matches!(
            self,
            Self::DriverBackgroundUnavailable
                | Self::DriverPolicyRefused
                | Self::DriverUipi
                | Self::NativeScrollUnavailable
                | Self::ScrollBoundary
        )
    }
    pub fn error(self) -> DomainError {
        DomainError::new(self.code(), self.message())
    }
    pub fn from_error(error: &DomainError) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| error.code() == kind.code() && error.message() == kind.message())
    }
}
#[derive(Clone, serde::Serialize)]
pub struct PendingComputerOperation {
    pub peer: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    /// Local human-recognizable app/control only. This is not driver output.
    pub scope_label: String,
    pub operation: ComputerOperation,
    pub expires_at: DateTime<Utc>,
    /// Exact local image; never part of audit records. For snapshots this
    /// second approval is disclosure of precisely these bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ComputerFrame>,
    pub phase: &'static str,
}

/// Constructed only from a target-local, owner-selected exact window. The
/// concrete provider rechecks process lifetime, window and control identity
/// just before use. Window references and callbacks cannot arrive over IPC
/// from the controller. No logging of content or automatic write retry.
#[async_trait]
pub trait ScopedComputerProvider: Send + Sync {
    /// Only a real owner-selected, currently live native scope may authorize
    /// the already-approved capability without another dialog.
    fn owner_scope_active(&self) -> bool {
        false
    }
    fn approval_subject(
        &self,
        session: SessionId,
        peer: DeviceId,
        op: &ComputerOperation,
    ) -> Result<String, DomainError>;
    /// Visual providers retain one in-memory exact frame, invalid on any input.
    fn preview_for_action(
        &self,
        _session: SessionId,
        _peer: DeviceId,
        _op: &ComputerOperation,
    ) -> Result<ComputerFrame, DomainError> {
        Err(denied())
    }
    fn mark_frame_shared(
        &self,
        _session: SessionId,
        _peer: DeviceId,
        _frame: RequestId,
    ) -> Result<(), DomainError> {
        Err(denied())
    }
    fn forget_frame(&self) {}
    async fn perform_approved(
        &self,
        session: SessionId,
        peer: DeviceId,
        request_id: RequestId,
        operation: &ComputerOperation,
        expires_at: DateTime<Utc>,
        cancel: watch::Receiver<bool>,
    ) -> Result<ComputerReceipt, DomainError>;
    /// Invalidate handles and terminate our private children only. Idempotent.
    async fn stop(&self) -> Result<(), DomainError>;
}

/// Local-only selected-window supplier. Consumes the exact owner selection
/// and issues a new scoped provider; never accepts a peer-supplied window.
#[async_trait]
pub trait OwnerComputerDriverFactory: Send + Sync {
    async fn acquire(&self) -> Result<Option<Arc<dyn ScopedComputerProvider>>, DomainError>;
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "native window operation denied, revoked, expired or paused",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "native window result unconfirmed; do not replay",
    )
}

pub(crate) struct SessionComputer {
    driver: Option<Arc<dyn ScopedComputerProvider>>,
    factory: Option<Arc<dyn OwnerComputerDriverFactory>>,
    owner_managed: bool,
    audit: Arc<dyn AuditSink>,
    session: SessionId,
    peer: DeviceId,
    seen: BTreeSet<RequestId>,
    poisoned: bool,
}
impl SessionComputer {
    pub(crate) fn new(
        driver: Option<Arc<dyn ScopedComputerProvider>>,
        audit: Arc<dyn AuditSink>,
        session: SessionId,
        peer: DeviceId,
    ) -> Self {
        Self {
            driver,
            factory: None,
            owner_managed: false,
            audit,
            session,
            peer,
            seen: BTreeSet::new(),
            poisoned: false,
        }
    }
    pub(crate) fn with_owner_factory(
        mut self,
        factory: Option<Arc<dyn OwnerComputerDriverFactory>>,
    ) -> Self {
        self.factory = factory;
        self
    }

    async fn refresh_owner_driver(&mut self) -> Result<(), DomainError> {
        let Some(factory) = self.factory.clone() else {
            return Ok(());
        };
        if self.poisoned {
            return Err(unknown());
        }
        if self.owner_managed && self.driver.as_ref().is_some_and(|d| d.owner_scope_active()) {
            return Ok(());
        }
        if let Some(prior) = self.driver.as_ref() {
            prior.forget_frame();
            if !matches!(
                tokio::time::timeout(Duration::from_secs(4), prior.stop()).await,
                Ok(Ok(()))
            ) {
                self.poisoned = true;
                return Err(unknown());
            }
        }
        self.driver = None;
        if let Some(driver) = factory.acquire().await? {
            if !driver.owner_scope_active() {
                return Err(denied());
            }
            self.driver = Some(driver);
            self.owner_managed = true;
        }
        Ok(())
    }
    /// On session disconnect/expiry/local revoke the host must call stop.
    pub(crate) async fn stop(&mut self) -> Result<(), DomainError> {
        self.poisoned = true;
        if let Some(driver) = &self.driver {
            tokio::time::timeout(Duration::from_secs(4), driver.stop())
                .await
                .map_err(|_| unknown())??;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn perform(
        &mut self,
        id: RequestId,
        op: ComputerOperation,
        prompt: &dyn ApprovalPrompt,
        authority: &LocalSessionAuthority,
        expires: DateTime<Utc>,
        revoke: &mut watch::Receiver<bool>,
        admitted: impl Fn() -> bool,
    ) -> Result<ComputerReceipt, DomainError> {
        op.validate()?;
        let session = self.session;
        let peer = self.peer;
        let check = |rx: &watch::Receiver<bool>| {
            if *rx.borrow() || rx.has_changed().is_err() || !admitted() || Utc::now() >= expires {
                return Err(denied());
            }
            authority.authorize(session, peer, Capability::Computer)
        };
        check(revoke)?;
        if self.poisoned {
            return Err(unknown());
        }
        let remaining = (expires - Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(Duration::from_secs(15));
        tokio::select! {biased; _=revoke.changed()=>return Err(denied()),
            result=tokio::time::timeout(remaining,self.refresh_owner_driver())=>result.map_err(|_|denied())??,
        }
        check(revoke)?;
        let driver = self.driver.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "target owner has not selected a verified native window",
            )
        })?;
        if self.poisoned || self.seen.len() >= 256 || !self.seen.insert(id) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "native window request already consumed or session closed",
            ));
        }
        let owner_scope = self.owner_managed;
        if owner_scope && !driver.owner_scope_active() {
            return Err(denied());
        }
        let label = driver.approval_subject(self.session, self.peer, &op)?;
        let preview = if op.frame_id().is_some() {
            let frame = driver.preview_for_action(self.session, self.peer, &op)?;
            if !op.inside(&frame) {
                return Err(denied());
            }
            Some(frame)
        } else {
            None
        };
        let pending = PendingComputerOperation {
            session: self.session,
            peer: self.peer,
            request_id: id,
            scope_label: label,
            operation: op.clone(),
            expires_at: expires,
            preview,
            phase: if matches!(op, ComputerOperation::Snapshot) {
                "capture"
            } else {
                "operate"
            },
        };
        let budget = |max| {
            (expires - Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(Duration::from_secs(max))
        };
        let record = |decision: &str, result: &str| {
            self.audit.record(AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: op.category().into(),
                decision: decision.into(),
                result: format!(
                    "session={} peer={} request={id} {result}",
                    self.session, self.peer
                ),
                at: Utc::now(),
            })
        };
        let approved = if owner_scope {
            driver.owner_scope_active()
        } else {
            tokio::select! {biased; _=revoke.changed()=>false, r=tokio::time::timeout(budget(60),prompt.approve_computer_operation(&pending))=>r.unwrap_or(false)}
        };
        if !approved || check(revoke).is_err() || (owner_scope && !driver.owner_scope_active()) {
            driver.forget_frame();
            record("denied", "no action dispatched")?;
            return Err(denied());
        }
        record(
            "approved",
            if owner_scope {
                "owner-enabled exact window scope and validated action"
            } else {
                "exact selected window and action"
            },
        )?;
        check(revoke)?;
        let cancel = revoke.clone();
        let result = tokio::select! {biased; _=revoke.changed()=>Err(denied()), r=tokio::time::timeout(budget(15),driver.perform_approved(self.session,self.peer,id,&op,expires,cancel))=>r.unwrap_or_else(|_|Err(unknown()))};
        let result = result.and_then(|r| {
            check(revoke)?;
            if owner_scope && !driver.owner_scope_active() {
                return Err(denied());
            }
            let evidence = r.evidence_for(id, &op).map_err(|_| unknown())?;
            Ok((r, evidence))
        });
        match result {
            Ok((receipt, evidence)) => {
                if let Some(frame) = receipt.frame.as_ref() {
                    check(revoke)?;
                    // This is a different local decision from acquisition.
                    // Do not release pixels/opaque frame authority until both
                    // approvals and all liveness checks hold.
                    let share = PendingComputerOperation {
                        preview: Some(frame.clone()),
                        phase: "share",
                        scope_label: format!(
                            "{} · 分享下方截图（仅此确切画面）",
                            pending.scope_label
                        ),
                        ..pending.clone()
                    };
                    let allowed = if owner_scope {
                        driver.owner_scope_active()
                    } else {
                        tokio::select! {biased; _=revoke.changed()=>false,r=tokio::time::timeout(budget(45),prompt.approve_computer_operation(&share))=>r.unwrap_or(false)}
                    };
                    if !allowed
                        || check(revoke).is_err()
                        || (owner_scope && !driver.owner_scope_active())
                    {
                        driver.forget_frame();
                        record("denied", "image disclosure refused")?;
                        return Err(denied());
                    }
                    driver.mark_frame_shared(self.session, self.peer, frame.frame_id)?;
                    if let Err(e) = check(revoke) {
                        driver.forget_frame();
                        return Err(e);
                    }
                    record(
                        "approved",
                        if owner_scope {
                            "owner-enabled window scope: exact captured image disclosure"
                        } else {
                            "exact captured image disclosure"
                        },
                    )?;
                }
                let (decision, explanation) = match evidence {
                    ComputerEvidence::Observed => (
                        "completed",
                        "selected window observation; no external effect asserted",
                    ),
                    ComputerEvidence::ControlEffectVerified => (
                        "completed",
                        "exact native control readback confirmed; no external business outcome asserted",
                    ),
                    ComputerEvidence::InputDispatched => (
                        "dispatched",
                        "exact input dispatched once; business outcome not verified",
                    ),
                };
                record(decision, explanation)?;
                Ok(receipt)
            }
            Err(e) if op.visual() && e.code() == ErrorCode::RequestConflict => {
                // The backend proved a new frame mismatch BEFORE attempting
                // input. Retire that frame permanently; a newly approved
                // screenshot can be requested without guessing or replay.
                driver.forget_frame();
                record("denied", "stale frame; no input dispatched")?;
                Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "window frame changed; request a new owner-reviewed screenshot",
                ))
            }
            Err(e)
                if op.visual()
                    && CuaFailure::from_error(&e).is_some_and(CuaFailure::recoverable) =>
            {
                driver.forget_frame();
                let reason = CuaFailure::from_error(&e).ok_or_else(unknown)?;
                record("denied", reason.tag())?;
                Err(reason.error())
            }
            Err(e) => {
                // Do not permit a new ID to repeat an uncertain write.
                self.poisoned = true;
                driver.forget_frame();
                let safe = op.visual().then(|| CuaFailure::from_error(&e)).flatten();
                record(
                    "stopped",
                    safe.map_or("no confirmed result; inspect target", CuaFailure::tag),
                )?;
                tokio::time::timeout(Duration::from_secs(4), driver.stop())
                    .await
                    .map_err(|_| unknown())??;
                Err(safe.map_or_else(
                    || DomainError::new(e.code(), "window operation halted; no automatic replay"),
                    CuaFailure::error,
                ))
            }
        }
    }
}

impl ControllerSession {
    pub async fn computer_operate(
        &self,
        request_id: RequestId,
        operation: ComputerOperation,
    ) -> Result<ComputerReceipt, DomainError> {
        operation.validate()?;
        if !self.granted_capabilities.contains(&Capability::Computer) {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "target has not granted selected-window control",
            ));
        }
        let _gate = self.begin_rpc().await?;
        let mut pending = PendingReceipt::new(&self.closing);
        let message = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now()
                + chrono::Duration::seconds(if matches!(operation, ComputerOperation::Snapshot) {
                    120
                } else {
                    90
                }),
            body: MessageBody::ComputerOperate(operation.clone()),
        };
        self.send_request(&message, &mut pending).await?;
        let response = self
            .recv_response_for(message.request_id, message.deadline)
            .await?;
        if response.session_id != self.session_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "computer response session mismatch",
            ));
        }
        if matches!(response.body, MessageBody::SessionRevoke(_)) {
            pending.confirm();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "target revoked computer operation",
            ));
        }
        if response.request_id != request_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "computer response request mismatch",
            ));
        }
        match response.body {
            MessageBody::Error(e) => {
                pending.confirm();
                Err(DomainError::new(e.code, e.message))
            }
            MessageBody::ComputerObserved(r) => {
                r.validate(request_id, &operation).map_err(|_| unknown())?;
                pending.confirm();
                Ok(r)
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unconfirmed computer operation",
            )),
        }
    }
}

#[cfg(test)]
mod cua_diagnostic_tests {
    use super::*;
    #[test]
    fn only_exact_static_reason_and_code_are_forwardable() {
        for reason in CuaFailure::ALL {
            assert_eq!(CuaFailure::from_error(&reason.error()), Some(reason));
            assert!(CuaFailure::from_error(&DomainError::new(
                reason.code(),
                format!("{} secret", reason.message())
            ))
            .is_none());
        }
        assert!(CuaFailure::from_error(&DomainError::new(
            ErrorCode::StateUnknown,
            CuaFailure::NativeFocus.message()
        ))
        .is_none());
        assert!(!CuaFailure::DriverInputUncertain.recoverable());
        assert!(CuaFailure::DriverBackgroundUnavailable.recoverable());
    }
}

#[cfg(test)]
mod owner_scope_tests {
    use super::*;
    use crate::{OwnerDecision, PendingApproval};
    use devbridge_identity::{InMemoryAuditSink, SystemClock};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    struct Deny;
    #[async_trait]
    impl ApprovalPrompt for Deny {
        async fn prompt_owner(&self, _: &PendingApproval) -> OwnerDecision {
            unreachable!("test has an explicit existing grant")
        }
    }
    struct Driver {
        active: AtomicBool,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl ScopedComputerProvider for Driver {
        fn owner_scope_active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }
        fn approval_subject(
            &self,
            _: SessionId,
            _: DeviceId,
            op: &ComputerOperation,
        ) -> Result<String, DomainError> {
            if self.owner_scope_active() && matches!(op, ComputerOperation::Inspect) {
                Ok("Synthetic selected window".into())
            } else {
                Err(denied())
            }
        }
        async fn perform_approved(
            &self,
            _: SessionId,
            _: DeviceId,
            id: RequestId,
            _: &ComputerOperation,
            _: DateTime<Utc>,
            _: watch::Receiver<bool>,
        ) -> Result<ComputerReceipt, DomainError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ComputerReceipt {
                request_id: id,
                controls: vec![],
                performed: true,
                dispatched: false,
                frame: None,
            })
        }
        async fn stop(&self) -> Result<(), DomainError> {
            Ok(())
        }
    }
    struct Factory(Arc<Driver>, AtomicUsize);
    #[async_trait]
    impl OwnerComputerDriverFactory for Factory {
        async fn acquire(&self) -> Result<Option<Arc<dyn ScopedComputerProvider>>, DomainError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(self
                .0
                .owner_scope_active()
                .then(|| self.0.clone() as Arc<dyn ScopedComputerProvider>))
        }
    }
    #[tokio::test]
    async fn selected_window_bypasses_dialog_not_scope_or_capability(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let audit = Arc::new(InMemoryAuditSink::new());
        let authority = LocalSessionAuthority::new(Arc::new(SystemClock), audit.clone());
        let session = SessionId::new();
        let peer = DeviceId::new();
        let grant = authority.approve_connected_session(
            session,
            peer,
            [1; 32],
            [Capability::Computer].into_iter().collect(),
        )?;
        let driver = Arc::new(Driver {
            active: AtomicBool::new(true),
            calls: AtomicUsize::new(0),
        });
        let factory = Arc::new(Factory(driver.clone(), AtomicUsize::new(0)));
        let (stop, mut revoke) = watch::channel(false);
        let mut scoped = SessionComputer::new(None, audit.clone(), session, peer)
            .with_owner_factory(Some(factory.clone()));
        scoped
            .perform(
                RequestId::new(),
                ComputerOperation::Inspect,
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true,
            )
            .await?;
        assert!(scoped
            .perform(
                RequestId::new(),
                ComputerOperation::Press {
                    control_id: RequestId::new()
                },
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        driver.active.store(false, Ordering::SeqCst);
        assert!(scoped
            .perform(
                RequestId::new(),
                ComputerOperation::Inspect,
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst), 1);
        let before = factory.1.load(Ordering::SeqCst);
        let mut ungranted = SessionComputer::new(None, audit, SessionId::new(), peer)
            .with_owner_factory(Some(factory.clone()));
        assert!(ungranted
            .perform(
                RequestId::new(),
                ComputerOperation::Inspect,
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        assert_eq!(factory.1.load(Ordering::SeqCst), before);
        stop.send_replace(true);
        assert!(scoped
            .perform(
                RequestId::new(),
                ComputerOperation::Inspect,
                &Deny,
                &authority,
                grant.expires_at,
                &mut revoke,
                || true
            )
            .await
            .is_err());
        assert_eq!(driver.calls.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
