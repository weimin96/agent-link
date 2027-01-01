//! Shared owner-local controller session registry, independent of CLI/GUI
//! presentation and IPC. Never authorizes a target-side operation.
use crate::ControllerSession;
use agentlink_domain::{DomainError, ErrorCode, SessionId};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

struct RegistryState {
    sessions: HashMap<SessionId, Arc<ControllerSession>>,
    stopping: bool,
}

pub struct ControllerRegistry {
    capacity: usize,
    inner: Mutex<RegistryState>,
}
impl ControllerRegistry {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            inner: Mutex::new(RegistryState {
                sessions: HashMap::new(),
                stopping: false,
            }),
        }
    }
    fn lock(&self) -> Result<MutexGuard<'_, RegistryState>, DomainError> {
        self.inner.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "controller registry unavailable")
        })
    }
    fn ensure_running(state: &RegistryState) -> Result<(), DomainError> {
        if state.stopping {
            Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "controller owner stopping",
            ))
        } else {
            Ok(())
        }
    }
    pub fn check_capacity(&self) -> Result<(), DomainError> {
        let state = self.lock()?;
        Self::ensure_running(&state)?;
        if state.sessions.len() >= self.capacity {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "controller session limit reached",
            ));
        }
        Ok(())
    }
    /// Commit publication and stop under the same lock; an approval arriving
    /// late cannot create or resurrect a session after owner shutdown.
    pub fn publish(&self, session: Arc<ControllerSession>) -> Result<(), DomainError> {
        let mut state = self.lock()?;
        Self::ensure_running(&state)?;
        if session.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "controller session already closed",
            ));
        }
        if state.sessions.len() >= self.capacity {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "controller session limit reached",
            ));
        }
        if state.sessions.contains_key(&session.session_id) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "controller session already published",
            ));
        }
        state.sessions.insert(session.session_id, session);
        Ok(())
    }
    pub fn lookup(&self, id: SessionId) -> Result<Option<Arc<ControllerSession>>, DomainError> {
        let state = self.lock()?;
        Self::ensure_running(&state)?;
        Ok(state.sessions.get(&id).cloned())
    }
    /// Desktop's single-session policy uses the same registry as CLI's multi-session policy.
    pub fn current_single(&self) -> Result<Option<Arc<ControllerSession>>, DomainError> {
        let state = self.lock()?;
        Self::ensure_running(&state)?;
        if state.sessions.len() > 1 {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "multiple single-owner sessions",
            ));
        }
        Ok(state.sessions.values().next().cloned())
    }
    pub fn take_single(&self) -> Result<Option<Arc<ControllerSession>>, DomainError> {
        let mut state = self.lock()?;
        if state.sessions.len() > 1 {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "multiple single-owner sessions",
            ));
        }
        let session = state.sessions.drain().next().map(|(_, session)| session);
        Ok(session)
    }
    pub fn list_live(&self) -> Result<Vec<Arc<ControllerSession>>, DomainError> {
        let state = self.lock()?;
        Self::ensure_running(&state)?;
        Ok(state
            .sessions
            .values()
            .filter(|session| !session.is_closed())
            .cloned()
            .collect())
    }
    pub fn remove(&self, id: SessionId) -> Result<Option<Arc<ControllerSession>>, DomainError> {
        Ok(self.lock()?.sessions.remove(&id))
    }
    /// Revocation and removal share the registry lock: exactly one caller
    /// owns the notification, and no caller can remove a still-open gate.
    pub fn revoke_and_remove(
        &self,
        id: SessionId,
    ) -> Result<Option<(Arc<ControllerSession>, bool)>, DomainError> {
        let mut state = self.lock()?;
        Ok(state.sessions.remove(&id).map(|session| {
            let claimed = session.request_local_stop();
            (session, claimed)
        }))
    }
    pub fn take_closed(&self) -> Result<Vec<Arc<ControllerSession>>, DomainError> {
        let mut state = self.lock()?;
        let ids = state
            .sessions
            .iter()
            .filter(|(_, session)| session.is_closed())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        Ok(ids
            .into_iter()
            .filter_map(|id| state.sessions.remove(&id))
            .collect())
    }
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.lock().map_or(true, |state| state.stopping)
    }
    pub fn begin_shutdown_if_idle(&self) -> Result<(), DomainError> {
        let mut state = self.lock()?;
        Self::ensure_running(&state)?;
        if !state.sessions.is_empty() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "active sessions must be stopped before upgrade",
            ));
        }
        state.stopping = true;
        Ok(())
    }
    pub fn begin_shutdown(&self) -> Result<(), DomainError> {
        self.lock()?.stopping = true;
        Ok(())
    }
    pub fn drain_shutdown(&self) -> Result<Vec<Arc<ControllerSession>>, DomainError> {
        let mut state = self.lock()?;
        state.stopping = true;
        Ok(state.sessions.drain().map(|(_, session)| session).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_prevents_new_access_and_registration_slots(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let registry = ControllerRegistry::new(1);
        registry.check_capacity()?;
        assert!(registry.current_single()?.is_none());
        registry.begin_shutdown()?;
        assert!(registry.is_stopping());
        assert!(registry.check_capacity().is_err());
        assert!(registry.current_single().is_err());
        assert!(registry.list_live().is_err());
        assert!(registry.drain_shutdown()?.is_empty());
        Ok(())
    }
}
