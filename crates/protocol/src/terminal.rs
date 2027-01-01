//! Explicitly authorized ephemeral PTY wire messages. No startup command,
//! environment or cwd comes from the remote controller.
use base64::Engine;
use devbridge_domain::{DomainError, RequestId, TerminalState};
use serde::{Deserialize, Serialize};

pub const TERMINAL_INPUT_MAX: usize = 8 * 1024;
pub const TERMINAL_OUTPUT_MAX: usize = 24 * 1024;
fn invalid(msg: &str) -> DomainError {
    DomainError::invalid_argument(msg)
}
fn dimensions(cols: u16, rows: u16) -> Result<(), DomainError> {
    if !(1..=500).contains(&cols) || !(1..=200).contains(&rows) {
        return Err(invalid("invalid terminal dimensions"));
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOpenBody {
    pub terminal_id: RequestId,
    pub cols: u16,
    pub rows: u16,
}
impl TerminalOpenBody {
    pub fn validate(&self) -> Result<(), DomainError> {
        dimensions(self.cols, self.rows)
    }
}
/// Enter for the target's line-oriented terminal. Raw TerminalInput bytes
/// remain unchanged; only text-line entry adapters use this negotiated value.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalLineEnding {
    #[default]
    Lf,
    Cr,
}
impl TerminalLineEnding {
    pub fn for_current_platform() -> Self {
        if cfg!(windows) {
            Self::Cr
        } else {
            Self::Lf
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Cr => "\r",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOpenedBody {
    pub terminal_id: RequestId,
    pub cols: u16,
    pub rows: u16,
    pub state: TerminalState,
    pub idle_lease_seconds: u16,
    /// Negotiated separately so an old peer is never sent a synthetic input byte.
    #[serde(default)]
    pub supports_input_end: bool,
    /// Older peers used LF. Missing field preserves their existing behavior.
    #[serde(default)]
    pub line_ending: TerminalLineEnding,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInputBody {
    pub terminal_id: RequestId,
    pub data_b64: String,
}
impl TerminalInputBody {
    pub fn bytes(&self) -> Result<Vec<u8>, DomainError> {
        if self.data_b64.len() > TERMINAL_INPUT_MAX.div_ceil(3) * 4 {
            return Err(invalid("terminal input encoded size exceeds limit"));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(&self.data_b64)
            .map_err(|_| invalid("invalid terminal input base64"))?;
        if data.is_empty() || data.len() > TERMINAL_INPUT_MAX {
            return Err(invalid("terminal input size exceeds limit"));
        }
        Ok(data)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInputAckBody {
    pub terminal_id: RequestId,
    pub accepted_bytes: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalReadBody {
    pub terminal_id: RequestId,
    pub cursor: u64,
    pub limit: u32,
}
impl TerminalReadBody {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.limit == 0 || self.limit as usize > TERMINAL_OUTPUT_MAX {
            return Err(invalid("terminal output limit exceeded"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOutputBody {
    pub terminal_id: RequestId,
    pub start_offset: u64,
    pub next_offset: u64,
    pub produced_offset: u64,
    pub gap: bool,
    pub data_b64: String,
    pub state: TerminalState,
    pub exit_code: Option<u32>,
}
impl TerminalOutputBody {
    pub fn bytes(&self) -> Result<Vec<u8>, DomainError> {
        if self.data_b64.len() > TERMINAL_OUTPUT_MAX.div_ceil(3) * 4 {
            return Err(invalid("terminal output encoded size exceeds limit"));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(&self.data_b64)
            .map_err(|_| invalid("invalid terminal output base64"))?;
        if data.len() > TERMINAL_OUTPUT_MAX
            || self.start_offset.checked_add(data.len() as u64) != Some(self.next_offset)
            || self.next_offset > self.produced_offset
        {
            return Err(invalid("invalid terminal output cursor"));
        }
        Ok(data)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalResizeBody {
    pub terminal_id: RequestId,
    pub cols: u16,
    pub rows: u16,
}
impl TerminalResizeBody {
    pub fn validate(&self) -> Result<(), DomainError> {
        dimensions(self.cols, self.rows)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRefBody {
    pub terminal_id: RequestId,
}
/// Target-observed cause, not an authorization or a replay instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCloseReason {
    OwnerStopped,
    SessionRevoked,
    SessionExpired,
    IdleLeaseExpired,
    SessionDropped,
    AuthorizationEnded,
    IoUnconfirmed,
    ExplicitClose,
    #[serde(other)]
    Unknown,
}
impl TerminalCloseReason {
    pub const fn description(self) -> &'static str {
        match self {
            Self::Unknown => "terminal ended; reason unavailable",
            Self::OwnerStopped => "terminal owner stopped",
            Self::SessionRevoked => "target revoked",
            Self::SessionExpired => "session expired",
            Self::IdleLeaseExpired => "authenticated terminal idle lease expired",
            Self::SessionDropped => "terminal session dropped",
            Self::AuthorizationEnded => "authorization ended before terminal command",
            Self::IoUnconfirmed => "terminal I/O unconfirmed",
            Self::ExplicitClose => "explicit terminal close",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalClosedBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<TerminalCloseReason>,
    pub terminal_id: RequestId,
    pub state: TerminalState,
    pub exit_code: Option<u32>,
}

#[cfg(test)]
mod line_ending_tests {
    use super::*;
    #[test]
    fn closed_receipt_accepts_older_peers_and_future_reasons(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut value = serde_json::json!({"terminal_id":"caa15ec5-a6a7-409f-bf97-5e06308fba9c","state":"closed","exit_code":0});
        assert_eq!(
            serde_json::from_value::<TerminalClosedBody>(value.clone())?.reason,
            None
        );
        value["reason"] = serde_json::json!("future_reason");
        assert_eq!(
            serde_json::from_value::<TerminalClosedBody>(value)?.reason,
            Some(TerminalCloseReason::Unknown)
        );
        Ok(())
    }
    #[test]
    fn legacy_terminal_open_defaults_to_lf_and_windows_cr_roundtrips(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let legacy = serde_json::json!({
            "terminal_id": "caa15ec5-a6a7-409f-bf97-5e06308fba9c",
            "cols": 80, "rows": 24, "state": "running", "idle_lease_seconds": 12
        });
        let mut receipt: TerminalOpenedBody = serde_json::from_value(legacy)?;
        assert_eq!(receipt.line_ending, TerminalLineEnding::Lf);
        assert_eq!(receipt.line_ending.as_str(), "\n");
        receipt.line_ending = TerminalLineEnding::Cr;
        let value = serde_json::to_value(&receipt)?;
        assert_eq!(value["line_ending"], "cr");
        assert_eq!(
            serde_json::from_value::<TerminalOpenedBody>(value)?
                .line_ending
                .as_str(),
            "\r"
        );
        Ok(())
    }
}
