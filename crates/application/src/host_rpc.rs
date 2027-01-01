//! Authenticated, owner-scoped context shared by host capability dispatchers.
use super::*;

pub(super) struct HostRpcContext<'a> {
    pub transport: &'a dyn Transport,
    pub noise: &'a NoiseChannel,
    pub route_id: RouteId,
    pub seq: u64,
    pub authority: &'a Arc<LocalSessionAuthority>,
    pub controller_device_id: DeviceId,
    pub services: &'a HostServices,
    pub prompt: &'a dyn ApprovalPrompt,
    pub expires_at: chrono::DateTime<Utc>,
    pub peer_fingerprint: &'a str,
    pub task_binding: &'a TaskBinding,
    pub local_revoke_rx: &'a mut watch::Receiver<bool>,
    pub still_admitted: &'a (dyn Fn() -> bool + Sync),
    pub command_preauthorized: Option<chrono::DateTime<Utc>>,
}
