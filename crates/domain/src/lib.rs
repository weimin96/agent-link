//! AgentLink 核心领域模型：强类型 ID、能力模型、状态机、脱敏包装与领域错误。
//! 约束：禁止依赖网络、数据库、Tauri 或系统原生 API。

pub mod evidence;
pub mod readiness;
pub mod workflow;

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

/// Owner-visible display text, never a credential or identity.
pub fn device_name(value: &str) -> Result<String, DomainError> {
    let name = value.trim();
    if name.is_empty()
        || name.chars().count() > 40
        || value.chars().any(|c| {
            c.is_control()
                || matches!(c as u32,0x061c|0x200b..=0x200f|0x2028..=0x202e|0x2066..=0x2069|0xfeff)
        })
    {
        return Err(DomainError::invalid_argument(
            "设备名须为 1–40 个可见字符，不能包含换行或方向控制符。",
        ));
    }
    Ok(name.to_owned())
}

macro_rules! define_uuid_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            #[must_use]
            pub const fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            #[must_use]
            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }

            pub fn parse(raw: &str) -> Result<Self, DomainError> {
                Uuid::parse_str(raw).map(Self).map_err(|_| {
                    DomainError::invalid_argument(concat!("invalid ", stringify!($name)))
                })
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

define_uuid_id!(DeviceId, "全局唯一的设备身份标识");
define_uuid_id!(SessionId, "一次协助会话的唯一标识");
define_uuid_id!(TaskId, "远程任务的唯一标识");
define_uuid_id!(RequestId, "用于幂等与追踪的请求唯一标识");
define_uuid_id!(RouteId, "中继层密文路由标识");
define_uuid_id!(MessageId, "单条外层信封的唯一标识");

/// 敏感数据脱敏包装：Debug 与 Display 均不输出明文。
#[derive(Clone, PartialEq, Eq)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// 能力枚举（严格模式：未知能力在反序列化时必须拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Diagnostics,
    FileRead,
    FileWrite,
    PredefinedAction,
    FullTerminal,
    Browser,
    /// Target-selected native window only; independent of browser and terminal grants.
    Computer,
    /// Explicit owner-approved TCP destinations, independent of other grants.
    NetworkForward,
}

/// Ephemeral terminal lifecycle, distinct from task/database state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalState {
    Running,
    Exited,
    Closed,
    CleanupUnknown,
}
/// 授权集合求交集（企业策略 ∩ 设备策略 ∩ 用户批准 ∩ 请求）。
#[must_use]
pub fn intersect_capabilities(sets: &[BTreeSet<Capability>]) -> BTreeSet<Capability> {
    let Some((first, rest)) = sets.split_first() else {
        return BTreeSet::new();
    };
    let mut acc = first.clone();
    for set in rest {
        acc.retain(|cap| set.contains(cap));
    }
    acc
}

/// 会话生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Pending,
    Active,
    Paused,
    Revoked,
    Expired,
}

/// 任务状态机（对应计划第 5.3 节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    AwaitingApproval,
    Accepted,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Denied,
    Expired,
    Cancelled,
    Unknown,
}

impl TaskState {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Denied | Self::Expired | Self::Cancelled
        )
    }

    /// 校验任务状态流转是否合法。
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        use TaskState::{
            Accepted, AwaitingApproval, Cancelled, Cancelling, Denied, Expired, Failed, Pending,
            Running, Succeeded, Unknown,
        };
        matches!(
            (self, next),
            (Pending, AwaitingApproval | Denied | Expired | Cancelled)
                | (AwaitingApproval, Accepted | Denied | Expired | Cancelled)
                | (Accepted, Running | Cancelling | Unknown)
                | (Running, Succeeded | Failed | Cancelling | Unknown)
                | (Cancelling, Cancelled | Failed | Succeeded | Unknown)
                | (Unknown, Succeeded | Failed | Cancelled)
        )
    }
}

/// 稳定错误码（与 CLI 退出码和线协议 error.code 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InternalError,
    InvalidArgument,
    Unauthenticated,
    SessionExpired,
    ApprovalRequired,
    PermissionDenied,
    SessionRevoked,
    NetworkFailure,
    Timeout,
    RemoteExecutionFailed,
    StateUnknown,
    RequestConflict,
    CapabilityUnavailable,
    UnsupportedVersion,
    MessageTooLarge,
    MessageExpired,
    ProtocolViolation,
    IdentityChanged,
    InviteInvalid,
    RateLimited,
}

impl ErrorCode {
    /// 映射到产品计划第 6 节规定的 CLI 退出码。
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::InternalError => 1,
            Self::InvalidArgument
            | Self::UnsupportedVersion
            | Self::MessageTooLarge
            | Self::MessageExpired
            | Self::ProtocolViolation => 2,
            Self::Unauthenticated
            | Self::SessionExpired
            | Self::IdentityChanged
            | Self::InviteInvalid => 3,
            Self::ApprovalRequired | Self::PermissionDenied | Self::SessionRevoked => 4,
            Self::NetworkFailure | Self::RateLimited => 5,
            Self::Timeout => 6,
            Self::RemoteExecutionFailed => 7,
            Self::StateUnknown => 8,
            Self::RequestConflict => 9,
            Self::CapabilityUnavailable => 10,
        }
    }

    #[must_use]
    pub const fn default_retryable(self) -> bool {
        matches!(
            self,
            Self::NetworkFailure | Self::Timeout | Self::RateLimited | Self::StateUnknown
        )
    }
}

/// 统一领域错误，仅携带安全脱敏说明，不暴露内部堆栈或秘密。
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{code:?}: {message}")]
pub struct DomainError {
    code: ErrorCode,
    message: String,
    retryable: bool,
}

impl DomainError {
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.default_retryable(),
        }
    }

    #[must_use]
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    #[must_use]
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub const fn retryable(&self) -> bool {
        self.retryable
    }

    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        self.code.exit_code()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_hides_secret_in_debug_and_display() {
        let secret = Redacted::new("SUPER_SECRET_INVITE_CODE_9999");
        let debug = format!("{secret:?}");
        let display = format!("{secret}");
        assert_eq!(debug, "[REDACTED]");
        assert_eq!(display, "[REDACTED]");
        assert!(!debug.contains("SUPER_SECRET"));
        assert_eq!(*secret.expose(), "SUPER_SECRET_INVITE_CODE_9999");
    }

    #[test]
    fn capability_intersection_enforces_least_privilege() {
        let enterprise = BTreeSet::from([Capability::Diagnostics, Capability::FileRead]);
        let device = BTreeSet::from([Capability::Diagnostics, Capability::PredefinedAction]);
        let user = BTreeSet::from([
            Capability::Diagnostics,
            Capability::FileRead,
            Capability::FullTerminal,
        ]);
        let effective = intersect_capabilities(&[enterprise, device, user]);
        assert_eq!(effective, BTreeSet::from([Capability::Diagnostics]));
    }

    #[test]
    fn task_state_transitions_follow_contract() {
        assert!(TaskState::Pending.can_transition_to(TaskState::AwaitingApproval));
        assert!(TaskState::AwaitingApproval.can_transition_to(TaskState::Accepted));
        assert!(TaskState::Accepted.can_transition_to(TaskState::Running));
        assert!(TaskState::Running.can_transition_to(TaskState::Succeeded));
        assert!(TaskState::Accepted.can_transition_to(TaskState::Unknown));
        assert!(!TaskState::Pending.can_transition_to(TaskState::Running));
        assert!(!TaskState::Succeeded.can_transition_to(TaskState::Running));
    }

    #[test]
    fn exit_codes_match_cli_specification() {
        assert_eq!(ErrorCode::InvalidArgument.exit_code(), 2);
        assert_eq!(ErrorCode::SessionExpired.exit_code(), 3);
        assert_eq!(ErrorCode::ApprovalRequired.exit_code(), 4);
        assert_eq!(ErrorCode::NetworkFailure.exit_code(), 5);
        assert_eq!(ErrorCode::Timeout.exit_code(), 6);
        assert_eq!(ErrorCode::RemoteExecutionFailed.exit_code(), 7);
        assert_eq!(ErrorCode::StateUnknown.exit_code(), 8);
        assert_eq!(ErrorCode::RequestConflict.exit_code(), 9);
        assert_eq!(ErrorCode::CapabilityUnavailable.exit_code(), 10);
        assert_eq!(ErrorCode::InternalError.exit_code(), 1);
    }
}
