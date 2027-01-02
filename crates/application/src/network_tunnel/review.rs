//! One owner review per authenticated session. A ticket is not a grant: only
//! the still-current, exact pinned scope can be consumed, once, at activation.
use super::{approve_scope, checked_scope, scope::ApprovedScope, *};
use crate::{ApprovalPrompt, ControllerSession, HostOperationGate, PendingReceipt};
use agentlink_protocol::{
    InnerMessage, MessageBody, NetworkOpenBody, NetworkReviewAction as Action,
    NetworkReviewReceipt as Receipt, NetworkReviewRequest, NetworkReviewState as State,
};
use chrono::{Duration as ChronoDuration, Utc};
use std::{future::Future, pin::Pin, time::Duration};
use tokio::time::Instant;

pub(super) type Gate = Option<(HostOperationGate, u64)>;
const REVIEW_TIME: Duration = Duration::from_secs(90);
type Decision<'a> = Pin<Box<dyn Future<Output = Result<ApprovedScope, DomainError>> + Send + 'a>>;

struct Entry<'a> {
    ticket: u64,
    request: NetworkOpenBody,
    gate: Gate,
    until: Instant,
    state: State,
    decision: Option<Decision<'a>>,
    approved: Option<ApprovedScope>,
}
impl Entry<'_> {
    fn finish(&mut self, state: State) {
        self.state = state;
        self.decision = None;
        self.approved = None;
    }
    fn check(&mut self) {
        if !matches!(self.state, State::Pending | State::Approved) {
            return;
        }
        if self
            .gate
            .as_ref()
            .is_some_and(|(gate, t)| !gate.still_admitted(*t))
        {
            self.finish(State::Withdrawn);
        } else if Instant::now() >= self.until {
            self.finish(State::Expired);
        }
    }
    fn receipt(&self) -> Receipt {
        Receipt {
            ticket: self.ticket,
            state: self.state,
        }
    }
}
#[derive(Default)]
pub(crate) struct HostReviews<'a>(Option<Entry<'a>>);
pub(crate) enum ReviewResult {
    Receipt(Receipt),
    Activate(NetworkOpenBody, ApprovedScope, Gate),
}

fn conflict(message: &str) -> DomainError {
    DomainError::new(ErrorCode::RequestConflict, message)
}
impl<'a> HostReviews<'a> {
    pub(crate) fn waiting(&mut self) -> bool {
        self.0.as_mut().is_some_and(|e| {
            e.check();
            e.state == State::Pending
        })
    }
    /// This future is polled alongside normal wire input, NOT in the ordered
    /// request handler. The pinned approval is preserved if input wins select.
    pub(crate) async fn drive(&mut self) {
        let Some(e) = self.0.as_mut() else {
            return std::future::pending().await;
        };
        let Some(decision) = e.decision.as_mut() else {
            return std::future::pending().await;
        };
        let result = tokio::select! {
            r=decision=>Some(r),
            _=tokio::time::sleep_until(e.until)=>None,
        };
        e.check();
        if e.state != State::Pending {
            return;
        }
        match result {
            Some(Ok(scope)) => {
                e.approved = Some(scope);
                e.decision = None;
                e.state = State::Approved;
            }
            Some(Err(_)) => e.finish(State::Denied),
            None => e.finish(State::Expired),
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn receive(
        &mut self,
        wire: NetworkReviewRequest,
        sequence: u64,
        session: SessionId,
        peer: DeviceId,
        prompt: &'a dyn ApprovalPrompt,
        gate: Gate,
        capacity: bool,
    ) -> Result<ReviewResult, DomainError> {
        if let Some(old) = &mut self.0 {
            old.check();
        }
        let id = wire.ticket;
        if let Action::Submit { request } = wire.operation {
            if let Some(old) = &self.0 {
                if id == old.ticket && request == old.request {
                    return Ok(ReviewResult::Receipt(old.receipt()));
                }
                if id <= old.ticket || matches!(old.state, State::Pending | State::Approved) {
                    return Err(conflict("another or stale network review"));
                }
            }
            if id == 0 || id != sequence || !capacity {
                return Err(conflict("network review unavailable"));
            }
            let scope = checked_scope(&request)?;
            let exact = request.clone();
            self.0 = Some(Entry {
                ticket: id,
                request,
                gate,
                until: Instant::now() + REVIEW_TIME,
                state: State::Pending,
                approved: None,
                decision: Some(Box::pin(async move {
                    approve_scope(&exact, &scope, session, peer, true, prompt).await
                })),
            });
            return Ok(ReviewResult::Receipt(Receipt {
                ticket: id,
                state: State::Pending,
            }));
        }
        let entry = self
            .0
            .as_mut()
            .filter(|e| e.ticket == id)
            .ok_or_else(|| conflict("unknown network review"))?;
        match wire.operation {
            Action::Status => (),
            Action::Withdraw => {
                if matches!(entry.state, State::Pending | State::Approved) {
                    entry.finish(State::Withdrawn);
                }
            }
            Action::Activate => {
                if entry.state != State::Approved || !capacity {
                    return Err(conflict("network review cannot be activated"));
                }
                let approved = entry.approved.take().ok_or_else(unauthorized)?;
                entry.finish(State::Consumed);
                return Ok(ReviewResult::Activate(
                    entry.request.clone(),
                    approved,
                    entry.gate.clone(),
                ));
            }
            Action::Submit { .. } => return Err(invalid("invalid network review operation")),
        }
        Ok(ReviewResult::Receipt(entry.receipt()))
    }
}

/// Permit only commands known not to start a second local approval while the
/// first one is on screen. Ordinary authorization and per-task scopes still apply.
pub(crate) fn permitted_during_review(body: &MessageBody) -> bool {
    matches!(
        body,
        MessageBody::NetworkReview(_)
            | MessageBody::SessionRevoke(_)
            | MessageBody::SessionPresence(_)
            | MessageBody::TaskStatusRequest(_)
            | MessageBody::TaskLogsRequest(_)
            | MessageBody::TaskCancel(_)
            | MessageBody::FileListRequest(_)
            | MessageBody::ActionListRequest(_)
            | MessageBody::FilePullRead(_)
            | MessageBody::TransferChunk(_)
            | MessageBody::TransferCommit(_)
            | MessageBody::TransferSuspend(_)
            | MessageBody::TransferAbort(_)
            | MessageBody::TerminalRead(_)
            | MessageBody::TerminalClose(_)
            | MessageBody::BrowserOperate(agentlink_protocol::BrowserOperation::Close {})
            | MessageBody::ChangeStatusRequest(_)
    ) || matches!(body,MessageBody::FilePullRequest(r) if r.offset > 0)
        || matches!(body,MessageBody::InfoRequest(r) if r.diagnostics.is_none() && r.workflow.is_none() && !r.retain_environment_baseline)
}

pub(super) struct ReviewLease {
    session: std::sync::Weak<crate::ControllerConnection>,
    pub ticket: u64,
    armed: bool,
}
impl ReviewLease {
    pub fn consume(&mut self) {
        self.armed = false;
    }
}
impl Drop for ReviewLease {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let (Some(inner), Ok(runtime)) = (
            self.session.upgrade(),
            tokio::runtime::Handle::try_current(),
        ) {
            let session = ControllerSession { inner };
            let ticket = self.ticket;
            if !session.is_closed() {
                runtime.spawn(async move {
                    // Best effort only. Unknown receipt still closes that control
                    // session; target always expires uncollected grants itself.
                    let _ = session.review_rpc(Some(ticket), Action::Withdraw).await;
                });
            }
        }
    }
}
impl ControllerSession {
    async fn review_rpc(
        &self,
        ticket: Option<u64>,
        operation: Action,
    ) -> Result<Receipt, DomainError> {
        let _permit = self.begin_rpc().await?;
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let ticket = ticket.unwrap_or(seq);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + ChronoDuration::seconds(10),
            body: MessageBody::NetworkReview(NetworkReviewRequest { ticket, operation }),
        };
        let mut pending = PendingReceipt::new(&self.closing);
        self.send_request(&msg, &mut pending).await?;
        let response = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match response.body {
            MessageBody::NetworkReviewReceipt(r) if r.ticket == ticket => {
                pending.confirm();
                Ok(r)
            }
            MessageBody::Error(e) => {
                pending.confirm();
                Err(DomainError::new(e.code, e.message))
            }
            _ => Err(invalid("uncorrelated network review receipt")),
        }
    }
    pub(super) async fn request_network_review(
        &self,
        request: &NetworkOpenBody,
    ) -> Result<ReviewLease, DomainError> {
        let mut r = self
            .review_rpc(
                None,
                Action::Submit {
                    request: request.clone(),
                },
            )
            .await?;
        let mut lease = ReviewLease {
            session: Arc::downgrade(&self.inner),
            ticket: r.ticket,
            armed: true,
        };
        let until = Instant::now() + REVIEW_TIME;
        let mut delay = Duration::from_millis(100);
        loop {
            match r.state {
                State::Approved => return Ok(lease),
                State::Denied | State::Withdrawn => {
                    lease.consume();
                    return Err(unauthorized());
                }
                State::Expired => {
                    lease.consume();
                    return Err(DomainError::new(
                        ErrorCode::Timeout,
                        "network approval expired",
                    ));
                }
                State::Consumed => {
                    lease.consume();
                    return Err(conflict("network approval already consumed"));
                }
                State::Pending => (),
            }
            if self.is_closed() {
                return Err(unauthorized());
            }
            if Instant::now() >= until {
                return Err(DomainError::new(
                    ErrorCode::Timeout,
                    "network approval timed out",
                ));
            }
            tokio::time::sleep(delay).await; // no RPC permit held while the owner decides
            delay = (delay * 2).min(Duration::from_secs(2));
            r = self.review_rpc(Some(lease.ticket), Action::Status).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OwnerDecision, PendingApproval};
    struct Owner(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl ApprovalPrompt for Owner {
        async fn prompt_owner(&self, _: &PendingApproval) -> OwnerDecision {
            OwnerDecision::Deny {
                reason: "fixture".into(),
            }
        }
        async fn approve_network(&self, _: &PendingNetworkApproval) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst);
            true
        }
    }
    fn request(port: u16) -> NetworkOpenBody {
        NetworkOpenBody {
            mode: NetworkMode::Tcp,
            targets: vec![NetworkRule {
                host: "127.0.0.1".into(),
                port,
            }],
            allow_lan: false,
            allow_public: false,
        }
    }
    struct Case<'a> {
        host: HostReviews<'a>,
        owner: &'a Owner,
        session: SessionId,
        peer: DeviceId,
        gate: HostOperationGate,
    }
    impl<'a> Case<'a> {
        fn new(owner: &'a Owner) -> Self {
            Self {
                host: HostReviews::default(),
                owner,
                session: SessionId::new(),
                peer: DeviceId::new(),
                gate: HostOperationGate::default(),
            }
        }
        fn act(&mut self, id: u64, op: Action) -> Result<ReviewResult, DomainError> {
            self.host.receive(
                NetworkReviewRequest {
                    ticket: id,
                    operation: op,
                },
                id,
                self.session,
                self.peer,
                self.owner,
                self.gate.admit().map(|t| (self.gate.clone(), t)),
                true,
            )
        }
        fn state(&mut self, id: u64, op: Action) -> Result<State, DomainError> {
            match self.act(id, op)? {
                ReviewResult::Receipt(r) => Ok(r.state),
                _ => Err(invalid("unexpected activation")),
            }
        }
    }
    #[tokio::test]
    async fn subnet_review_cannot_be_broadened_after_submission() -> Result<(), Box<dyn std::error::Error>> {
        let owner=Owner(Default::default());let mut case=Case::new(&owner);
        let request=NetworkOpenBody{mode:NetworkMode::Socks5,targets:vec![NetworkRule{host:"192.168.1.0/24".into(),port:443}],allow_lan:false,allow_public:false};
        assert_eq!(case.state(10,Action::Submit{request:request.clone()})?,State::Pending);
        let mut broadened=request.clone();broadened.targets[0].port=80;
        assert!(case.act(10,Action::Submit{request:broadened}).is_err());
        assert!(case.act(10,Action::Activate).is_err());
        case.host.drive().await;
        assert_eq!(owner.0.load(Ordering::SeqCst),1);
        match case.act(10,Action::Activate)?{
            ReviewResult::Activate(exact,scope,_)=>{
                assert_eq!(exact,request);
                let allowed=super::super::scope::Destination::new("192.168.1.23",443)?;
                assert_eq!(scope.resolve_allowed(&allowed).await?,vec!["192.168.1.23:443".parse::<std::net::SocketAddr>()?]);
                assert!(scope.resolve_allowed(&super::super::scope::Destination::new("192.168.1.23",80)?).await.is_err());
            },
            _=>return Err(invalid("missing subnet approval").into()),
        }
        Ok(())
    }
    #[tokio::test]
    async fn duplicate_submit_and_activation_do_not_repeat_approval_or_grant(
    ) -> Result<(), DomainError> {
        let owner = Owner(Default::default());
        let mut case = Case::new(&owner);
        let submit = Action::Submit {
            request: request(8080),
        };
        assert_eq!(case.state(10, submit.clone())?, State::Pending);
        assert_eq!(case.state(10, submit.clone())?, State::Pending);
        assert!(case
            .act(
                10,
                Action::Submit {
                    request: request(8081)
                }
            )
            .is_err());
        assert!(case.act(11, submit.clone()).is_err());
        assert!(case.act(10, Action::Activate).is_err());
        case.host.drive().await;
        assert_eq!(owner.0.load(Ordering::SeqCst), 1);
        assert_eq!(case.state(10, submit.clone())?, State::Approved);
        match case.act(10, Action::Activate)? {
            ReviewResult::Activate(exact, _, _) => assert_eq!(exact, request(8080)),
            _ => return Err(invalid("missing approved scope")),
        }
        assert_eq!(case.state(10, Action::Status)?, State::Consumed);
        assert!(case.act(10, Action::Activate).is_err());
        assert_eq!(case.state(11, submit.clone())?, State::Pending);
        assert!(case.act(10, submit).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn withdrawal_deadline_and_pause_resume_never_resurrect_approval(
    ) -> Result<(), DomainError> {
        let owner = Owner(Default::default());
        let mut case = Case::new(&owner);
        let submit = Action::Submit {
            request: request(8080),
        };
        assert_eq!(case.state(1, submit.clone())?, State::Pending);
        assert_eq!(case.state(1, Action::Withdraw)?, State::Withdrawn);
        assert_eq!(case.state(1, Action::Withdraw)?, State::Withdrawn);
        assert!(case.act(1, Action::Activate).is_err());
        assert_eq!(owner.0.load(Ordering::SeqCst), 0);
        assert_eq!(case.state(2, submit.clone())?, State::Pending);
        case.host.drive().await;
        case.gate.set_paused(true)?;
        case.gate.set_paused(false)?;
        assert_eq!(case.state(2, Action::Status)?, State::Withdrawn);
        assert!(case.act(2, Action::Activate).is_err());
        assert_eq!(case.state(3, submit.clone())?, State::Pending);
        case.host.drive().await;
        case.host.0.as_mut().ok_or_else(unauthorized)?.until = Instant::now();
        assert_eq!(case.state(3, Action::Status)?, State::Expired);
        assert!(case.act(3, Action::Activate).is_err());
        assert_eq!(case.state(4, submit)?, State::Pending);
        case.host.drive().await;
        assert_eq!(case.state(4, Action::Withdraw)?, State::Withdrawn);
        assert!(case.act(4, Action::Activate).is_err());
        Ok(())
    }
}
