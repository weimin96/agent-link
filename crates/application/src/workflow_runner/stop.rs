//! A sticky, exact-run stop marker is shared by every local entry point.
//! A successful absence check is the linearization point of claiming one
//! step. Creating the marker before that point prevents the step; creating
//! it afterward permits that one claimed step to finish. The marker is
//! never removed or automatically replayed, and does not revoke permission.
use super::*;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

#[derive(Clone)]
pub(super) struct StopIntent {
    path: PathBuf,
    pub(super) key: String,
}
impl StopIntent {
    pub(super) async fn open(
        journal: &Path,
        session: SessionId,
        plan: RequestId,
    ) -> Result<Self, DomainError> {
        let path = journal.to_owned();
        blocking(move || Self::derive(&path, session, plan)).await
    }
    fn derive(journal: &Path, session: SessionId, plan: RequestId) -> Result<Self, DomainError> {
        let parent = journal
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent =
            fs::canonicalize(parent).map_err(|_| io_error("workflow directory unavailable"))?;
        let name = journal
            .file_name()
            .ok_or_else(|| DomainError::invalid_argument("workflow journal name required"))?;
        let mut h = Sha256::new();
        h.update(session.to_string());
        h.update(plan.to_string());
        // A copied/moved journal in another directory is historical evidence,
        // not a control handle for the original live writer.
        h.update(parent.as_os_str().as_encoded_bytes());
        h.update([0]);
        h.update(name.as_encoded_bytes());
        let key = hex::encode(h.finalize());
        // Stable persisted stop fence name; must survive an upgrade.
        let path = parent.join(format!(".agentlink-stop-{key}"));
        Ok(Self { path, key })
    }
    fn present(&self) -> Result<bool, DomainError> {
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => {
                return Err(io_error(
                    "workflow stop marker unavailable; no more steps sent",
                ))
            }
        };
        if !meta.is_file() || meta.len() != 0 {
            return Err(io_error("invalid workflow stop marker; no more steps sent"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
                return Err(io_error("workflow stop marker is not private"));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io_error("invalid workflow stop marker"));
            }
        }
        Ok(true)
    }
    pub(super) async fn requested(&self) -> Result<bool, DomainError> {
        let this = self.clone();
        blocking(move || this.present()).await
    }
    fn persist(&self) -> Result<(), DomainError> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&self.path) {
            Ok(f) => f
                .sync_all()
                .map_err(|_| io_error("workflow stop persistence unconfirmed"))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !self.present()? {
                    return Err(io_error("workflow stop marker changed"));
                }
            }
            Err(_) => return Err(io_error("workflow stop persistence unconfirmed")),
        }
        #[cfg(unix)]
        File::open(
            self.path
                .parent()
                .ok_or_else(|| io_error("workflow stop directory missing"))?,
        )
        .and_then(|d| d.sync_all())
        .map_err(|_| io_error("workflow stop persistence unconfirmed"))?;
        Ok(())
    }
}
pub(super) fn request(
    journal: &Path,
    session: SessionId,
    plan: RequestId,
) -> Result<Value, DomainError> {
    let control = StopIntent::derive(journal, session, plan)?;
    // The identity arguments are mandatory even before the file exists.
    // If the journal is present, reject any known mismatch rather than
    // confirming a marker for an unrelated run.
    let mut identity_confirmed = false;
    match fs::symlink_metadata(journal) {
        Ok(m) if m.is_file() => {
            if let Ok(trace) = journal::Trace::read(journal) {
                if let Some(h) = &trace.header {
                    if h.session_id != session
                        || h.plan.plan_id != plan
                        || h.control_key
                            .as_ref()
                            .is_some_and(|key| key != &control.key)
                    {
                        return Err(DomainError::new(
                            ErrorCode::RequestConflict,
                            "workflow run identity or journal path differs",
                        ));
                    }
                    if h.control_key.is_none() {
                        return Err(DomainError::new(
                            ErrorCode::CapabilityUnavailable,
                            "historical workflow has no stop-after-current control",
                        ));
                    }
                    identity_confirmed = true;
                }
                let report = trace.report();
                if report["verification_state"] == "verified" {
                    return Ok(
                        json!({"state":"already_terminal","terminal_state":report["state"],"session_id":session,"plan_id":plan,"identity_confirmed":identity_confirmed}),
                    );
                }
            }
        }
        Ok(_) => {
            return Err(DomainError::invalid_argument(
                "workflow journal is not a regular file",
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(io_error("workflow journal unavailable")),
    }
    control.persist()?;
    Ok(
        json!({"state":"stop_requested","session_id":session,"plan_id":plan,"identity_confirmed":identity_confirmed,
        "notice":"Further dispatches stop at the next claim boundary. A step already claimed may still be approved, execute or finish; current task and session are not cancelled."}),
    )
}

pub(super) fn matches_path(path: &Path, header: &journal::Header) -> Result<bool, DomainError> {
    let actual = StopIntent::derive(path, header.session_id, header.plan.plan_id)?;
    Ok(header.control_key.as_ref() == Some(&actual.key))
}
pub(super) fn marker_status(
    path: &Path,
    header: &journal::Header,
) -> Result<Option<bool>, DomainError> {
    let Some(key) = &header.control_key else {
        return Ok(None);
    };
    let marker = StopIntent::derive(path, header.session_id, header.plan.plan_id)?;
    if key != &marker.key {
        return Ok(None);
    }
    Ok(Some(marker.present()?))
}
