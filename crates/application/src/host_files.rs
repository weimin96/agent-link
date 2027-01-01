//! Target-side file browsing, approved streaming, resumable transfer ownership and cleanup.
use super::*;
use crate::host_rpc::HostRpcContext;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum FileWriteConsent {
    PerOperation,
    NewFiles,
    Scoped,
}

pub(super) struct SessionTransfers {
    manager: Option<Arc<TransferManager>>,
    journal: Option<Arc<agentlink_storage::TargetStore>>,
    /// Only supplied after this target's explicit local decision. Never persisted
    /// or inherited by a later session, including a resumed upload.
    write_consent: FileWriteConsent,
    read_consent: bool,
    directory_transfers: bool,
    audit: Arc<dyn AuditSink>,
    ids: HashMap<RequestId, String>,
    grants: HashMap<RequestId, TransferGrant>,
    // Negotiated cap and last locally persisted offset; never advanced on send.
    upload_windows: HashMap<RequestId, (u8, u64)>,
    listings: listing::Snapshots,
    pending_upload: Option<upload_window::PendingWindow>,
}
impl SessionTransfers {
    pub(super) fn new(
        manager: Option<Arc<TransferManager>>,
        journal: Option<Arc<agentlink_storage::TargetStore>>,
        write_consent: FileWriteConsent,
        read_consent: bool,
        audit: Arc<dyn AuditSink>,
    ) -> Self {
        Self {
            manager,
            journal,
            write_consent,
            read_consent,
            directory_transfers: false,
            audit,
            ids: HashMap::new(),
            grants: HashMap::new(),
            upload_windows: HashMap::new(),
            listings: Default::default(),
            pending_upload: None,
        }
    }
    pub(super) fn with_directory_transfers(mut self, supported: bool) -> Self {
        self.directory_transfers = supported;
        self
    }
    fn check_root(&self, scope: &FileScope, root: &str) -> Result<bool, DomainError> {
        if root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT {
            if !self.directory_transfers
                || scope.root_id != "PROJECT"
                || !scope.allows_directory_tree_transfers()
            {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "directory transfer not negotiated",
                ));
            }
            Ok(true)
        } else {
            pull::check_root(scope, root)?;
            Ok(false)
        }
    }
    /// Scope and capability have already been checked and the preview was
    /// computed from the target's filesystem. Never trust a sender's "new" flag.
    fn authorizes_file_write(
        &self,
        preview: &OverwritePreview,
        session: SessionId,
        request: RequestId,
        resuming: bool,
    ) -> Result<bool, DomainError> {
        if self.write_consent == FileWriteConsent::PerOperation {
            return Ok(false);
        }
        // The narrow legacy grant remains new, non-hidden files only. A scoped
        // grant explicitly covers regular overwrite inside the protected root.
        if self.write_consent == FileWriteConsent::NewFiles
            && (preview.target_exists
                || preview.existing_size.is_some()
                || preview.existing_sha256.is_some()
                || preview
                    .relative_path
                    .split(['/', '\\'])
                    .any(|segment| segment.starts_with('.')))
        {
            return Ok(false);
        }
        let scoped = self.write_consent == FileWriteConsent::Scoped;
        self.audit.record_request(
            AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: if scoped {
                    "file.write.authorize"
                } else {
                    "file.new.authorize"
                }
                .into(),
                decision: "session_grant".into(),
                result: match (resuming, preview.target_exists) {
                    (true, true) => "resume_verified_overwrite",
                    (false, true) => "offer_regular_overwrite",
                    (true, false) => "resume_verified_new_file",
                    (false, false) => "offer_new_file",
                }
                .into(),
                at: Utc::now(),
            },
            session,
            request,
        )?;
        Ok(true)
    }

    fn authorizes_file_read(
        &self,
        session: SessionId,
        request: RequestId,
        resuming: bool,
    ) -> Result<bool, DomainError> {
        if !self.read_consent {
            return Ok(false);
        }
        self.audit.record_request(
            AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: "file.read.authorize".into(),
                decision: "session_grant".into(),
                result: if resuming {
                    "resume_verified_read"
                } else {
                    "open_verified_read"
                }
                .into(),
                at: Utc::now(),
            },
            session,
            request,
        )?;
        Ok(true)
    }

    pub(super) fn check_window_frame(
        &mut self,
        msg: &InnerMessage,
        expected: SessionId,
    ) -> Result<(), DomainError> {
        if let Some(pending) = &self.pending_upload {
            if msg.session_id != expected {
                self.pending_upload = None;
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "wrong session during unconfirmed upload window",
                ));
            }
            if matches!(&msg.body, MessageBody::SessionRevoke(_)) {
                self.pending_upload = None;
                return Ok(());
            }
            if msg.request_id != pending.request_id
                || !matches!(&msg.body,MessageBody::TransferChunk(c) if c.transfer_id==pending.transfer_id && c.window.is_some())
            {
                self.pending_upload = None;
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "unexpected interleaving in unacknowledged upload window",
                ));
            }
        }
        Ok(())
    }
    fn finish_one(&mut self, id: RequestId, state: TransferGrantState) -> Result<(), DomainError> {
        self.upload_windows.remove(&id);
        if self
            .pending_upload
            .as_ref()
            .is_some_and(|pending| pending.transfer_id == id)
        {
            self.pending_upload = None;
        }
        if let Some(grant) = self.grants.remove(&id) {
            let store = self.journal.as_ref().ok_or_else(|| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "private transfer journal unavailable",
                )
            })?;
            // Remove the in-memory admission no matter whether the durable receipt
            // succeeds; resuming needs a new exact owner-authorized operation.
            self.ids.remove(&id);
            store.transition_transfer_grant(&grant, state)?;
        } else {
            self.ids.remove(&id);
        }
        Ok(())
    }
    fn stop_one(&mut self, id: RequestId, retain: bool) -> Result<(), DomainError> {
        if retain
            && self
                .grants
                .get(&id)
                .is_some_and(|g| g.expires_at_epoch > Utc::now().timestamp())
        {
            return self.finish_one(id, TransferGrantState::Suspended);
        }
        // Mark aborted before destroying the staged bytes; a revoked transfer
        // never earns resume permission through the old private journal.
        let journal_result = self.finish_one(id, TransferGrantState::Aborted);
        let cleanup = self.manager.as_ref().map_or(Ok(()), |m| m.abort(id));
        journal_result.and(cleanup)
    }
    pub(super) fn finish(&mut self, retain: bool) -> Result<(), DomainError> {
        self.pending_upload = None;
        let ids = self.ids.keys().copied().collect::<Vec<_>>();
        let mut failed = false;
        for id in ids {
            if self.stop_one(id, retain).is_err() {
                failed = true;
            }
        }
        if failed {
            Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer cleanup or suspension unconfirmed",
            ))
        } else {
            Ok(())
        }
    }
}
impl Drop for SessionTransfers {
    fn drop(&mut self) {
        let _ = self.finish(false);
    }
}

pub(super) struct FileRuntime<'a> {
    pub active_pull: &'a mut Option<pull::PullReader>,
    pub active_resumable_pull: &'a mut Option<pull::PullReader>,
    pub session_transfers: &'a mut SessionTransfers,
}
mod listing;
mod read;
mod upload_window;
mod write;
pub(super) async fn dispatch(
    msg: InnerMessage,
    context: HostRpcContext<'_>,
    runtime: FileRuntime<'_>,
) -> Result<(), DomainError> {
    match &msg.body {
        MessageBody::FileListRequest(_)
        | MessageBody::FilePullOpen(_)
        | MessageBody::FilePullRequest(_)
        | MessageBody::FilePullRead(_) => read::dispatch(msg, context, runtime).await,
        _ => write::dispatch(msg, context, runtime).await,
    }
}

#[cfg(test)]
mod directory_negotiation_tests {
    use super::*;
    #[test]
    fn old_peer_cannot_select_directory_stream_tag() {
        let dir = tempfile::tempdir().expect("synthetic scope");
        let scope = FileScope::new("PROJECT", dir.path(), None).expect("scope");
        let unrelated = FileScope::new("OTHER", dir.path(), None).expect("scope");
        let restricted = FileScope::new(
            "PROJECT",
            dir.path(),
            Some(std::collections::BTreeSet::from(["txt".to_owned()])),
        )
        .expect("scope");
        let session = || {
            SessionTransfers::new(
                None,
                None,
                FileWriteConsent::PerOperation,
                false,
                Arc::new(agentlink_identity::InMemoryAuditSink::new()),
            )
        };
        assert!(!session()
            .check_root(&scope, "PROJECT")
            .expect("regular file remains enabled"));
        assert_eq!(
            session()
                .check_root(&scope, agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
                .expect_err("legacy peer cannot use directory stream")
                .code(),
            ErrorCode::CapabilityUnavailable
        );
        let negotiated = session().with_directory_transfers(true);
        assert_eq!(
            negotiated
                .check_root(&restricted, agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
                .expect_err("extension permission may not expand")
                .code(),
            ErrorCode::CapabilityUnavailable
        );
        assert!(negotiated
            .check_root(&scope, agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
            .expect("negotiated Project folder"));
        assert_eq!(
            negotiated
                .check_root(&unrelated, agentlink_protocol::DIRECTORY_TRANSFER_ROOT)
                .expect_err("must not replace scope")
                .code(),
            ErrorCode::CapabilityUnavailable
        );
    }
}
