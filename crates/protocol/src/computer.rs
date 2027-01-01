//! Target-selected window operations. No global coordinates, arbitrary chords,
//! process, app ID, driver argument, clipboard or window identity from peers.
use agentlink_domain::{DomainError, RequestId};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ComputerOperation {
    Inspect,
    Snapshot,
    Click {
        frame_id: RequestId,
        x: u16,
        y: u16,
        click_count: u8,
    },
    Scroll {
        frame_id: RequestId,
        x: u16,
        y: u16,
        direction: ComputerDirection,
        lines: u8,
    },
    TypeText {
        frame_id: RequestId,
        text: String,
    },
    Key {
        frame_id: RequestId,
        key: ComputerKey,
    },
    Press {
        control_id: RequestId,
    },
    Fill {
        control_id: RequestId,
        text: String,
    },
}
impl<'de> Deserialize<'de> for ComputerOperation {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
        enum Wire {
            Inspect {},
            Snapshot {},
            Click {
                frame_id: RequestId,
                x: u16,
                y: u16,
                click_count: u8,
            },
            Scroll {
                frame_id: RequestId,
                x: u16,
                y: u16,
                direction: ComputerDirection,
                lines: u8,
            },
            TypeText {
                frame_id: RequestId,
                text: String,
            },
            Key {
                frame_id: RequestId,
                key: ComputerKey,
            },
            Press {
                control_id: RequestId,
            },
            Fill {
                control_id: RequestId,
                text: String,
            },
        }
        Ok(match Wire::deserialize(input)? {
            Wire::Inspect {} => Self::Inspect,
            Wire::Snapshot {} => Self::Snapshot,
            Wire::Click {
                frame_id,
                x,
                y,
                click_count,
            } => Self::Click {
                frame_id,
                x,
                y,
                click_count,
            },
            Wire::Scroll {
                frame_id,
                x,
                y,
                direction,
                lines,
            } => Self::Scroll {
                frame_id,
                x,
                y,
                direction,
                lines,
            },
            Wire::TypeText { frame_id, text } => Self::TypeText { frame_id, text },
            Wire::Key { frame_id, key } => Self::Key { frame_id, key },
            Wire::Press { control_id } => Self::Press { control_id },
            Wire::Fill { control_id, text } => Self::Fill { control_id, text },
        })
    }
}
impl std::fmt::Debug for ComputerOperation {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.category())
    }
}
impl ComputerOperation {
    pub fn category(&self) -> &'static str {
        match self {
            Self::Inspect => "computer.inspect",
            Self::Snapshot => "computer.snapshot",
            Self::Click { .. } => "computer.click",
            Self::Scroll { .. } => "computer.scroll",
            Self::TypeText { .. } => "computer.type_text",
            Self::Key { .. } => "computer.key",
            Self::Press { .. } => "computer.press",
            Self::Fill { .. } => "computer.fill",
        }
    }
    pub fn visual(&self) -> bool {
        matches!(self, Self::Snapshot) || self.frame_id().is_some()
    }
    pub fn frame_id(&self) -> Option<RequestId> {
        match self {
            Self::Click { frame_id, .. }
            | Self::Scroll { frame_id, .. }
            | Self::TypeText { frame_id, .. }
            | Self::Key { frame_id, .. } => Some(*frame_id),
            _ => None,
        }
    }
    pub fn inside(&self, frame: &ComputerFrame) -> bool {
        self.frame_id() == Some(frame.frame_id)
            && match self {
                Self::Click { x, y, .. } | Self::Scroll { x, y, .. } => {
                    *x < frame.width && *y < frame.height
                }
                _ => true,
            }
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        if matches!(self,Self::Click{click_count,..} if !(1..=2).contains(click_count))
            || matches!(self,Self::Scroll{lines,..} if !(1..=12).contains(lines))
        {
            return Err(DomainError::invalid_argument(
                "invalid bounded window action",
            ));
        }
        if let Self::Fill { text, .. } | Self::TypeText { text, .. } = self {
            if text.is_empty() || text.len()>512 || text.chars().any(|c| c.is_control() || matches!(c,'\u{2028}'|'\u{2029}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')) {
                return Err(DomainError::invalid_argument("expected up to 512 UTF-8 bytes of single-line ordinary text"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerDirection {
    Up,
    Down,
    Left,
    Right,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComputerKey {
    Tab,
    ShiftTab,
    Enter,
    Escape,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
}
/// Bounded memory-only preview of one target-selected window. Never log image bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerFrame {
    pub frame_id: RequestId,
    pub width: u16,
    pub height: u16,
    pub mime_type: String,
    pub data_base64: String,
}
impl std::fmt::Debug for ComputerFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputerFrame")
            .field("frame_id", &self.frame_id)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}
impl ComputerFrame {
    pub const MAX_BASE64: usize = 48 * 1024;
    pub fn validate(&self) -> Result<(), DomainError> {
        let valid = if (1..=1200).contains(&self.width)
            && (1..=1200).contains(&self.height)
            && self.data_base64.len() <= Self::MAX_BASE64
            && !self.data_base64.is_empty()
        {
            STANDARD
                .decode(&self.data_base64)
                .ok()
                .is_some_and(|b| match self.mime_type.as_str() {
                    "image/png" => {
                        b.len() >= 33
                            && b.starts_with(b"\x89PNG\r\n\x1a\n")
                            && b[12..16] == *b"IHDR"
                            && b[16..20] == u32::from(self.width).to_be_bytes()
                            && b[20..24] == u32::from(self.height).to_be_bytes()
                    }
                    "image/jpeg" => jpeg_dims(&b) == Some((self.width, self.height)),
                    _ => false,
                })
        } else {
            false
        };
        if !valid {
            return Err(DomainError::invalid_argument(
                "invalid bounded window image",
            ));
        }
        Ok(())
    }
}
fn jpeg_dims(mut b: &[u8]) -> Option<(u16, u16)> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    b = &b[2..];
    while b.len() >= 4 && b[0] == 0xff {
        let marker = b[1];
        if marker == 0xff {
            b = &b[1..];
            continue;
        }
        let len = usize::from(u16::from_be_bytes([b[2], b[3]]));
        if len < 2 || len + 2 > b.len() {
            return None;
        }
        if matches!(marker, 0xc0..=0xc2) && len >= 8 {
            return Some((
                u16::from_be_bytes([b[7], b[8]]),
                u16::from_be_bytes([b[5], b[6]]),
            ));
        }
        if marker == 0xda || marker == 0xd9 {
            return None;
        }
        b = &b[len + 2..];
    }
    None
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerControlRole {
    Button,
    TextField,
    /// Content-free structural summary; never a valid action handle.
    Observation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerControl {
    pub control_id: RequestId,
    pub role: ComputerControlRole,
    /// Published exact ID from the reviewed application contract, never the
    /// current value, AX description, title, or other user-generated content.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerReceipt {
    pub request_id: RequestId,
    pub controls: Vec<ComputerControl>,
    /// Confirmed target observation, not merely an accepted driver call.
    pub performed: bool,
    /// Exact input dispatched once, but business result not asserted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dispatched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<ComputerFrame>,
}
/// Local interpretation of an authenticated reply in its original operation
/// context, not additional wire authority or proof of a business outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputerEvidence {
    Observed,
    ControlEffectVerified,
    InputDispatched,
}
impl ComputerReceipt {
    pub fn evidence_for(
        &self,
        request: RequestId,
        op: &ComputerOperation,
    ) -> Result<ComputerEvidence, DomainError> {
        self.validate(request, op)?;
        Ok(match op {
            ComputerOperation::Inspect | ComputerOperation::Snapshot => ComputerEvidence::Observed,
            ComputerOperation::Press { .. } | ComputerOperation::Fill { .. } => {
                ComputerEvidence::ControlEffectVerified
            }
            _ => ComputerEvidence::InputDispatched,
        })
    }

    pub fn validate(&self, request: RequestId, op: &ComputerOperation) -> Result<(), DomainError> {
        let mut unique = BTreeSet::new();
        if request != self.request_id
            || if op.frame_id().is_some() {
                self.performed || !self.dispatched || self.frame.is_some()
            } else {
                !self.performed
                    || self.dispatched
                    || (matches!(op, ComputerOperation::Snapshot) != self.frame.is_some())
            }
            || self.frame.as_ref().is_some_and(|f| f.validate().is_err())
            || self.controls.len() > 32
            || (!matches!(op, ComputerOperation::Inspect) && !self.controls.is_empty())
            || !self.controls.iter().all(|c| {
                unique.insert(c.control_id)
                    && !c.name.is_empty()
                    && c.name.len() <= 64
                    && c.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            })
        {
            return Err(DomainError::invalid_argument(
                "invalid computer operation receipt",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visual_schema_rejects_global_driver_inputs_and_only_dispatch_is_acknowledged(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = RequestId::new();
        let id = RequestId::new();
        let action = ComputerOperation::Click {
            frame_id: f,
            x: 2,
            y: 3,
            click_count: 2,
        };
        action.validate()?;
        assert!(serde_json::from_value::<ComputerOperation>(
            serde_json::json!({"kind":"click","frame_id":f,"x":0,"y":0,"click_count":1,"pid":123})
        )
        .is_err());
        assert!(serde_json::from_value::<ComputerOperation>(
            serde_json::json!({"kind":"key","frame_id":f,"key":"Alt+Tab"})
        )
        .is_err());
        let ok = ComputerReceipt {
            request_id: id,
            controls: vec![],
            performed: false,
            dispatched: true,
            frame: None,
        };
        ok.validate(id, &action)?;
        assert!(ComputerReceipt {
            performed: true,
            ..ok.clone()
        }
        .validate(id, &action)
        .is_err());
        assert!(ok.validate(id, &ComputerOperation::Inspect).is_err());
        Ok(())
    }
    #[test]
    fn evidence_is_bound_to_exact_operation_and_never_overclaims_visual_input(
    ) -> Result<(), DomainError> {
        let id = RequestId::new();
        let control = RequestId::new();
        let observed = ComputerReceipt {
            request_id: id,
            controls: vec![],
            performed: true,
            dispatched: false,
            frame: None,
        };
        assert_eq!(
            observed.evidence_for(id, &ComputerOperation::Inspect)?,
            ComputerEvidence::Observed
        );
        assert_eq!(
            observed.evidence_for(
                id,
                &ComputerOperation::Press {
                    control_id: control
                }
            )?,
            ComputerEvidence::ControlEffectVerified
        );
        let click = ComputerOperation::Click {
            frame_id: control,
            x: 0,
            y: 0,
            click_count: 1,
        };
        assert!(observed.evidence_for(id, &click).is_err());
        assert!(observed
            .evidence_for(RequestId::new(), &ComputerOperation::Inspect)
            .is_err());
        let dispatched = ComputerReceipt {
            performed: false,
            dispatched: true,
            ..observed
        };
        assert_eq!(
            dispatched.evidence_for(id, &click)?,
            ComputerEvidence::InputDispatched
        );
        assert!(dispatched
            .evidence_for(id, &ComputerOperation::Inspect)
            .is_err());
        assert!(dispatched
            .evidence_for(
                id,
                &ComputerOperation::Press {
                    control_id: control
                }
            )
            .is_err());
        // A list or conditional "next action" extension is not an authorized
        // operation. Do not accidentally accept this during batch work.
        for data in [
            serde_json::json!([{"kind":"inspect"},{"kind":"press","control_id":control}]),
            serde_json::json!({"kind":"press","control_id":control,"next":{"kind":"inspect"}}),
            serde_json::json!({"kind":"plan","steps":[{"kind":"inspect"}]}),
        ] {
            assert!(serde_json::from_value::<ComputerOperation>(data).is_err());
        }
        Ok(())
    }

    #[test]
    fn rejects_unscoped_input_and_redacts_text() {
        assert!(
            serde_json::from_str::<ComputerOperation>(r#"{"kind":"inspect","pid":22}"#).is_err()
        );
        assert!(serde_json::from_str::<ComputerOperation>(
            r#"{"kind":"press_key","key":"Return"}"#
        )
        .is_err());
        let id = RequestId::new();
        for text in ["", "abc\n", "\u{202e}", &"a".repeat(513)] {
            assert!(ComputerOperation::Fill {
                control_id: id,
                text: text.into()
            }
            .validate()
            .is_err());
        }
        let op = ComputerOperation::Fill {
            control_id: id,
            text: "sample-secret".into(),
        };
        assert!(op.validate().is_ok());
        assert!(!format!("{op:?}").contains("sample-secret"));
        assert!(ComputerReceipt {
            request_id: id,
            performed: true,
            dispatched: false,
            frame: None,
            controls: vec![ComputerControl {
                control_id: id,
                role: ComputerControlRole::Button,
                name: "private title?".into()
            }]
        }
        .validate(id, &ComputerOperation::Inspect)
        .is_err());
    }
}
