//! Desktop local redacted audit and inbound operation history.
use super::*;

impl DesktopAppCore {
    /// Owner-only target operation receipts, separate from safety audit exports.
    pub fn list_incoming_operations(
        &self,
        caller_user: &str,
    ) -> Result<Vec<agentlink_identity::IncomingOperation>, DomainError> {
        self.guard.verify_caller(caller_user)?;
        self.audit.incoming_snapshot()
    }

    pub fn list_audit_events(
        &self,
        caller_user: &str,
    ) -> Result<Vec<RedactedAuditDto>, DomainError> {
        self.guard.verify_caller(caller_user)?;
        Ok(self.audit.redacted_snapshot()?.into_iter().rev().collect())
    }

    pub fn audit_sink(&self) -> &dyn AuditSink {
        &*self.audit
    }
}
