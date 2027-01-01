//! The controller can address only opaque controls returned by the selected
//! window. No backend executable, app identifier, or key sequence on this API.
use super::{default_socket_path, print_json_ok, send_daemon_request, DaemonRequest};
use agentlink_domain::{DomainError, RequestId, SessionId};
use agentlink_protocol::ComputerOperation;
use clap::Subcommand;
use std::{io::Read, path::PathBuf};

#[derive(Debug, Subcommand)]
pub(super) enum ComputerSubcommand {
    /// List the narrowly scoped controls approved for this window (no values or screenshots).
    Inspect,
    /// Ask the owner to acquire, review and share one exact window screenshot.
    Snapshot,
    /// Single or double left click on a fresh target-reviewed frame.
    Click {
        frame_id: String,
        x: u16,
        y: u16,
        #[arg(long, default_value_t = 1)]
        click_count: u8,
    },
    Scroll {
        frame_id: String,
        x: u16,
        y: u16,
        direction: String,
        #[arg(long, default_value_t = 3)]
        lines: u8,
    },
    /// Ordinary single-line text from stdin only.
    TypeText { frame_id: String },
    /// One bounded ordinary key; no arbitrary chords or desktop shortcuts.
    Key { frame_id: String, key: String },
    /// Activate one reviewed button by its opaque handle.
    Press { control_id: String },
    /// Read at most 512 UTF-8 bytes of ordinary single-line text from stdin.
    Fill { control_id: String },
}

pub(super) async fn run(
    session: String,
    socket: Option<PathBuf>,
    operation_id: String,
    action: ComputerSubcommand,
    json_output: bool,
    request: RequestId,
) -> Result<(), DomainError> {
    let session_id = SessionId::parse(&session)?;
    let request_id = RequestId::parse(&operation_id)?;
    let operation = match action {
        ComputerSubcommand::Inspect => ComputerOperation::Inspect,
        ComputerSubcommand::Snapshot => ComputerOperation::Snapshot,
        ComputerSubcommand::Click {
            frame_id,
            x,
            y,
            click_count,
        } => ComputerOperation::Click {
            frame_id: RequestId::parse(&frame_id)?,
            x,
            y,
            click_count,
        },
        ComputerSubcommand::Scroll {
            frame_id,
            x,
            y,
            direction,
            lines,
        } => ComputerOperation::Scroll {
            frame_id: RequestId::parse(&frame_id)?,
            x,
            y,
            lines,
            direction: serde_json::from_value(serde_json::json!(direction))
                .map_err(|_| DomainError::invalid_argument("expected up, down, left, or right"))?,
        },
        ComputerSubcommand::TypeText { frame_id } => ComputerOperation::TypeText {
            frame_id: RequestId::parse(&frame_id)?,
            text: stdin_text()?,
        },
        ComputerSubcommand::Key { frame_id, key } => ComputerOperation::Key {
            frame_id: RequestId::parse(&frame_id)?,
            key: serde_json::from_value(serde_json::json!(key))
                .map_err(|_| DomainError::invalid_argument("unsupported ordinary window key"))?,
        },
        ComputerSubcommand::Press { control_id } => ComputerOperation::Press {
            control_id: RequestId::parse(&control_id)?,
        },
        ComputerSubcommand::Fill { control_id } => {
            let control_id = RequestId::parse(&control_id)?;
            // Validate rather than truncate, trim, or replay an uncertain write.
            let text = stdin_text()?;
            ComputerOperation::Fill { control_id, text }
        }
    };
    operation.validate()?;
    let result = send_daemon_request(
        &socket.unwrap_or_else(default_socket_path),
        &DaemonRequest::ComputerOperate {
            session_id,
            request_id,
            operation,
        },
    )
    .await?;
    if json_output {
        print_json_ok(request, result)
    } else {
        println!("{result}")
    }
    Ok(())
}

fn stdin_text() -> Result<String, DomainError> {
    let mut text = String::new();
    std::io::stdin()
        .take(513)
        .read_to_string(&mut text)
        .map_err(|_| DomainError::invalid_argument("text must be valid UTF-8"))?;
    Ok(text)
}
