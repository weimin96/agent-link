//! Actual target-side relay dispatch. Local approval is distinct for every
//! mutating operation, including validation and applying/reversing a patch.
use super::{
    review_digest, ChangeOperation, ChangePeer, ChangeWorkspaceManager, PendingChangeApproval,
};
use crate::{ApprovalPrompt, TaskOrchestrator};
use chrono::{DateTime, Utc};
use devbridge_domain::{Capability, DomainError, ErrorCode, RequestId, SessionId, TaskState};
use devbridge_identity::LocalSessionAuthority;
use devbridge_protocol::{ChangeValidationRequest, MessageBody};
use devbridge_runtime::ExecutionConfig;
use devbridge_storage::{compute_request_digest, RegistrationOutcome, TaskBinding, TaskRecord};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle};

fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "reviewed change denied, expired or revoked by target owner",
    )
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "reviewed change local operation unconfirmed",
    )
}
pub(crate) struct ChangeHost<'a> {
    pub manager: Arc<ChangeWorkspaceManager>,
    pub prompt: &'a dyn ApprovalPrompt,
    pub authority: Arc<LocalSessionAuthority>,
    pub peer: ChangePeer,
    pub session: SessionId,
    pub expires: DateTime<Utc>,
    pub admitted: &'a (dyn Fn() -> bool + Sync),
}
impl ChangeHost<'_> {
    fn ensure(&self, cap: Capability, revoke: &watch::Receiver<bool>) -> Result<(), DomainError> {
        if *revoke.borrow() || revoke.has_changed().is_err() || !(self.admitted)() {
            return Err(denied());
        }
        self.authority
            .authorize(self.session, self.peer.device, cap)
    }
    async fn approve(
        &self,
        request: &PendingChangeApproval,
        revoke: &mut watch::Receiver<bool>,
        cap: Capability,
    ) -> Result<(), DomainError> {
        self.ensure(cap, revoke)?;
        let approved = tokio::select! {
            biased;
            _=revoke.changed()=>false,
            result=tokio::time::timeout((self.expires-Utc::now()).to_std().unwrap_or_default().min(Duration::from_secs(90)),self.prompt.approve_reviewed_change(request))=>result.unwrap_or(false),
        };
        if !approved || self.ensure(cap, revoke).is_err() {
            let _ = self.manager.audit_approval(request, false);
            return Err(denied());
        }
        self.manager.audit_approval(request, true)?;
        self.ensure(cap, revoke)
    }
    fn authorization(
        &self,
        revoke: &watch::Receiver<bool>,
        cap: Capability,
    ) -> impl Fn() -> Result<(), DomainError> + Send + 'static {
        let authority = self.authority.clone();
        let revoke = revoke.clone();
        let peer = self.peer.device;
        let session = self.session;
        move || {
            if *revoke.borrow() || revoke.has_changed().is_err() {
                return Err(denied());
            }
            authority.authorize(session, peer, cap)
        }
    }
    pub async fn dispatch(
        &self,
        body: MessageBody,
        revoke: &mut watch::Receiver<bool>,
    ) -> Result<MessageBody, DomainError> {
        if let MessageBody::ChangeContextRequest(request) = body {
            self.ensure(Capability::FileRead, revoke)?;
            let manager = self.manager.clone();
            let input = request.clone();
            let context = tokio::task::spawn_blocking(move || manager.inspect_context(&input))
                .await
                .map_err(|_| unavailable())??;
            let pending = super::PendingChangeContext {
                peer: self.peer.device,
                session: self.session,
                context: context.clone(),
            };
            let approved = tokio::select! {
                biased;
                _=revoke.changed()=>false,
                result=tokio::time::timeout((self.expires-Utc::now()).to_std().unwrap_or_default().min(Duration::from_secs(90)),self.prompt.approve_change_context(&pending))=>result.unwrap_or(false),
            };
            if !approved || self.ensure(Capability::FileRead, revoke).is_err() {
                let _ = self.manager.audit_context(&pending, false);
                return Err(denied());
            }
            self.manager.audit_context(&pending, true)?;
            let manager = self.manager.clone();
            let current = tokio::task::spawn_blocking(move || manager.inspect_context(&request))
                .await
                .map_err(|_| unavailable())??;
            if current != context {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "committed context changed during approval",
                ));
            }
            self.ensure(Capability::FileRead, revoke)?;
            return Ok(MessageBody::ChangeContext(current));
        }
        self.ensure(Capability::FileWrite, revoke)?;
        let result = match body {
            MessageBody::ChangePropose(plan) => {
                let manager = self.manager.clone();
                let input = plan.clone();
                let review = tokio::task::spawn_blocking(move || manager.preview(&input))
                    .await
                    .map_err(|_| unavailable())??;
                let pending = PendingChangeApproval {
                    peer: self.peer.device,
                    session: self.session,
                    operation: ChangeOperation::Prepare,
                    review_sha256: review_digest(&review)?,
                    review: review.clone(),
                    validation: None,
                    workspace_path: self.manager.planned_workspace(review.change_id),
                };
                self.approve(&pending, revoke, Capability::FileWrite)
                    .await?;
                let manager = self.manager.clone();
                let peer = self.peer.clone();
                let authorize = self.authorization(revoke, Capability::FileWrite);
                tokio::task::spawn_blocking(move || {
                    manager.prepare(&peer, &plan, &review, authorize)
                })
                .await
                .map_err(|_| unavailable())??
            }
            MessageBody::ChangeRecover(reference) => {
                let (review_sha, review) = self.manager.recover_review(
                    &self.peer,
                    reference.change_id,
                    &reference.plan_sha256,
                )?;
                let pending = PendingChangeApproval {
                    peer: self.peer.device,
                    session: self.session,
                    operation: ChangeOperation::Recover,
                    review_sha256: review_sha.clone(),
                    workspace_path: self.manager.planned_workspace(review.change_id),
                    review,
                    validation: None,
                };
                self.approve(&pending, revoke, Capability::FileWrite)
                    .await?;
                self.manager
                    .status(&self.peer, reference.change_id, &review_sha)?
            }
            MessageBody::ChangeDiscard(reference) => {
                let review = self.manager.review(
                    &self.peer,
                    reference.change_id,
                    &reference.review_sha256,
                )?;
                let pending = PendingChangeApproval {
                    peer: self.peer.device,
                    session: self.session,
                    operation: ChangeOperation::Discard,
                    review_sha256: reference.review_sha256.clone(),
                    workspace_path: self.manager.planned_workspace(review.change_id),
                    review,
                    validation: None,
                };
                self.approve(&pending, revoke, Capability::FileWrite)
                    .await?;
                let manager = self.manager.clone();
                let peer = self.peer.clone();
                let authorize = self.authorization(revoke, Capability::FileWrite);
                tokio::task::spawn_blocking(move || {
                    manager.discard(
                        &peer,
                        reference.change_id,
                        &reference.review_sha256,
                        authorize,
                    )
                })
                .await
                .map_err(|_| unavailable())??
            }
            MessageBody::ChangeStatusRequest(reference) => {
                self.manager
                    .status(&self.peer, reference.change_id, &reference.review_sha256)?
            }
            body @ (MessageBody::ChangeApply(_) | MessageBody::ChangeRestore(_)) => {
                let (reference, reverse) = match body {
                    MessageBody::ChangeApply(r) => (r, false),
                    MessageBody::ChangeRestore(r) => (r, true),
                    _ => return Err(unavailable()),
                };
                let review = self.manager.review(
                    &self.peer,
                    reference.change_id,
                    &reference.review_sha256,
                )?;
                let pending = PendingChangeApproval {
                    peer: self.peer.device,
                    session: self.session,
                    operation: if reverse {
                        ChangeOperation::Restore
                    } else {
                        ChangeOperation::Apply
                    },
                    review_sha256: reference.review_sha256.clone(),
                    workspace_path: self.manager.planned_workspace(review.change_id),
                    review,
                    validation: None,
                };
                self.approve(&pending, revoke, Capability::FileWrite)
                    .await?;
                let manager = self.manager.clone();
                let peer = self.peer.clone();
                let authorize = self.authorization(revoke, Capability::FileWrite);
                tokio::task::spawn_blocking(move || {
                    manager.apply(
                        &peer,
                        reference.change_id,
                        &reference.review_sha256,
                        reverse,
                        authorize,
                    )
                })
                .await
                .map_err(|_| unavailable())??
            }
            _ => {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "not a reviewed change request",
                ))
            }
        };
        Ok(MessageBody::ChangeStatus(result.into()))
    }
    /// Same ordinary durable task engine and grant binding as ordinary actions;
    /// only the exact locally configured cwd is remapped into the worktree.
    pub async fn launch_validation(
        &self,
        request_id: RequestId,
        request: ChangeValidationRequest,
        revoke: &mut watch::Receiver<bool>,
        orch: Arc<TaskOrchestrator>,
        binding: &TaskBinding,
        allow_new: bool,
    ) -> Result<ValidationLaunch, DomainError> {
        self.ensure(Capability::FileWrite, revoke)?;
        self.ensure(Capability::PredefinedAction, revoke)?;
        let reference = &request.change;
        let digest = compute_request_digest(
            "change.validate",
            &[
                reference.change_id.to_string(),
                reference.review_sha256.clone(),
                request.action_name.clone(),
            ],
        );
        if let Some(existing) = orch.store().lookup_bound_request(
            self.peer.device,
            self.session,
            request_id,
            &digest,
            binding,
        )? {
            let task =
                orch.get_bound_status(existing.id, self.session, self.peer.device, binding)?;
            return Ok(ValidationLaunch { task, worker: None });
        }
        if !allow_new {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "target concurrent task limit reached",
            ));
        }
        let manager = self.manager.clone();
        let peer = self.peer.clone();
        let r = reference.clone();
        let action = request.action_name.clone();
        let def = tokio::task::spawn_blocking(move || {
            manager.validation_definition(&peer, r.change_id, &r.review_sha256, &action)
        })
        .await
        .map_err(|_| unavailable())??;
        let review =
            self.manager
                .review(&self.peer, reference.change_id, &reference.review_sha256)?;
        let approved_definition_sha = hex::encode(Sha256::digest(
            serde_json::to_vec(&def).map_err(|_| unavailable())?,
        ));
        let pending = PendingChangeApproval {
            peer: self.peer.device,
            session: self.session,
            operation: ChangeOperation::Validate,
            review_sha256: reference.review_sha256.clone(),
            workspace_path: self.manager.planned_workspace(review.change_id),
            review,
            validation: Some(def.clone()),
        };
        self.approve(&pending, revoke, Capability::PredefinedAction)
            .await?;
        self.ensure(Capability::FileWrite, revoke)?;
        let authorize = self.authorization(revoke, Capability::PredefinedAction);
        let (record, outcome) = orch.register_or_replay_bound(
            self.peer.device,
            self.session,
            request_id,
            &request.action_name,
            &digest,
            allow_new,
            binding,
        )?;
        if outcome == RegistrationOutcome::Deduplicated {
            return Ok(ValidationLaunch {
                task: orch.get_bound_status(record.id, self.session, self.peer.device, binding)?,
                worker: None,
            });
        }
        let saved = match self.manager.begin_validation(
            &self.peer,
            reference.change_id,
            &reference.review_sha256,
            &request.action_name,
            &def,
            &authorize,
        ) {
            Ok(saved) => saved,
            Err(err) => {
                let _ = orch.store().transition_state(
                    record.id,
                    record.revision,
                    TaskState::Denied,
                    None,
                    Utc::now(),
                );
                return Err(err);
            }
        };
        let running = match orch
            .store()
            .approve_task(record.id, &digest, Utc::now())
            .and_then(|r| {
                orch.store()
                    .claim_for_execution(r.id, r.revision, Utc::now())
            }) {
            Ok(r) => r,
            Err(e) => {
                let _ = self.manager.validation_unknown(&saved);
                return Err(e);
            }
        };
        let (cancel_tx, cancel_rx) = watch::channel(authorize().is_err());
        let running_bg = running.clone();
        let manager = self.manager.clone();
        let action = request.action_name;
        let worker = tokio::spawn(async move {
            let cfg = ExecutionConfig {
                timeout: Duration::from_secs(def.timeout_seconds.max(1)),
                ..ExecutionConfig::default()
            };
            let result = orch
                .execute_claimed(
                    &running_bg,
                    &def.program,
                    &def.fixed_args,
                    def.working_dir.as_deref(),
                    &cfg,
                    cancel_rx,
                )
                .await;
            let passed = matches!(&result,Ok(r) if r.final_state==TaskState::Succeeded&&r.exit_code==Some(0)&&r.storage_error.is_none());
            let uncertain = matches!(
                &result,
                Err(_)
                    | Ok(devbridge_runtime::ExecutionResult {
                        final_state: TaskState::Unknown,
                        ..
                    })
            );
            let _ = tokio::task::spawn_blocking(move || {
                if uncertain {
                    let _ = manager.validation_unknown(&saved);
                    return;
                }
                let proof = passed.then(|| {
                    hex::encode(Sha256::digest(
                        format!(
                            "task={} review={} action={} definition={} exit=0",
                            running_bg.id,
                            saved.receipt.review_sha256,
                            action,
                            approved_definition_sha
                        )
                        .as_bytes(),
                    ))
                });
                if manager
                    .finish_validation(
                        &saved,
                        &action,
                        proof
                            .as_deref()
                            .map(|sha| (running_bg.id, approved_definition_sha.as_str(), sha)),
                    )
                    .is_err()
                {
                    let _ = manager.validation_unknown(&saved);
                }
            })
            .await;
        });
        Ok(ValidationLaunch {
            task: running,
            worker: Some((cancel_tx, worker)),
        })
    }
}
pub(crate) struct ValidationLaunch {
    pub task: TaskRecord,
    pub worker: Option<(watch::Sender<bool>, JoinHandle<()>)>,
}
