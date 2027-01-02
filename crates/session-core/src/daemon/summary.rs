//! Public session snapshot shared by daemon, CLI, desktop and MCP.
use super::*;
use agentlink_domain::readiness::{Availability, SessionReadiness};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    /// No readiness from a legacy daemon; absence is not evidence of an active session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<SessionReadiness>,
    pub session_id: SessionId,
    pub target_device_id: DeviceId,
    pub target_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_public_address: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_arch: Option<String>,
    pub transport_mode: String,
    #[serde(default)]
    pub lan_file_lane: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_file_kind: Option<agentlink_transport::DirectFileKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_file_lane_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_file_negotiation: Option<agentlink_application::DirectNegotiationSummary>,
    pub fallback_reason: Option<String>,
    pub granted_capabilities: BTreeSet<Capability>,
    /// Only permission prerequisites. Runtime readiness and local approval are checked per call.
    #[serde(default)]
    pub inspection_tools_by_grant: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub until_disconnect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpc_queue: Option<agentlink_application::RpcQueueSnapshot>,
}

pub fn inspection_tools_by_grant(caps: &BTreeSet<Capability>) -> Vec<String> {
    let mut tools = Vec::new();
    if caps.contains(&Capability::FileRead) {
        tools.extend(
            [
                "workspace.tree",
                "workspace.glob",
                "workspace.search",
                "workspace.read",
                "workspace.git_status",
                "workspace.git_diff",
            ]
            .map(String::from),
        );
    }
    if caps.contains(&Capability::NetworkForward) {
        tools.extend(["network.list", "network.stop"].map(String::from));
    }
    if caps.contains(&Capability::Browser) {
        tools.extend(
            [
                "browser.current",
                "browser.document",
                "browser.inspect",
                "browser.check_page",
                "browser.click",
                "browser.fill",
                "browser.navigate",
                "browser.close",
            ]
            .map(String::from),
        );
    }
    if caps.contains(&Capability::Computer) {
        tools.extend(["computer.inspect", "computer.snapshot"].map(String::from));
    }
    tools
}
#[cfg(any(unix, windows))]
impl SessionSummary {
    #[must_use]
    pub fn controller_readiness(s: &ControllerSession) -> SessionReadiness {
        let live_until: std::time::SystemTime = s.live_until().into();
        let state = if std::time::SystemTime::now() >= live_until {
            Availability::Expired
        } else if s.is_closed() {
            Availability::Unavailable
        } else {
            Availability::Active
        };
        let mut result = SessionReadiness::project_controller(
            state,
            s.target_admission(),
            &s.granted_capabilities,
            s.network_requests_available(),
        );
        if s.directory_transfers_available() {
            for (base, dir) in [
                ("file.push", "file.push_directory"),
                ("file.pull", "file.pull_directory"),
            ] {
                if let Some(value) = result.operations.get(base).copied() {
                    result.operations.insert(dir.to_owned(), value);
                }
            }
        }
        result
    }

    pub(crate) fn from_session(s: &ControllerSession) -> Self {
        let mode = match s.transport_mode {
            TransportMode::Wss => "wss",
            TransportMode::HttpsPolling => "https_polling",
            TransportMode::InMemory => "in_memory",
        };
        Self {
            readiness: Some(Self::controller_readiness(s)),
            session_id: s.session_id,
            target_device_id: s.target_device_id,
            target_fingerprint: s.target_fingerprint.clone(),
            target_alias: s.target_alias.clone(),
            target_public_address: s.target_public_address,
            target_os: s.target_os.clone(),
            target_arch: s.target_arch.clone(),
            transport_mode: mode.to_owned(),
            lan_file_lane: s.has_direct_file_lane(),
            direct_file_kind: s.direct_file_kind(),
            direct_file_lane_available: s
                .has_direct_file_lane()
                .then(|| s.direct_file_lane_available()),
            direct_file_negotiation: s.direct_file_negotiation.clone(),
            fallback_reason: s.fallback_reason.clone(),
            granted_capabilities: s.granted_capabilities.clone(),
            inspection_tools_by_grant: inspection_tools_by_grant(&s.granted_capabilities),
            connected_at: Some(s.connected_at.to_rfc3339()),
            expires_at: Some(s.live_until().to_rfc3339()),
            until_disconnect: s.until_disconnect,
            rpc_queue: Some(s.rpc_queue()),
        }
    }
}
