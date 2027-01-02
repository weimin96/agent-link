//! AgentLink v1 线协议契约：外层密文信封、内层业务消息、大小与过期校验。

mod browser;
pub use browser::*;
mod computer;
mod file_frame;
pub use computer::*;
mod change;
mod explore;
mod network;
mod network_review;
pub use network_review::*;
pub mod rendezvous;
mod terminal;
pub use network::*;
mod workflow;
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, MessageId, RequestId, RouteId, SessionId, TaskId,
    TaskState,
};
use base64::Engine;
pub use change::{
    ChangeContextFile, ChangeContextRequest, ChangeContextResponse, ChangePlan,
    ChangePlanReference, ChangeRecoveryPreflight, ChangeReference, ChangeStatusResponse,
    ChangeStatusState, ChangeValidationEvidence, ChangeValidationRequest, ProposedFileChange,
};
use chrono::{DateTime, Utc};
pub use explore::{
    workspace_path, WorkspaceCoverage, WorkspaceEntry, WorkspaceOmission, WorkspacePage,
    WorkspaceQuery, WorkspaceRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
pub use terminal::*;
pub use workflow::*;

/// 当前支持的主协议版本。
pub const PROTOCOL_VERSION_V1: u16 = 1;
/// Public service identity and stateless diagnostic challenge response. No
/// device, route, invitation, authorization, or business payload is created.
// Protocol v1 health/ready service ID; retained for already deployed relays.
pub const RELAY_SERVICE_ID: &str = "devbridge-relay";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayProbeTransport {
    Websocket,
    HttpsPolling,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayProbeResponse {
    pub service: String,
    pub protocol_version: u16,
    pub nonce: RequestId,
    pub transport: RelayProbeTransport,
}
impl RelayProbeResponse {
    #[must_use]
    pub fn new(nonce: RequestId, transport: RelayProbeTransport) -> Self {
        Self {
            service: RELAY_SERVICE_ID.into(),
            protocol_version: PROTOCOL_VERSION_V1,
            nonce,
            transport,
        }
    }
    #[must_use]
    pub fn confirms(&self, nonce: RequestId, transport: RelayProbeTransport) -> bool {
        self.service == RELAY_SERVICE_ID
            && self.protocol_version == PROTOCOL_VERSION_V1
            && self.nonce == nonce
            && self.transport == transport
    }
}

/// 控制消息最大编码/解码字节数（64 KiB）。
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 64 * 1024;
/// 二进制块最大字节数（256 KiB）。
pub const MAX_BINARY_CHUNK_BYTES: usize = 256 * 1024;
// Bounded multi-frame upload: each frame still fits Noise's existing limit.
pub const MAX_UPLOAD_WINDOW_PARTS: u8 = 4;
pub const MAX_DOWNLOAD_WINDOW_PARTS: u8 = 4;
/// Only usable when both peers opt in and an authenticated direct lane exists.
pub const LEGACY_DIRECT_FILE_WINDOW_PARTS: u8 = 8;
/// V1 bursts: at most 704 KiB per upload window; 512 KiB per pull window.
pub const MAX_DIRECT_FILE_WINDOW_PARTS: u8 = 16;
pub const MAX_UPLOAD_WINDOW_PART_BYTES: usize = 44 * 1024;
/// 含 base64 密文及信封元数据的最大外层信封字节数。
pub const MAX_ENVELOPE_BYTES: usize = 384 * 1024;
/// One relay wrapper may add routing metadata to a maximum-sized envelope.
pub const MAX_RELAY_FRAME_BYTES: usize = MAX_ENVELOPE_BYTES + 4096;
/// Limits live per-connection buffering and HTTPS response size.
pub const RELAY_BATCH_LIMIT: usize = 8;

/// 外层密文信封（中继可见，payload 为端点间密文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u16,
    pub route_id: RouteId,
    pub message_id: MessageId,
    pub expires_at: DateTime<Utc>,
    /// Base64 编码的端到端密文。
    pub payload: String,
}

impl Envelope {
    /// 按字节解析并执行版本、体积、Base64 与过期校验。
    pub fn decode_and_validate(raw: &[u8], now: DateTime<Utc>) -> Result<Self, DomainError> {
        if raw.len() > MAX_ENVELOPE_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "envelope exceeds maximum allowed size",
            ));
        }
        let env: Self = serde_json::from_slice(raw).map_err(|_| {
            DomainError::new(ErrorCode::ProtocolViolation, "malformed envelope JSON")
        })?;
        env.validate(now)?;
        Ok(env)
    }

    pub fn validate(&self, now: DateTime<Utc>) -> Result<(), DomainError> {
        if self.v != PROTOCOL_VERSION_V1 {
            return Err(DomainError::new(
                ErrorCode::UnsupportedVersion,
                format!("unsupported protocol version {}", self.v),
            ));
        }
        if self.expires_at <= now {
            return Err(DomainError::new(
                ErrorCode::MessageExpired,
                "envelope has expired",
            ));
        }
        if self.payload.is_empty() {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "envelope payload cannot be empty",
            ));
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&self.payload)
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "envelope payload is not valid base64",
                )
            })?;
        if decoded.len() > MAX_BINARY_CHUNK_BYTES + 4096 {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "decoded ciphertext exceeds limit",
            ));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, DomainError> {
        let bytes = serde_json::to_vec(self).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed to serialize envelope")
        })?;
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "encoded envelope exceeds maximum allowed size",
            ));
        }
        Ok(bytes)
    }
}

/// 内层端到端解密后的业务消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InnerMessage {
    pub session_id: SessionId,
    pub request_id: RequestId,
    pub seq: u64,
    pub deadline: DateTime<Utc>,
    #[serde(flatten)]
    pub body: MessageBody,
}

impl InnerMessage {
    pub fn decode_and_validate(raw: &[u8], now: DateTime<Utc>) -> Result<Self, DomainError> {
        // 先检查一般大小上限；二进制块类型在细化检查中放宽至 MAX_BINARY_CHUNK_BYTES + 4 KiB
        if raw.len() > MAX_ENVELOPE_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "inner message exceeds maximum allowed size",
            ));
        }
        if file_frame::is_compact(raw) {
            let msg = file_frame::decode(raw)?;
            msg.validate(raw.len(), now)?;
            return Ok(msg);
        }
        let msg: Self = serde_json::from_slice(raw).map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "malformed or unknown inner message",
            )
        })?;
        msg.validate(raw.len(), now)?;
        Ok(msg)
    }

    pub fn validate(&self, encoded_len: usize, now: DateTime<Utc>) -> Result<(), DomainError> {
        if self.seq == 0 {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "message seq must start at 1",
            ));
        }
        if self.deadline <= now {
            return Err(DomainError::new(
                ErrorCode::MessageExpired,
                "inner message deadline has passed",
            ));
        }
        let is_binary_chunk = matches!(
            self.body,
            MessageBody::OutputChunk(_)
                | MessageBody::TransferChunk(_)
                | MessageBody::FilePullResponse(_)
        );
        if !is_binary_chunk && encoded_len > MAX_CONTROL_MESSAGE_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "control message exceeds 64 KiB limit",
            ));
        }
        match &self.body {
            MessageBody::Hello(hello) => {
                if hello.protocol_version != PROTOCOL_VERSION_V1 {
                    return Err(DomainError::new(
                        ErrorCode::UnsupportedVersion,
                        "unsupported hello protocol version",
                    ));
                }
            }
            MessageBody::P2pFileOffer(body) => validate_p2p_sdp(&body.sdp)?,
            MessageBody::P2pFileAnswer(body) => validate_p2p_sdp(&body.sdp)?,
            MessageBody::PublicFileOffer(body) | MessageBody::PublicFileAnswer(body) => {
                if body.endpoints.len() > 4 || body.endpoints.iter().any(|a| a.port() < 1024) {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid bounded public file candidates",
                    ));
                }
            }
            MessageBody::BrowserNavigate(body) => body.validate()?,
            MessageBody::BrowserRead(body) => body.validate()?,
            MessageBody::BrowserReadExcerpt(body) => body.validate()?,
            MessageBody::BrowserOperate(op) => op.validate()?,
            MessageBody::BrowserObserved(r) => r.validate()?,
            MessageBody::ComputerOperate(op) => op.validate()?,
            MessageBody::NetworkReview(body) => {
                if body.ticket == 0 || body.ticket > self.seq {
                    return Err(DomainError::invalid_argument(
                        "invalid network review ticket",
                    ));
                }
                if let NetworkReviewAction::Submit { request } = &body.operation {
                    request.validate()?;
                }
            }
            MessageBody::NetworkOpen(body) => body.validate()?,
            MessageBody::NetworkOpened(body) => body.validate()?,
            MessageBody::TerminalOpen(body) => body.validate()?,
            MessageBody::TerminalRead(body) => body.validate()?,
            MessageBody::TerminalResize(body) | MessageBody::TerminalResized(body) => {
                body.validate()?
            }
            MessageBody::TerminalInput(body) => {
                body.bytes()?;
            }
            MessageBody::TerminalOutput(body) => {
                body.bytes()?;
            }
            MessageBody::WorkspaceRequest(request) => request.validate()?,
            MessageBody::WorkspacePage(page) => page.validate()?,
            MessageBody::ChangeContextRequest(request) => request.validate()?,
            MessageBody::ChangeContext(response) => response.validate()?,
            MessageBody::ChangePropose(plan) => {
                plan.validated_digest()?;
            }
            MessageBody::ChangeRecover(reference) => reference.validate()?,
            MessageBody::ChangeStatusRequest(reference)
            | MessageBody::ChangeApply(reference)
            | MessageBody::ChangeRestore(reference)
            | MessageBody::ChangeDiscard(reference) => reference.validate()?,
            MessageBody::ChangeValidate(request) => {
                request.change.validate()?;
                if request.action_name.is_empty()
                    || request.action_name.len() > 128
                    || request.action_name.chars().any(char::is_control)
                {
                    return Err(DomainError::invalid_argument(
                        "invalid change validation action",
                    ));
                }
            }
            MessageBody::OutputChunk(chunk) => {
                let raw_data = base64::engine::general_purpose::STANDARD
                    .decode(&chunk.data_b64)
                    .map_err(|_| {
                        DomainError::new(
                            ErrorCode::ProtocolViolation,
                            "output chunk data is not valid base64",
                        )
                    })?;
                if raw_data.len() > MAX_BINARY_CHUNK_BYTES {
                    return Err(DomainError::new(
                        ErrorCode::MessageTooLarge,
                        "output chunk exceeds 256 KiB limit",
                    ));
                }
            }
            MessageBody::FilePullRequest(body) | MessageBody::FilePullRead(body) => {
                if body
                    .pull_window_chunks
                    .is_some_and(|n| !(1..=MAX_DIRECT_FILE_WINDOW_PARTS).contains(&n))
                {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid download window",
                    ));
                }
            }
            MessageBody::FilePullResponse(body) => {
                if body
                    .window_remaining
                    .is_some_and(|n| n >= MAX_DIRECT_FILE_WINDOW_PARTS || (n != 0 && body.eof))
                {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid download window receipt",
                    ));
                }
            }
            MessageBody::TransferChunk(chunk) => {
                let raw_data = &chunk.data;
                if let Some(window) = chunk.window {
                    window.validate(raw_data.len())?;
                }
                if raw_data.len() > MAX_BINARY_CHUNK_BYTES {
                    return Err(DomainError::new(
                        ErrorCode::MessageTooLarge,
                        "transfer chunk exceeds 256 KiB limit",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Only callers with explicit peer opt-in may use this for file data.
    /// Control messages always retain canonical JSON.
    pub fn encode_compact_file(&self) -> Result<Vec<u8>, DomainError> {
        self.clone().into_compact_file()
    }

    /// Consumes the raw file payload without cloning or encoding it as Base64.
    pub fn into_compact_file(self) -> Result<Vec<u8>, DomainError> {
        file_frame::encode(self)
    }

    pub fn encode(&self) -> Result<Vec<u8>, DomainError> {
        let bytes = serde_json::to_vec(self).map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "failed to serialize inner message",
            )
        })?;
        let is_binary_chunk = matches!(
            self.body,
            MessageBody::OutputChunk(_)
                | MessageBody::TransferChunk(_)
                | MessageBody::FilePullResponse(_)
        );
        if !is_binary_chunk && bytes.len() > MAX_CONTROL_MESSAGE_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "encoded control message exceeds 64 KiB limit",
            ));
        }
        Ok(bytes)
    }
}

/// 严格标记的业务消息族（未知 kind 将在反序列化阶段直接拒绝）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body")]
pub enum MessageBody {
    #[serde(rename = "hello")]
    Hello(HelloBody),
    #[serde(rename = "capabilities")]
    Capabilities(CapabilitiesBody),

    #[serde(rename = "session.request")]
    SessionRequest(SessionRequestBody),
    #[serde(rename = "session.decision")]
    SessionDecision(SessionDecisionBody),
    #[serde(rename = "session.file_lane_ready")]
    FileLaneReady(FileLaneReadyBody),
    #[serde(rename = "session.p2p_offer")]
    P2pFileOffer(P2pFileOfferBody),
    #[serde(rename = "session.p2p_answer")]
    P2pFileAnswer(P2pFileAnswerBody),
    #[serde(rename = "session.public_file_offer")]
    PublicFileOffer(PublicFileCandidates),
    #[serde(rename = "session.public_file_answer")]
    PublicFileAnswer(PublicFileCandidates),
    #[serde(rename = "session.revoke")]
    SessionRevoke(SessionRevokeBody),
    /// Explicit, optional post-grant receipt proof. The challenge is target-
    /// generated and bound to the encrypted session decision.
    #[serde(rename = "session.confirm")]
    SessionConfirm(RequestId),
    #[serde(rename = "session.confirmed")]
    SessionConfirmed(RequestId),
    #[serde(rename = "session.presence")]
    SessionPresence(RequestId),
    #[serde(rename = "session.presence_ack")]
    SessionPresenceAck(PresenceAck),

    #[serde(rename = "info.request")]
    InfoRequest(InfoRequestBody),
    #[serde(rename = "info.response")]
    InfoResponse(InfoResponseBody),

    #[serde(rename = "action.list.request")]
    ActionListRequest(ActionListRequestBody),
    #[serde(rename = "action.list.response")]
    ActionListResponse(ActionListResponseBody),

    #[serde(rename = "task.submit")]
    TaskSubmit(TaskSubmitBody),
    #[serde(rename = "task.accepted")]
    TaskAccepted(TaskAcceptedBody),
    #[serde(rename = "task.history.request")]
    TaskHistoryRequest(TaskHistoryRequestBody),
    #[serde(rename = "task.history.by_request")]
    TaskHistoryByRequest(TaskHistoryByRequestBody),
    #[serde(rename = "task.history.grant")]
    TaskHistoryGrant(TaskHistoryGrantBody),

    #[serde(rename = "task.status.request")]
    TaskStatusRequest(TaskStatusRequestBody),
    #[serde(rename = "task.status")]
    TaskStatus(TaskStatusBody),
    #[serde(rename = "task.logs.request")]
    TaskLogsRequest(TaskLogsRequestBody),
    #[serde(rename = "task.logs.response")]
    TaskLogsResponse(TaskLogsResponseBody),
    #[serde(rename = "task.cancel")]
    TaskCancel(TaskCancelBody),

    #[serde(rename = "output.chunk")]
    OutputChunk(OutputChunkBody),
    #[serde(rename = "output.ack")]
    OutputAck(OutputAckBody),
    #[serde(rename = "output.gap")]
    OutputGap(OutputGapBody),

    #[serde(rename = "file.list.request")]
    FileListRequest(FileListRequestBody),
    #[serde(rename = "file.list.response")]
    FileListResponse(FileListResponseBody),
    #[serde(rename = "file.pull.open")]
    FilePullOpen(FilePullOpenBody),
    #[serde(rename = "file.pull.opened")]
    FilePullOpened(FilePullOpenedBody),
    #[serde(rename = "file.pull.read")]
    FilePullRead(FilePullRequestBody),
    #[serde(rename = "file.pull.request")]
    FilePullRequest(FilePullRequestBody),
    #[serde(rename = "file.pull.response")]
    FilePullResponse(FilePullResponseBody),

    #[serde(rename = "transfer.offer")]
    TransferOffer(TransferOfferBody),
    #[serde(rename = "transfer.resumable.offer")]
    TransferResumableOffer(TransferOfferBody),
    #[serde(rename = "transfer.resume")]
    TransferResume(TransferOfferBody),
    #[serde(rename = "transfer.resume.ack")]
    TransferResumeAck(TransferResumeAckBody),
    #[serde(rename = "transfer.suspend")]
    TransferSuspend(TransferSuspendBody),
    #[serde(rename = "transfer.suspend.ack")]
    TransferSuspendAck(TransferSuspendAckBody),
    #[serde(rename = "transfer.offer.ack")]
    TransferOfferAck(TransferOfferAckBody),
    #[serde(rename = "transfer.chunk")]
    TransferChunk(TransferChunkBody),
    #[serde(rename = "transfer.chunk.ack")]
    TransferChunkAck(TransferChunkAckBody),
    #[serde(rename = "transfer.commit")]
    TransferCommit(TransferCommitBody),
    #[serde(rename = "transfer.commit.ack")]
    TransferCommitAck(TransferCommitAckBody),
    #[serde(rename = "transfer.abort")]
    TransferAbort(TransferAbortBody),

    #[serde(rename = "workspace.explore")]
    WorkspaceRequest(WorkspaceRequest),
    #[serde(rename = "workspace.page")]
    WorkspacePage(WorkspacePage),

    #[serde(rename = "change.context.request")]
    ChangeContextRequest(ChangeContextRequest),
    #[serde(rename = "change.context")]
    ChangeContext(ChangeContextResponse),
    #[serde(rename = "change.propose")]
    ChangePropose(ChangePlan),
    #[serde(rename = "change.recover")]
    ChangeRecover(ChangePlanReference),
    #[serde(rename = "change.status.request")]
    ChangeStatusRequest(ChangeReference),
    #[serde(rename = "change.apply")]
    ChangeApply(ChangeReference),
    #[serde(rename = "change.discard")]
    ChangeDiscard(ChangeReference),
    #[serde(rename = "change.restore")]
    ChangeRestore(ChangeReference),
    #[serde(rename = "change.validate")]
    ChangeValidate(ChangeValidationRequest),
    #[serde(rename = "change.status")]
    ChangeStatus(ChangeStatusResponse),

    #[serde(rename = "browser.navigate")]
    BrowserNavigate(BrowserNavigationRequest),
    #[serde(rename = "browser.read")]
    BrowserRead(BrowserReadRequest),
    #[serde(rename = "browser.read_excerpt")]
    BrowserReadExcerpt(BrowserExcerpt),
    #[serde(rename = "browser.form_check")]
    BrowserFormCheck(BrowserFormCheck),
    #[serde(rename = "browser.form_checked")]
    BrowserFormChecked(BrowserFormReceipt),
    #[serde(rename = "browser.navigated")]
    BrowserNavigated(BrowserNavigationReceipt),

    #[serde(rename = "browser.operate")]
    BrowserOperate(BrowserOperation),
    #[serde(rename = "browser.observed")]
    BrowserObserved(BrowserOperationReceipt),

    #[serde(rename = "computer.operate")]
    ComputerOperate(ComputerOperation),
    #[serde(rename = "computer.observed")]
    ComputerObserved(ComputerReceipt),

    #[serde(rename = "network.review")]
    NetworkReview(NetworkReviewRequest),
    #[serde(rename = "network.review_receipt")]
    NetworkReviewReceipt(NetworkReviewReceipt),
    #[serde(rename = "network.open")]
    NetworkOpen(NetworkOpenBody),
    #[serde(rename = "network.opened")]
    NetworkOpened(NetworkOpenedBody),
    #[serde(rename = "network.ready")]
    NetworkReady(NetworkReadyBody),
    #[serde(rename = "terminal.open")]
    TerminalOpen(TerminalOpenBody),
    #[serde(rename = "terminal.opened")]
    TerminalOpened(TerminalOpenedBody),
    #[serde(rename = "terminal.input")]
    TerminalInput(TerminalInputBody),
    #[serde(rename = "terminal.input.end")]
    TerminalInputEnd(TerminalRefBody),
    #[serde(rename = "terminal.input.ack")]
    TerminalInputAck(TerminalInputAckBody),
    #[serde(rename = "terminal.read")]
    TerminalRead(TerminalReadBody),
    #[serde(rename = "terminal.output")]
    TerminalOutput(TerminalOutputBody),
    #[serde(rename = "terminal.resize")]
    TerminalResize(TerminalResizeBody),
    #[serde(rename = "terminal.resized")]
    TerminalResized(TerminalResizeBody),
    #[serde(rename = "terminal.close")]
    TerminalClose(TerminalRefBody),
    #[serde(rename = "terminal.closed")]
    TerminalClosed(TerminalClosedBody),

    #[serde(rename = "error")]
    Error(ErrorBody),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloBody {
    pub protocol_version: u16,
    pub device_id: DeviceId,
    pub platform: String,
    pub app_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesBody {
    pub supported_capabilities: BTreeSet<Capability>,
    pub max_control_bytes: usize,
    pub max_chunk_bytes: usize,
    pub supports_pty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRequestBody {
    pub requester_device_id: DeviceId,
    pub requester_alias: String,
    pub requested_capabilities: BTreeSet<Capability>,
    pub requested_ttl_seconds: u64,
    /// Optional new-peer feature; the original finite request is always a safe fallback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_connected_lifetime: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_session_confirmation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_lan_file_lane: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_p2p_file_lane: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_public_file_lane: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_turn_relay: bool,
    /// Optional bilateral personal-network routed-private TCP support. This
    /// flag never supplies a local destination or replaces owner authorization.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub routed_private_tcp: bool,
    /// Optional negotiated support for independently approved exact-scope
    /// network reviews. Never a grant; legacy peers may require an initial
    /// NetworkForward grant before advertising or accepting this feature.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub async_network_review: bool,
    pub data_destination: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_wide_file_windows: bool,
    /// Continuations of one authenticated file window need no extra relay markers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_file_bursts_v1: bool,
    /// Bilateral data-only folder stream support; never supplies a file grant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub directory_transfers_v1: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceAck {
    /// Advisory observation; absence on older peers means unknown, never unpaused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_paused: Option<bool>,
    pub next_challenge: RequestId,
    pub live_until: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDecisionBody {
    /// Advisory observation; absence on older peers means unknown, never unpaused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_paused: Option<bool>,
    /// Display metadata sent only inside the encrypted positive decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    /// Basic platform display metadata, sent only upon approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_arch: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paged_file_list: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_challenge: Option<RequestId>,
    /// Present only when the initiator opted into final grant confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_challenge: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_file_offer: Option<LanFileOffer>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub p2p_file_lane: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_file_lane: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_relay: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub routed_private_tcp: bool,
    /// Optional negotiated support for independently approved exact-scope
    /// network reviews. Never a grant; legacy peers may require an initial
    /// NetworkForward grant before advertising or accepting this feature.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub async_network_review: bool,
    pub decision: ApprovalDecision,
    pub granted_capabilities: BTreeSet<Capability>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_wide_file_windows: bool,
    /// Continuations of one authenticated file window need no extra relay markers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_file_bursts_v1: bool,
    /// Bilateral data-only folder stream support; never supplies a file grant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub directory_transfers_v1: bool,
}

/// Private IPv4 candidates, disclosed only within an already authenticated
/// session when both devices have opted into direct LAN file transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanFileOffer {
    pub endpoints: Vec<std::net::SocketAddrV4>,
    pub nonce: RequestId,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLaneReadyBody {
    pub ready: bool,
}

/// Exact bounded TCP candidates and an ephemeral nonce, sent only inside the
/// authenticated control session. Never print addresses or nonce in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicFileCandidates {
    pub endpoints: Vec<std::net::SocketAddr>,
    pub nonce: RequestId,
}
impl std::fmt::Debug for PublicFileCandidates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicFileCandidates")
            .field("count", &self.endpoints.len())
            .finish()
    }
}

/// SDP contains ephemeral ICE credentials, hence deliberately redacted Debug.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pFileOfferBody {
    pub nonce: RequestId,
    pub sdp: Option<String>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pFileAnswerBody {
    pub sdp: Option<String>,
}
impl std::fmt::Debug for P2pFileOfferBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pFileOfferBody")
            .field("nonce", &self.nonce)
            .field("sdp_present", &self.sdp.is_some())
            .finish()
    }
}
impl std::fmt::Debug for P2pFileAnswerBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pFileAnswerBody")
            .field("sdp_present", &self.sdp.is_some())
            .finish()
    }
}
fn validate_p2p_sdp(sdp: &Option<String>) -> Result<(), DomainError> {
    if sdp
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > 16 * 1024 || v.contains('\0'))
    {
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "invalid bounded P2P description",
        ));
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRevokeBody {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoRequestBody {
    /// Independent target consent to retain an authorized environment snapshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retain_environment_baseline: bool,
    pub include_runtime_summary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<EnvironmentRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowPlan>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRequest {
    pub probe_tools: bool,
    pub include_project: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loopback_ports: Vec<u16>,
}
impl EnvironmentRequest {
    pub fn validate(&self) -> Result<(), DomainError> {
        let unique: std::collections::BTreeSet<_> = self.loopback_ports.iter().collect();
        if self.loopback_ports.len() > 8
            || unique.len() != self.loopback_ports.len()
            || self.loopback_ports.contains(&0)
        {
            return Err(DomainError::invalid_argument(
                "use up to eight unique nonzero loopback ports",
            ));
        }
        Ok(())
    }
}

/// 仅返回列明且脱敏的系统字段，不包含环境变量、令牌或用户主目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoResponseBody {
    /// Advisory observation; absence on older peers means unknown, never unpaused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_approval: Option<BaselineApproval>,
    pub device_id: DeviceId,
    pub device_alias: String,
    pub os: String,
    pub arch: String,
    pub app_version: String,
    pub uptime_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_review: Option<WorkflowReviewReceipt>,
}

/// Only the authenticated, explicitly approved environment response may set this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineApproval {
    pub session_only: bool,
    pub project_scope_id: Option<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionListRequestBody {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSummary {
    pub name: String,
    pub description: String,
    pub required_capability: Capability,
    pub is_high_privilege: bool,
    pub allow_extra_args: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionListResponseBody {
    pub actions: Vec<ActionSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSubmitBody {
    pub action_name: String,
    pub args: Vec<String>,
    pub request_digest_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowStepContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAcceptedBody {
    pub task_id: TaskId,
    pub state: TaskState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHistoryRequestBody {
    pub task_id: TaskId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHistoryByRequestBody {
    pub original_request_id: RequestId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHistoryGrantBody {
    pub task_id: TaskId,
    pub original_session_id: SessionId,
    pub action_name: String,
    pub state: TaskState,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatusRequestBody {
    pub task_id: TaskId,
}

pub use agentlink_domain::evidence::{TaskExecutionEvidence, TaskStatusBody};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLogsRequestBody {
    pub task_id: TaskId,
    pub offset: u64,
    pub limit: usize,
    pub after_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<LogSearchRequest>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSearchRequest {
    pub query: String,
    pub offset: u64,
    pub end: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSearchPage {
    pub offset: u64,
    pub next_offset: u64,
    pub end: u64,
    pub matches: Vec<u64>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLogsResponseBody {
    pub task_id: TaskId,
    pub offset: u64,
    pub next_offset: u64,
    /// Available on indexed-log hosts; old peers omit this optional field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_output_bytes: Option<u64>,
    pub truncated: bool,
    pub data: String,
    pub events_json: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<LogSearchPage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCancelBody {
    pub task_id: TaskId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
    Pty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChunkBody {
    pub task_id: TaskId,
    pub stream: StreamKind,
    pub offset: u64,
    pub data_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputAckBody {
    pub task_id: TaskId,
    pub stream: StreamKind,
    pub next_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputGapBody {
    pub task_id: TaskId,
    pub stream: StreamKind,
    pub dropped_from: u64,
    pub dropped_to: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListRequestBody {
    pub root_id: String,
    pub path: String,
    /// Absent on legacy peers, which cannot represent an incomplete directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntryDto {
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListResponseBody {
    pub entries: Vec<FileEntryDto>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
    /// Enumeration failed for one or more entries or exceeded its snapshot budget.
    /// Intentionally hidden files do not set this flag.
    #[serde(default)]
    pub partial: bool,
}

/// Opt-in, version-bound pull stream. Existing file.pull.request remains compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePullOpenBody {
    pub root_id: String,
    pub path: String,
    pub checkpoint: Option<FilePullCheckpointBody>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePullCheckpointBody {
    pub offset: u64,
    pub total_size: u64,
    pub sha256: String,
    pub prefix_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePullOpenedBody {
    pub path: String,
    pub checkpoint: FilePullCheckpointBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePullRequestBody {
    pub root_id: String,
    pub path: String,
    pub offset: u64,
    pub limit: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_window_chunks: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_file_frames: Option<bool>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePullResponseBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_remaining: Option<u8>,
    pub path: String,
    pub offset: u64,
    pub total_size: u64,
    pub sha256: String,
    #[serde(rename = "data_b64", with = "file_frame::json_bytes")]
    pub data: Vec<u8>,
    pub eof: bool,
}
impl std::fmt::Debug for FilePullResponseBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilePullResponseBody")
            .field("offset", &self.offset)
            .field("payload_bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// Explicit opt-in on the existing resumable file stream, never a regular
/// file scope or an authorization. Older peers reject this root.
pub const DIRECTORY_TRANSFER_ROOT: &str = "PROJECT_DIRECTORY_V1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOfferBody {
    #[serde(default)]
    pub preview_only: bool,
    pub transfer_id: RequestId,
    pub root_id: String,
    pub relative_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_window_chunks: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_file_frames: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOfferAckBody {
    pub transfer_id: RequestId,
    pub target_exists: bool,
    pub existing_size: Option<u64>,
    pub existing_sha256: Option<String>,
    pub confirmed_offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_window_chunks: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_file_frames: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferResumeAckBody {
    pub offer: TransferOfferAckBody,
    pub prefix_sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferSuspendBody {
    pub transfer_id: RequestId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferSuspendAckBody {
    pub transfer_id: RequestId,
    pub confirmed_offset: u64,
    pub prefix_sha256: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferChunkBody {
    pub transfer_id: RequestId,
    pub offset: u64,
    #[serde(rename = "data_b64", with = "file_frame::json_bytes")]
    pub data: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<UploadWindowPart>,
}
impl std::fmt::Debug for TransferChunkBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferChunkBody")
            .field("offset", &self.offset)
            .field("payload_bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadWindowPart {
    pub index: u8,
    pub count: u8,
}
impl UploadWindowPart {
    pub fn validate(&self, bytes: usize) -> Result<(), DomainError> {
        if self.count < 2
            || self.count > MAX_DIRECT_FILE_WINDOW_PARTS
            || self.index >= self.count
            || bytes == 0
            || bytes > MAX_UPLOAD_WINDOW_PART_BYTES
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid bounded upload window part",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferChunkAckBody {
    pub transfer_id: RequestId,
    pub confirmed_offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<TransferChunkTiming>,
}

/// Optional telemetry from the target; old protocol peers may omit it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferChunkTiming {
    pub decode_us: u64,
    pub validation_us: u64,
    pub data_write_sync_us: u64,
    pub prefix_hash_us: u64,
    pub checkpoint_sync_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCommitBody {
    pub transfer_id: RequestId,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCommitAckBody {
    pub transfer_id: RequestId,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferAbortBody {
    pub transfer_id: RequestId,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Advisory observation; absence on older peers means unknown, never unpaused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_paused: Option<bool>,
    pub code: ErrorCode,
    pub retryable: bool,
    pub request_id: RequestId,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn missing_peer_gate_in_legacy_frames_is_not_open() -> Result<(), serde_json::Error> {
        let request = RequestId::new();
        let ack: PresenceAck = serde_json::from_value(
            serde_json::json!({"next_challenge":request,"live_until":Utc::now()}),
        )?;
        assert_eq!(ack.target_paused, None);
        let error: ErrorBody = serde_json::from_value(
            serde_json::json!({"code":ErrorCode::PermissionDenied,"retryable":false,"request_id":request,"message":"test"}),
        )?;
        assert_eq!(error.target_paused, None);
        Ok(())
    }
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    #[test]
    fn envelope_roundtrip_succeeds() -> TestResult {
        let env = Envelope {
            v: PROTOCOL_VERSION_V1,
            route_id: RouteId::new(),
            message_id: MessageId::new(),
            expires_at: now() + Duration::minutes(5),
            payload: base64::engine::general_purpose::STANDARD.encode(b"ciphertext-bytes"),
        };
        let bytes = env.encode()?;
        let decoded = Envelope::decode_and_validate(&bytes, now())?;
        assert_eq!(env, decoded);
        Ok(())
    }

    #[test]
    fn envelope_rejects_expired_and_wrong_version() {
        let expired = Envelope {
            v: PROTOCOL_VERSION_V1,
            route_id: RouteId::new(),
            message_id: MessageId::new(),
            expires_at: now() - Duration::seconds(1),
            payload: base64::engine::general_purpose::STANDARD.encode(b"cipher"),
        };
        assert_eq!(
            expired.validate(now()).err().map(|e| e.code()),
            Some(ErrorCode::MessageExpired)
        );

        let wrong_ver = Envelope {
            v: 2,
            expires_at: now() + Duration::minutes(5),
            ..expired
        };
        assert_eq!(
            wrong_ver.validate(now()).err().map(|e| e.code()),
            Some(ErrorCode::UnsupportedVersion)
        );
    }

    #[test]
    fn inner_message_rejects_unknown_kind_and_unknown_capability() {
        let unknown_kind = serde_json::json!({
            "session_id": SessionId::new(),
            "request_id": RequestId::new(),
            "seq": 1,
            "deadline": (now() + Duration::minutes(5)).to_rfc3339(),
            "kind": "shell.exec_unchecked",
            "body": {}
        });
        let raw = serde_json::to_vec(&unknown_kind);
        assert!(raw.is_ok());
        if let Ok(bytes) = raw {
            assert_eq!(
                InnerMessage::decode_and_validate(&bytes, now())
                    .err()
                    .map(|e| e.code()),
                Some(ErrorCode::ProtocolViolation)
            );
        }

        let unknown_cap = serde_json::json!({
            "session_id": SessionId::new(),
            "request_id": RequestId::new(),
            "seq": 1,
            "deadline": (now() + Duration::minutes(5)).to_rfc3339(),
            "kind": "session.request",
            "body": {
                "requester_device_id": DeviceId::new(),
                "requester_alias": "mac",
                "requested_capabilities": ["root_shell"],
                "requested_ttl_seconds": 1800,
                "data_destination": "local"
            }
        });
        if let Ok(bytes) = serde_json::to_vec(&unknown_cap) {
            assert_eq!(
                InnerMessage::decode_and_validate(&bytes, now())
                    .err()
                    .map(|e| e.code()),
                Some(ErrorCode::ProtocolViolation)
            );
        }
    }

    #[test]
    fn legacy_session_contract_never_opts_in_to_a_rolling_grant() -> TestResult {
        let old = serde_json::json!({"requester_device_id":DeviceId::new(), "requester_alias":"old",
            "requested_capabilities":["diagnostics"],"requested_ttl_seconds":1800,"data_destination":"local"});
        let request: SessionRequestBody = serde_json::from_value(old)?;
        assert!(!request.supports_connected_lifetime);
        assert!(!request.supports_session_confirmation);
        assert!(serde_json::to_value(&request)?
            .get("supports_session_confirmation")
            .is_none());
        assert!(!request.allow_lan_file_lane);
        assert!(!request.allow_public_file_lane);
        assert!(!request.allow_turn_relay);
        assert!(!request.routed_private_tcp);
        let decision: SessionDecisionBody = serde_json::from_value(serde_json::json!({
            "decision":"approved","granted_capabilities":["diagnostics"],"expires_at":(now()+Duration::seconds(1800)).to_rfc3339(),"reason":null
        }))?;
        assert!(decision.first_challenge.is_none());
        assert!(decision.confirmation_challenge.is_none());
        assert!(serde_json::to_value(&decision)?
            .get("confirmation_challenge")
            .is_none());
        assert!(!decision.public_file_lane);
        assert!(!decision.turn_relay);
        assert!(decision.target_os.is_none());
        assert!(decision.target_arch.is_none());
        let mut modern = decision.clone();
        modern.target_os = Some("windows".into());
        modern.target_arch = Some("x86_64".into());
        let wire = serde_json::to_value(&modern)?;
        assert_eq!(serde_json::from_value::<SessionDecisionBody>(wire)?, modern);
        assert!(serde_json::to_value(decision)?
            .get("first_challenge")
            .is_none());
        Ok(())
    }

    #[test]
    fn inner_message_rejects_oversized_control_and_zero_seq() -> TestResult {
        let big_reason = "x".repeat(MAX_CONTROL_MESSAGE_BYTES + 128);
        let msg = InnerMessage {
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            seq: 1,
            deadline: now() + Duration::minutes(5),
            body: MessageBody::SessionRevoke(SessionRevokeBody { reason: big_reason }),
        };
        assert_eq!(
            msg.encode().err().map(|e| e.code()),
            Some(ErrorCode::MessageTooLarge)
        );

        let zero_seq = InnerMessage {
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            seq: 0,
            deadline: now() + Duration::minutes(5),
            body: MessageBody::InfoRequest(InfoRequestBody {
                retain_environment_baseline: false,
                include_runtime_summary: false,
                diagnostics: None,
                workflow: None,
            }),
        };
        let bytes = serde_json::to_vec(&zero_seq)?;
        assert_eq!(
            InnerMessage::decode_and_validate(&bytes, now())
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::ProtocolViolation)
        );
        Ok(())
    }

    #[test]
    fn inner_message_allows_forward_compatible_optional_fields() -> TestResult {
        let with_extra = serde_json::json!({
            "session_id": SessionId::new(),
            "request_id": RequestId::new(),
            "seq": 1,
            "deadline": (now() + Duration::minutes(5)).to_rfc3339(),
            "kind": "info.request",
            "body": {
                "include_runtime_summary": true,
                "future_optional_hint": "v1.1-extra"
            }
        });
        let bytes = serde_json::to_vec(&with_extra)?;
        let decoded = InnerMessage::decode_and_validate(&bytes, now())?;
        assert!(matches!(
            decoded.body,
            MessageBody::InfoRequest(InfoRequestBody {
                retain_environment_baseline: false,
                include_runtime_summary: true,
                diagnostics: None,
                workflow: None
            })
        ));
        Ok(())
    }
}
