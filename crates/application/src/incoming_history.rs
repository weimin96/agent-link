//! Owner-local operation receipts are scoped to the actual authenticated host
//! service future. Do not observe controller replies or infer work from requests.
//! Record at the typed reply boundary, after local work, without copying payloads.
use super::*;
use agentlink_domain::{TaskState, TerminalState};
use agentlink_identity::{IncomingAction as Action, IncomingDetail, IncomingOperation, IncomingOutcome as Outcome};
use agentlink_protocol::{
    BrowserOperation, ChangeStatusState, ComputerOperation, NetworkReviewAction,
};
use std::{cell::RefCell, future::Future};

struct Context {
    sink: Arc<dyn AuditSink>,
    session: SessionId,
    host_connection_id: SessionId,
    peer: DeviceId,
    name: String,
    current: Option<(RequestId, Action)>,
    detail: IncomingDetail,
}
tokio::task_local! { static HISTORY: RefCell<Context>; }

pub(super) async fn scope<T>(
    sink: Arc<dyn AuditSink>,
    session: SessionId,
    peer: DeviceId,
    name: String,
    service: impl Future<Output = T>,
) -> T {
    HISTORY
        .scope(
            RefCell::new(Context {
                sink,
                session,
                host_connection_id: SessionId::new(),
                peer,
                name,
                current: None,
                detail: IncomingDetail::default(),
            }),
            service,
        )
        .await
}

fn action(body: &MessageBody) -> Option<Action> {
    Some(match body {
        MessageBody::InfoRequest(info)
            if info.diagnostics.is_some()
                || info.retain_environment_baseline
                || info.workflow.is_some() =>
        {
            Action::Diagnostics
        }
        MessageBody::FileListRequest(list) if list.cursor.is_none() => Action::FileList,
        MessageBody::FilePullRequest(_) | MessageBody::FilePullRead(_) => Action::FileSend,
        MessageBody::TransferCommit(_) => Action::FileReceive,
        MessageBody::TaskSubmit(_) => Action::TaskStart,
        MessageBody::TaskCancel(_) => Action::TaskCancel,
        MessageBody::TerminalOpen(_) => Action::TerminalOpen,
        MessageBody::TerminalInput(_) | MessageBody::TerminalInputEnd(_) => Action::TerminalInput,
        MessageBody::TerminalClose(_) => Action::TerminalClose,
        MessageBody::NetworkOpen(_) => Action::NetworkForward,
        MessageBody::NetworkReview(review)
            if matches!(review.operation, NetworkReviewAction::Activate) =>
        {
            Action::NetworkForward
        }
        MessageBody::BrowserNavigate(_)
        | MessageBody::BrowserRead(_)
        | MessageBody::BrowserFormCheck(_)
        | MessageBody::BrowserOperate(BrowserOperation::Inspect {}) => Action::BrowserRead,
        MessageBody::BrowserOperate(_) => Action::BrowserOperate,
        MessageBody::ComputerOperate(ComputerOperation::Inspect | ComputerOperation::Snapshot) => {
            Action::ComputerObserve
        }
        MessageBody::ComputerOperate(_) => Action::ComputerOperate,
        MessageBody::WorkspaceRequest(workspace)
            if workspace.offset == 0 && workspace.scan_from.is_none() =>
        {
            Action::ProjectRead
        }
        MessageBody::ChangePropose(_) | MessageBody::ChangeRecover(_) => Action::ChangePrepare,
        MessageBody::ChangeApply(_) => Action::ChangeApply,
        MessageBody::ChangeRestore(_) => Action::ChangeRestore,
        MessageBody::ChangeDiscard(_) => Action::ChangeDiscard,
        MessageBody::ChangeValidate(_) => Action::ChangeValidate,
        _ => return None,
    })
}

// Keep only a short relative object name, never absolute paths, content or credentials.
fn object_name(path: &str) -> Option<String> {
    if path == "." || path.is_empty() { return Some(".".into()); }
    if path.starts_with(['/', '\\']) || path.contains(':') || path.chars().any(char::is_control) { return None; }
    let name = path.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name == ".." || name == "." || name.chars().count() > 160 { return None; }
    Some(name.to_owned())
}
/// Only the exact already committed transfer may populate this receipt.
pub(super) fn committed_file(session: SessionId, request: RequestId, path: &str, bytes: u64) {
    let _ = HISTORY.try_with(|history| {
        let mut h = history.borrow_mut();
        if h.session == session && h.current == Some((request, Action::FileReceive)) {
            h.detail = IncomingDetail { object_name: object_name(path), bytes: Some(bytes), page_entries: None };
        }
    });
}
pub(super) fn begin(msg: &InnerMessage) {
    let _ = HISTORY.try_with(|history| {
        let mut history = history.borrow_mut();
        history.detail = IncomingDetail::default();
        history.current = if msg.session_id == history.session {
            if let MessageBody::FileListRequest(list) = &msg.body { history.detail.object_name = object_name(&list.path); }
            action(&msg.body).map(|a| (msg.request_id, a))
        } else {
            None
        };
    });
}

fn task_outcome(state: TaskState) -> Outcome {
    match state {
        TaskState::Succeeded => Outcome::Confirmed,
        TaskState::Failed => Outcome::Failed,
        TaskState::Denied => Outcome::Rejected,
        TaskState::Accepted | TaskState::Running | TaskState::Cancelling => Outcome::Accepted,
        TaskState::Cancelled => Outcome::Cancelled,
        _ => Outcome::Unconfirmed,
    }
}

fn outcome(action: Action, body: &MessageBody) -> Option<Outcome> {
    Some(match (action, body) {
        (_, MessageBody::Error(error)) if error.target_paused == Some(true) => Outcome::Rejected,
        (_, MessageBody::Error(error)) if error.code == ErrorCode::RemoteExecutionFailed => {
            Outcome::Failed
        }
        // A permission/timeout failure may follow a local side effect; do not
        // claim "not executed" without a typed pre-admission denial.
        (_, MessageBody::Error(_)) => Outcome::Unconfirmed,
        (Action::Diagnostics, MessageBody::InfoResponse(info))
            if info.environment.is_some()
                || info.baseline_approval.is_some()
                || info.workflow_review.is_some() =>
        {
            Outcome::Confirmed
        }
        (Action::FileList, MessageBody::FileListResponse(_))
        | (Action::FileReceive, MessageBody::TransferCommitAck(_))
        | (Action::ProjectRead, MessageBody::WorkspacePage(_))
        | (Action::BrowserRead, MessageBody::BrowserReadExcerpt(_)) => Outcome::Confirmed,
        (Action::BrowserRead, MessageBody::BrowserNavigated(reply))
            if reply.isolated_page_observed =>
        {
            Outcome::Confirmed
        }
        (Action::BrowserRead, MessageBody::BrowserFormChecked(reply))
            if reply.controls_observed || reply.fill_confirmed || reply.click_result_observed =>
        {
            Outcome::Confirmed
        }
        // Only once at local EOF, not every frame or resumed chunk.
        (Action::FileSend, MessageBody::FilePullResponse(frame)) if frame.eof => Outcome::Confirmed,
        (Action::TaskStart | Action::ChangeValidate, MessageBody::TaskAccepted(reply)) => {
            task_outcome(reply.state)
        }
        (Action::TaskCancel, MessageBody::TaskStatus(reply))
            if reply.state == TaskState::Cancelled =>
        {
            Outcome::Confirmed
        }
        (Action::TaskCancel, MessageBody::TaskStatus(_)) => Outcome::Accepted,
        (Action::TerminalOpen, MessageBody::TerminalOpened(reply))
            if reply.state == TerminalState::Running =>
        {
            Outcome::Confirmed
        }
        (Action::TerminalInput, MessageBody::TerminalInputAck(reply))
            if reply.accepted_bytes > 0 =>
        {
            Outcome::Dispatched
        }
        (Action::TerminalClose, MessageBody::TerminalClosed(reply))
            if reply.state == TerminalState::Closed =>
        {
            Outcome::Confirmed
        }
        (Action::TerminalClose, MessageBody::TerminalClosed(_)) => Outcome::Unconfirmed,
        // Grant accepted, not proof of a connected data channel.
        (Action::NetworkForward, MessageBody::NetworkOpened(_)) => Outcome::Accepted,
        (Action::BrowserRead | Action::BrowserOperate, MessageBody::BrowserObserved(reply))
            if reply.performed || reply.resources_closed =>
        {
            Outcome::Confirmed
        }
        (
            Action::ComputerObserve | Action::ComputerOperate,
            MessageBody::ComputerObserved(reply),
        ) if reply.dispatched => Outcome::Dispatched,
        (
            Action::ComputerObserve | Action::ComputerOperate,
            MessageBody::ComputerObserved(reply),
        ) if reply.performed => Outcome::Confirmed,
        (Action::ChangePrepare, MessageBody::ChangeStatus(reply))
            if reply.state == ChangeStatusState::Prepared =>
        {
            Outcome::Confirmed
        }
        (Action::ChangeApply, MessageBody::ChangeStatus(reply))
            if reply.state == ChangeStatusState::Applied =>
        {
            Outcome::Confirmed
        }
        (Action::ChangeRestore, MessageBody::ChangeStatus(reply))
            if reply.state == ChangeStatusState::Restored =>
        {
            Outcome::Confirmed
        }
        (Action::ChangeDiscard, MessageBody::ChangeStatus(reply))
            if reply.state == ChangeStatusState::Discarded =>
        {
            Outcome::Confirmed
        }
        (
            Action::ChangePrepare
            | Action::ChangeApply
            | Action::ChangeRestore
            | Action::ChangeDiscard,
            MessageBody::ChangeStatus(_),
        ) => Outcome::Unconfirmed,
        _ => return None,
    })
}

/// A bounded owned observation handle for worker operations that complete
/// after the original target RPC has returned.
pub(super) struct CapturedReceipt {
    sink: Arc<dyn AuditSink>,
    receipt: IncomingOperation,
}
impl CapturedReceipt {
    pub(super) fn finish(mut self, outcome: Outcome) {
        self.receipt.event_id = MessageId::new().as_uuid();
        self.receipt.at = Utc::now();
        self.receipt.outcome = outcome;
        if self.sink.record_incoming_operation(self.receipt).is_err() {
            // Product history failure cannot change an already executed
            // operation's result or induce replay.
            eprintln!("target operation history append not confirmed");
        }
    }
    pub(super) fn finish_task(self, state: TaskState) {
        self.finish(task_outcome(state));
    }
}
fn captured(history: &Context, request: RequestId, action: Action) -> CapturedReceipt {
    CapturedReceipt {
        sink: history.sink.clone(),
        receipt: IncomingOperation {
            event_id: MessageId::new().as_uuid(),
            host_connection_id: history.host_connection_id,
            session_id: history.session,
            request_id: request,
            peer_device_id: history.peer,
            peer_name: history.name.clone(),
            action,
            outcome: Outcome::Unconfirmed,
            detail: None,
            at: Utc::now(),
        },
    }
}
pub(super) fn capture(
    session: SessionId,
    request: RequestId,
    expected: Action,
) -> Option<CapturedReceipt> {
    HISTORY
        .try_with(|history| {
            let history = history.borrow();
            if history.session == session && history.current == Some((request, expected)) {
                Some(captured(&history, request, expected))
            } else {
                None
            }
        })
        .ok()
        .flatten()
}
/// Observe only the reply for the current admitted, authenticated request.
/// A relay send failure does not undo the target-local observation. The UI
/// deliberately does not claim the peer received the result.
pub(super) fn reply(msg: &InnerMessage) {
    let _ = HISTORY.try_with(|history| {
        let mut history = history.borrow_mut();
        let Some((request, action)) = history.current else {
            return;
        };
        if history.session != msg.session_id || request != msg.request_id {
            return;
        }
        let Some(outcome) = outcome(action, &msg.body) else {
            return;
        };
        let mut receipt = captured(&history, request, action);
        // Release details only after an exact typed successful local reply.
        if matches!(outcome, Outcome::Confirmed | Outcome::Dispatched) {
            let detail = match &msg.body {
                MessageBody::FileListResponse(list) => IncomingDetail { page_entries: u32::try_from(list.entries.len()).ok(), ..history.detail.clone() },
                MessageBody::FilePullResponse(frame) if frame.eof => IncomingDetail { object_name: object_name(&frame.path), bytes: Some(frame.total_size), page_entries: None },
                MessageBody::TransferCommitAck(_) => history.detail.clone(),
                MessageBody::TerminalInputAck(ack) => IncomingDetail { bytes: Some(u64::from(ack.accepted_bytes)), ..Default::default() },
                _ => IncomingDetail::default(),
            };
            if detail != IncomingDetail::default() { receipt.receipt.detail = Some(detail); }
        }
        history.current = None;
        history.detail = IncomingDetail::default();
        receipt.finish(outcome);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Sink(std::sync::Mutex<Vec<IncomingOperation>>);
    impl AuditSink for Sink {
        fn record(&self, _: AuditEvent) -> Result<(), DomainError> {
            Ok(())
        }
        fn record_incoming_operation(&self, receipt: IncomingOperation) -> Result<(), DomainError> {
            self.0
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "fixture history lock"))?
                .push(receipt);
            Ok(())
        }
    }
    fn frame(session: SessionId, request: RequestId, body: MessageBody) -> InnerMessage {
        InnerMessage {
            session_id: session,
            request_id: request,
            seq: 1,
            deadline: Utc::now() + Duration::seconds(30),
            body,
        }
    }
    #[tokio::test]
    async fn typed_host_receipt_only_exact_session_request_and_once(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sink = Arc::new(Sink::default());
        let session = SessionId::new();
        let request = RequestId::new();
        let peer = DeviceId::new();
        let submit = frame(
            session,
            request,
            MessageBody::TaskSubmit(TaskSubmitBody {
                action_name: "fixture-private-action".into(),
                args: vec!["fixture-secret".into()],
                request_digest_sha256: "ignored".into(),
                workflow: None,
            }),
        );
        let accepted = frame(
            session,
            request,
            MessageBody::TaskAccepted(TaskAcceptedBody {
                task_id: agentlink_domain::TaskId::new(),
                state: TaskState::Accepted,
            }),
        );
        reply(&accepted); // controller/unscoped path
        scope(sink.clone(), session, peer, "fixture peer".into(), async {
            begin(&submit);
            reply(&InnerMessage {
                request_id: RequestId::new(),
                ..accepted.clone()
            });
            reply(&InnerMessage {
                session_id: SessionId::new(),
                ..accepted.clone()
            });
            assert!(sink.0.lock().is_ok_and(|rows| rows.is_empty()));
            reply(&accepted);
            reply(&accepted);
            begin(&frame(
                session,
                request,
                MessageBody::SessionPresence(RequestId::new()),
            ));
            reply(&accepted);
        })
        .await;
        let rows = sink.0.lock().map_err(|_| "fixture history lock")?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].peer_device_id, peer);
        assert_eq!(rows[0].request_id, request);
        assert_eq!(rows[0].outcome, Outcome::Accepted);
        let encoded = serde_json::to_string(&rows[0])?;
        assert!(!encoded.contains("fixture-secret"));
        assert!(!encoded.contains("fixture-private-action"));
        Ok(())
    }
    #[tokio::test]
    async fn confirmed_file_details_are_bounded_and_terminal_text_is_never_retained() -> Result<(), Box<dyn std::error::Error>> {
        let sink = Arc::new(Sink::default());
        let session = SessionId::new();
        let req = RequestId::new();
        scope(sink.clone(), session, DeviceId::new(), "peer".into(), async {
            let list = frame(session, req, MessageBody::FileListRequest(agentlink_protocol::FileListRequestBody {root_id:"PROJECT".into(),path:"docs/reports".into(),limit:None,cursor:None}));
            begin(&list);
            reply(&frame(session, req, MessageBody::FileListResponse(agentlink_protocol::FileListResponseBody {entries:vec![],next_cursor:None,has_more:false,partial:false})));
            let commit = frame(session, req, MessageBody::TransferCommit(agentlink_protocol::TransferCommitBody {transfer_id:RequestId::new(),sha256:"secret-digest".into()}));
            begin(&commit);
            committed_file(session, req, "docs/example.txt", 2048);
            reply(&frame(session, req, MessageBody::TransferCommitAck(agentlink_protocol::TransferCommitAckBody{transfer_id:RequestId::new(),sha256:"secret-digest".into()})));
            begin(&list);
            reply(&frame(session,req,MessageBody::Error(ErrorBody{target_paused:Some(true),code:ErrorCode::PermissionDenied,retryable:false,request_id:req,message:"private path".into()})));
        }).await;
        let rows = sink.0.lock().map_err(|_| "fixture history lock")?;
        assert_eq!(rows[0].detail.as_ref().and_then(|d|d.object_name.as_deref()),Some("reports"));
        assert_eq!(rows[1].detail.as_ref().and_then(|d|d.object_name.as_deref()),Some("example.txt"));
        assert_eq!(rows[1].detail.as_ref().and_then(|d|d.bytes),Some(2048));
        assert!(rows[2].detail.is_none());
        assert!(!serde_json::to_string(&*rows)?.contains("secret-digest"));
        assert!(object_name("/home/private/example").is_none());
        assert!(object_name("fake\nname").is_none());
        Ok(())
    }
    #[test]
    fn explicit_rejection_is_not_a_confirmed_operation_and_generic_failure_is_unknown() {
        let error = |paused| {
            MessageBody::Error(ErrorBody {
                target_paused: paused,
                code: ErrorCode::PermissionDenied,
                retryable: false,
                request_id: RequestId::new(),
                message: "private diagnostic".into(),
            })
        };
        assert_eq!(
            outcome(Action::FileList, &error(Some(true))),
            Some(Outcome::Rejected)
        );
        assert_eq!(
            outcome(Action::FileList, &error(None)),
            Some(Outcome::Unconfirmed)
        );
        assert_eq!(
            outcome(
                Action::FileList,
                &MessageBody::SessionPresence(RequestId::new())
            ),
            None
        );
    }
}
