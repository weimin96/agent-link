//! Target-side file browsing, approved streaming, resumable transfer ownership and cleanup.
use super::*;
use crate::host_rpc::HostRpcContext;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum FileWriteConsent {
    PerOperation,
    NewFiles,
    Scoped,
}

/// Live execution resources must close with the grant. Only durable staged
/// transfer bytes can outlive an authenticated transport interruption, and
/// even those need a fresh owner-authorized resume (never the former grant).
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum TransferRetention {
    Discard,
    CheckpointOnly,
}
impl TransferRetention {
    pub(super) fn after_session(
        error: Option<ErrorCode>,
        owner_not_revoked: bool,
        before_authorization_deadline: bool,
    ) -> Self {
        if owner_not_revoked
            && before_authorization_deadline
            && matches!(error, Some(ErrorCode::NetworkFailure | ErrorCode::Timeout))
        {
            Self::CheckpointOnly
        } else {
            Self::Discard
        }
    }
}

/// One live resource owner in the current authenticated host session. A
/// non-resumable stream still has a full immutable staging identity, but no
/// durable grant that a later session could adopt.
enum OwnedTransfer {
    SessionOnly {
        offer: TransferOffer,
        existing_sha256: Option<String>,
        root_sha256: String,
    },
    Durable(TransferGrant),
}
impl OwnedTransfer {
    fn expected_sha256(&self) -> &str {
        match self {
            Self::SessionOnly { offer, .. } => &offer.expected_sha256,
            Self::Durable(grant) => &grant.expected_sha256,
        }
    }
    fn grant(&self) -> Option<&TransferGrant> {
        match self {
            Self::Durable(grant) => Some(grant),
            Self::SessionOnly { .. } => None,
        }
    }
    fn binding(&self) -> (TransferOffer, Option<&str>, &str) {
        match self {
            Self::SessionOnly {
                offer,
                existing_sha256,
                root_sha256,
            } => (offer.clone(), existing_sha256.as_deref(), root_sha256),
            Self::Durable(grant) => (
                TransferOffer {
                    transfer_id: grant.transfer_id,
                    relative_path: grant.relative_path.clone(),
                    expected_size: grant.expected_size,
                    expected_sha256: grant.expected_sha256.clone(),
                },
                grant.existing_sha256.as_deref(),
                &grant.root_sha256,
            ),
        }
    }
}

/// Once removed from the session, the exact owner snapshot travels to a
/// blocking cleanup worker. There is no borrowed mutable session state to
/// resurrect if the RPC or awaiting future is cancelled.
struct RetiredTransfer {
    owner: OwnedTransfer,
    manager: Option<Arc<TransferManager>>,
    journal: Option<Arc<agentlink_storage::TargetStore>>,
}
impl RetiredTransfer {
    fn transition(&self, state: TransferGrantState) -> Result<(), DomainError> {
        if let Some(grant) = self.owner.grant() {
            let store = self.journal.as_ref().ok_or_else(|| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "private transfer journal unavailable",
                )
            })?;
            store.transition_transfer_grant(grant, state)?;
        } else if state == TransferGrantState::Suspended {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "session-only transfer cannot be suspended",
            ));
        }
        Ok(())
    }
    fn discard(self, state: TransferGrantState) -> Result<(), DomainError> {
        // No deletion if durable CAS fails (another freshly approved owner may
        // have adopted the same immutable transfer). Session-only data cannot
        // be adopted by another grant; it still uses exact staging handles.
        self.transition(state).map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "transfer cleanup binding unconfirmed; staging preserved for local inspection",
            )
        })?;
        let manager = self.manager.as_ref().ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "transfer staging manager unavailable",
            )
        })?;
        let (offer, existing, root) = self.owner.binding();
        if root_digest(manager.scope()) != root {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer cleanup root changed; staging preserved for local inspection",
            ));
        }
        manager.abort_bound(&offer, existing).map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "resume eligibility revoked; staging cleanup unconfirmed",
            )
        })
    }
    fn stop(self, retention: TransferRetention) -> Result<(), DomainError> {
        // Only durable bound checkpoints may be warm. Integrity is rechecked
        // at resume; do not rehash large files at each teardown.
        if retention == TransferRetention::CheckpointOnly
            && self.owner.grant().is_some_and(|grant| {
                grant.expires_at_epoch > Utc::now().timestamp()
                    && self.manager.as_ref().is_some_and(|manager| {
                        root_digest(manager.scope()) == grant.root_sha256
                            && manager
                                .confirmed_offset(grant.transfer_id)
                                .is_ok_and(|offset| offset <= grant.expected_size)
                    })
            })
        {
            return self.transition(TransferGrantState::Suspended);
        }
        self.discard(TransferGrantState::Aborted)
    }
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
    resources: HashMap<RequestId, OwnedTransfer>,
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
            resources: HashMap::new(),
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
    fn retire(&mut self, id: RequestId) -> Result<RetiredTransfer, DomainError> {
        self.upload_windows.remove(&id);
        if self
            .pending_upload
            .as_ref()
            .is_some_and(|pending| pending.transfer_id == id)
        {
            self.pending_upload = None;
        }
        let owner = self.resources.remove(&id).ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "transfer owner binding unavailable; staging preserved for local inspection",
            )
        })?;
        Ok(RetiredTransfer {
            owner,
            manager: self.manager.clone(),
            journal: self.journal.clone(),
        })
    }
    async fn finish_one(
        &mut self,
        id: RequestId,
        state: TransferGrantState,
    ) -> Result<(), DomainError> {
        let resource = self.retire(id)?;
        crate::file_io::cleanup(move || resource.transition(state)).await
    }
    async fn abort_one(
        &mut self,
        id: RequestId,
        state: TransferGrantState,
    ) -> Result<(), DomainError> {
        let resource = self.retire(id)?;
        crate::file_io::cleanup(move || resource.discard(state)).await
    }
    async fn stop_one(
        &mut self,
        id: RequestId,
        retention: TransferRetention,
    ) -> Result<(), DomainError> {
        let resource = self.retire(id)?;
        crate::file_io::cleanup(move || resource.stop(retention)).await
    }
    pub(super) fn finish(&mut self, retention: TransferRetention) -> Result<(), DomainError> {
        self.pending_upload = None;
        let ids = self.resources.keys().copied().collect::<Vec<_>>();
        let mut failed = false;
        for id in ids {
            if self
                .retire(id)
                .and_then(|resource| resource.stop(retention))
                .is_err()
            {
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
        if self.resources.is_empty() {
            return;
        }
        // An abandoned session still owns only these exact resources. Never
        // synchronously wait on SQLite or files on an async control executor.
        let ids = self.resources.keys().copied().collect::<Vec<_>>();
        let owners = ids
            .into_iter()
            .filter_map(|id| self.retire(id).ok())
            .collect::<Vec<_>>();
        crate::file_io::defer_cleanup(move || {
            for owner in owners {
                let _ = owner.stop(TransferRetention::Discard);
            }
        });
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

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    struct CheckpointFixture {
        _directory: tempfile::TempDir,
        manager: Arc<TransferManager>,
        store: Arc<agentlink_storage::TargetStore>,
        grant: TransferGrant,
        session: SessionTransfers,
    }
    fn fixture() -> Result<CheckpointFixture, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir(&root)?;
        let scope = FileScope::new("PROJECT", &root, None)?;
        let manager = Arc::new(TransferManager::new(scope.clone(), 1024 * 1024));
        let store = Arc::new(agentlink_storage::TargetStore::open_for_execution(
            &directory.path().join("transfer.sqlite"),
        )?);
        let offer = TransferOffer {
            transfer_id: RequestId::new(),
            relative_path: "resource.bin".to_owned(),
            expected_size: 6,
            expected_sha256: hex::encode(Sha256::digest(b"abcdef")),
        };
        manager.offer(offer.clone())?;
        assert_eq!(manager.write_chunk(offer.transfer_id, 0, b"abc")?, 3);
        let grant = TransferGrant {
            transfer_id: offer.transfer_id,
            peer_id: DeviceId::new(),
            binding: agentlink_storage::TaskBinding {
                peer_key_sha256: "a".repeat(64),
                grant_epoch: SessionId::new(),
            },
            root_sha256: root_digest(&scope),
            root_id: "PROJECT".to_owned(),
            relative_path: offer.relative_path,
            expected_size: offer.expected_size,
            expected_sha256: offer.expected_sha256,
            existing_sha256: None,
            state: TransferGrantState::Staged,
            revision: 1,
            expires_at_epoch: Utc::now().timestamp() + 300,
        };
        store.register_transfer_grant(&grant)?;
        let mut session = SessionTransfers::new(
            Some(manager.clone()),
            Some(store.clone()),
            FileWriteConsent::PerOperation,
            false,
            Arc::new(agentlink_identity::InMemoryAuditSink::new()),
        );
        session
            .resources
            .insert(grant.transfer_id, OwnedTransfer::Durable(grant.clone()));
        Ok(CheckpointFixture {
            _directory: directory,
            manager,
            store,
            grant,
            session,
        })
    }

    #[test]
    fn only_network_interruption_with_live_authority_can_retain_checkpoint() {
        use TransferRetention::*;
        for code in [ErrorCode::NetworkFailure, ErrorCode::Timeout] {
            assert_eq!(
                TransferRetention::after_session(Some(code), true, true),
                CheckpointOnly
            );
            assert_eq!(
                TransferRetention::after_session(Some(code), false, true),
                Discard
            );
            assert_eq!(
                TransferRetention::after_session(Some(code), true, false),
                Discard
            );
        }
        for code in [
            ErrorCode::SessionRevoked,
            ErrorCode::SessionExpired,
            ErrorCode::PermissionDenied,
            ErrorCode::ProtocolViolation,
            ErrorCode::StateUnknown,
        ] {
            assert_eq!(
                TransferRetention::after_session(Some(code), true, true),
                Discard
            );
        }
        assert_eq!(TransferRetention::after_session(None, true, true), Discard);
    }

    #[test]
    fn confirmed_checkpoint_retained_without_inheriting_old_session_admission(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut f = fixture()?;
        let id = f.grant.transfer_id;
        f.session.finish(TransferRetention::CheckpointOnly)?;
        assert!(f.session.resources.is_empty());
        let retained = f
            .store
            .local_transfer_grant(id, &f.grant.root_sha256)?
            .ok_or("retained grant missing")?;
        assert_eq!(retained.state, TransferGrantState::Suspended);
        assert_eq!(retained.revision, 2);
        assert_eq!(f.manager.verified_checkpoint(id)?.confirmed_offset, 3);
        assert!(f
            .store
            .lookup_resume_grant(id, DeviceId::new(), &f.grant.binding, &f.grant.root_sha256)?
            .is_none());
        // A suspended grant is merely a historical receipt; no live in-memory
        // admission remains even if the session object closes again.
        drop(f.session);
        assert_eq!(f.manager.confirmed_offset(id)?, 3);
        Ok(())
    }

    #[test]
    fn explicit_stop_durably_revokes_eligibility_before_bound_cleanup(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut f = fixture()?;
        let id = f.grant.transfer_id;
        f.session.finish(TransferRetention::Discard)?;
        assert!(f.session.resources.is_empty());
        assert!(f.manager.confirmed_offset(id).is_err());
        let fresh = agentlink_storage::TaskBinding {
            grant_epoch: SessionId::new(),
            ..f.grant.binding.clone()
        };
        assert!(f
            .store
            .lookup_resume_grant(id, f.grant.peer_id, &fresh, &f.grant.root_sha256)?
            .is_none());
        assert!(!f
            .manager
            .scope()
            .canonical_root()
            .join("resource.bin")
            .exists());
        Ok(())
    }

    #[test]
    fn stale_session_cannot_discard_or_suspend_already_adopted_same_id_checkpoint(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for retention in [
            TransferRetention::Discard,
            TransferRetention::CheckpointOnly,
        ] {
            let mut f = fixture()?;
            let id = f.grant.transfer_id;
            let fresh = agentlink_storage::TaskBinding {
                grant_epoch: SessionId::new(),
                ..f.grant.binding.clone()
            };
            let adopted = f.store.adopt_transfer_grant(&f.grant, &fresh)?;
            let err = f
                .session
                .finish(retention)
                .expect_err("stale cleanup must remain unconfirmed");
            assert_eq!(err.code(), ErrorCode::StateUnknown);
            assert!(f.session.resources.is_empty());
            assert_eq!(f.manager.verified_checkpoint(id)?.confirmed_offset, 3);
            assert_eq!(
                f.store.local_transfer_grant(id, &f.grant.root_sha256)?,
                Some(adopted)
            );
            // Drop must not retry deletion with the stale epoch or revision.
            drop(f.session);
            assert_eq!(f.manager.confirmed_offset(id)?, 3);
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn session_only_transfer_never_remains_warm() -> Result<(), Box<dyn std::error::Error>> {
        for retention in [
            TransferRetention::Discard,
            TransferRetention::CheckpointOnly,
        ] {
            let dir = tempfile::tempdir()?;
            let scope = FileScope::new("PROJECT", dir.path(), None)?;
            let manager = Arc::new(TransferManager::new(scope.clone(), 1024 * 1024));
            let offer = TransferOffer {
                transfer_id: RequestId::new(),
                relative_path: "session.bin".into(),
                expected_size: 6,
                expected_sha256: hex::encode(Sha256::digest(b"abcdef")),
            };
            let id = offer.transfer_id;
            let preview = manager.offer(offer.clone())?;
            manager.write_chunk(id, 0, b"abc")?;
            let mut session = SessionTransfers::new(
                Some(manager.clone()),
                None,
                FileWriteConsent::PerOperation,
                false,
                Arc::new(agentlink_identity::InMemoryAuditSink::new()),
            );
            session.resources.insert(
                id,
                OwnedTransfer::SessionOnly {
                    offer,
                    existing_sha256: preview.existing_sha256,
                    root_sha256: root_digest(&scope),
                },
            );
            session.stop_one(id, retention).await?;
            assert!(session.resources.is_empty());
            assert!(manager.confirmed_offset(id).is_err());
            assert!(!dir.path().join("session.bin").exists());
        }
        Ok(())
    }

    #[test]
    fn unavailable_checkpoint_is_not_parked_as_resumable() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut f = fixture()?;
        let id = f.grant.transfer_id;
        f.manager.abort(id)?;
        let err = f
            .session
            .finish(TransferRetention::CheckpointOnly)
            .expect_err("no staging handle for confirmed cleanup");
        assert_eq!(err.code(), ErrorCode::StateUnknown);
        assert!(f.session.resources.is_empty());
        let fresh = agentlink_storage::TaskBinding {
            grant_epoch: SessionId::new(),
            ..f.grant.binding.clone()
        };
        assert!(f
            .store
            .lookup_resume_grant(id, f.grant.peer_id, &fresh, &f.grant.root_sha256)?
            .is_none());
        Ok(())
    }
}
