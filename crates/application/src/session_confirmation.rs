//! A locally approved grant is not a connected session until the authenticated
//! controller proves it received the decision. The existing Noise channel
//! binds both messages to the exact peer and route; no unauthenticated relay
//! receipt or display name can activate either endpoint.
use super::*;

pub const CONNECTION_SETUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(360);
pub(super) const OWNER_APPROVAL_SECONDS: i64 = 120;
pub(super) const DECISION_DELIVERY_GRACE_SECONDS: i64 = 15;
const CONFIRM_SECONDS: u64 = 15;
const LEGACY_USE_SECONDS: u64 = 45;

fn timeout_error() -> DomainError {
    DomainError::new(ErrorCode::Timeout, "peer grant confirmation timed out")
}
fn mismatch() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "session confirmation mismatch",
    )
}

pub(super) async fn controller_confirm(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route: RouteId,
    session: SessionId,
    challenge: RequestId,
    next_seq: &mut u64,
) -> Result<(), DomainError> {
    let message = InnerMessage {
        session_id: session,
        request_id: RequestId::new(),
        seq: *next_seq,
        deadline: Utc::now() + Duration::seconds(CONFIRM_SECONDS as i64),
        body: MessageBody::SessionConfirm(challenge),
    };
    *next_seq += 1;
    let result = tokio::time::timeout(std::time::Duration::from_secs(CONFIRM_SECONDS), async {
        send_encrypted(transport, noise, route, &message).await?;
        let response = recv_encrypted(transport, noise).await?;
        if response.session_id != session
            || response.request_id != message.request_id
            || response.body != MessageBody::SessionConfirmed(challenge)
        {
            return Err(mismatch());
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(timeout_error()));
    if result.is_err() {
        let _ = transport.close().await;
    }
    result
}

/// Old controllers do not understand the new messages. Do not publish an
/// approval merely because it was queued: wait briefly for an authenticated
/// same-session operation or the original presence challenge. Preserve that
/// first message for the ordinary, authorized host dispatcher.
fn legacy_use(body: &MessageBody, presence: Option<RequestId>) -> bool {
    match body {
        MessageBody::SessionPresence(proof) => presence == Some(*proof),
        MessageBody::InfoRequest(_)
        | MessageBody::ActionListRequest(_)
        | MessageBody::TaskSubmit(_)
        | MessageBody::TaskHistoryRequest(_)
        | MessageBody::TaskHistoryByRequest(_)
        | MessageBody::FileListRequest(_)
        | MessageBody::FilePullOpen(_)
        | MessageBody::FilePullRequest(_)
        | MessageBody::TransferOffer(_)
        | MessageBody::TransferResumableOffer(_)
        | MessageBody::TransferResume(_)
        | MessageBody::WorkspaceRequest(_)
        | MessageBody::ChangeContextRequest(_)
        | MessageBody::ChangePropose(_)
        | MessageBody::ChangeRecover(_)
        | MessageBody::BrowserNavigate(_)
        | MessageBody::BrowserRead(_)
        | MessageBody::BrowserFormCheck(_)
        | MessageBody::BrowserOperate(_)
        | MessageBody::ComputerOperate(_)
        | MessageBody::TerminalOpen(_)
        | MessageBody::NetworkOpen(_)
        | MessageBody::NetworkReview(_) => true,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn host_confirm(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route: RouteId,
    session: SessionId,
    challenge: Option<RequestId>,
    legacy_presence: Option<RequestId>,
    expires_at: chrono::DateTime<Utc>,
    seq: &mut u64,
    revoke: &mut watch::Receiver<bool>,
) -> Result<Option<InnerMessage>, DomainError> {
    let window = std::time::Duration::from_secs(if challenge.is_some() {
        CONFIRM_SECONDS
    } else {
        LEGACY_USE_SECONDS
    })
    .min((expires_at - Utc::now()).to_std().unwrap_or_default());
    let deadline = tokio::time::Instant::now() + window;
    let result = tokio::time::timeout_at(deadline, async {
        let received = recv_encrypted_cancellable(transport, noise, revoke).await?
            .ok_or_else(||DomainError::new(ErrorCode::SessionRevoked,"peer confirmation cancelled"))?;
        if *revoke.borrow()||revoke.has_changed().is_err()||Utc::now()>=expires_at ||
           transport.loss_signal().is_some_and(|loss|*loss.borrow()||loss.has_changed().is_err()){
            return Err(DomainError::new(ErrorCode::SessionRevoked,"grant no longer live"));
        }
        if received.session_id!=session{return Err(mismatch());}
        if matches!(&received.body,MessageBody::SessionRevoke(_)){
            return Err(DomainError::new(ErrorCode::SessionRevoked,"controller cancelled before confirmation"));
        }
        if let Some(expected)=challenge {
            if received.body!=MessageBody::SessionConfirm(expected){return Err(mismatch());}
            *seq+=1;
            let ack=InnerMessage{session_id:session,request_id:received.request_id,seq:*seq,
                deadline:received.deadline.min(expires_at),body:MessageBody::SessionConfirmed(expected)};
            tokio::select! {
                biased;
                _=wait_for_revoke(revoke)=>Err(DomainError::new(ErrorCode::SessionRevoked,"grant confirmation cancelled")),
                result=send_encrypted(transport,noise,route,&ack)=>result.map(|_|None),
            }
        }else if legacy_use(&received.body,legacy_presence){
            Ok(Some(received))
        }else{
            Err(mismatch())
        }
    }).await.unwrap_or_else(|_|Err(timeout_error()));
    if result.is_err() {
        let _ = transport.close().await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_proof_requires_exact_challenge_and_does_not_admit_a_revoke() {
        let proof = RequestId::new();
        assert!(legacy_use(
            &MessageBody::SessionPresence(proof),
            Some(proof)
        ));
        assert!(!legacy_use(
            &MessageBody::SessionPresence(RequestId::new()),
            Some(proof)
        ));
        assert!(!legacy_use(&MessageBody::SessionPresence(proof), None));
        assert!(!legacy_use(
            &MessageBody::SessionRevoke(SessionRevokeBody {
                reason: "stop".into()
            }),
            Some(proof)
        ));
        assert!(!legacy_use(
            &MessageBody::SessionConfirmed(proof),
            Some(proof)
        ));
    }
}
