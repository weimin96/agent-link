//! Local, non-interactive metadata about the terminal in which the owner invoked
//! AgentLink. Nothing here opens a device, looks up a PID, reads terminal input
//! or changes the lifetime of the owner's process. Never use this as a grant.

use serde::Serialize;
use std::io::{self, IsTerminal};

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    NotInteractivePair,
    WindowsInteractiveStreams,
    UnixInteractiveStreams,
    UnverifiedPlatform,
}

/// This provider can report metadata only. No input, output, attachment handle,
/// preference or reusable identity is returned, even for a local real terminal.
#[derive(Debug, Serialize)]
pub struct LocalTerminalProbe {
    pub state: ProbeState,
    pub stdin_is_terminal: bool,
    pub stdout_is_terminal: bool,
    pub ownership: Ownership,
    pub detach_behavior: DetachBehavior,
    pub control: ExistingTerminalControl,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    ExternalUserProcess,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachBehavior {
    LeaveOriginalRunning,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExistingTerminalControl {
    Unavailable,
}

fn inspect(os: &str, stdin_is_terminal: bool, stdout_is_terminal: bool) -> LocalTerminalProbe {
    let state = match (stdin_is_terminal && stdout_is_terminal, os) {
        (false, _) => ProbeState::NotInteractivePair,
        (true, "windows") => ProbeState::WindowsInteractiveStreams,
        (true, "macos" | "linux" | "freebsd" | "openbsd" | "netbsd") => {
            ProbeState::UnixInteractiveStreams
        }
        _ => ProbeState::UnverifiedPlatform,
    };
    LocalTerminalProbe {
        state,
        stdin_is_terminal,
        stdout_is_terminal,
        ownership: Ownership::ExternalUserProcess,
        detach_behavior: DetachBehavior::LeaveOriginalRunning,
        control: ExistingTerminalControl::Unavailable,
    }
}

/// Works on the current process' inherited standard streams only. Whether a
/// stream is a terminal does not identify a window, a pane, or its current user.
pub fn inspect_current_terminal() -> LocalTerminalProbe {
    inspect(
        std::env::consts::OS,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tty_does_not_imply_remote_access_or_ownership() {
        for (os, state) in [
            ("windows", ProbeState::WindowsInteractiveStreams),
            ("macos", ProbeState::UnixInteractiveStreams),
            ("linux", ProbeState::UnixInteractiveStreams),
            ("other", ProbeState::UnverifiedPlatform),
        ] {
            let report = inspect(os, true, true);
            assert_eq!(report.state, state);
            assert!(matches!(
                report.control,
                ExistingTerminalControl::Unavailable
            ));
            assert!(matches!(report.ownership, Ownership::ExternalUserProcess));
            assert!(matches!(
                report.detach_behavior,
                DetachBehavior::LeaveOriginalRunning
            ));
        }
    }

    #[test]
    fn partial_redirection_or_headless_never_offers_interaction() {
        for (input, output) in [(false, true), (true, false), (false, false)] {
            let report = inspect("windows", input, output);
            assert_eq!(report.state, ProbeState::NotInteractivePair);
            assert_eq!(report.stdin_is_terminal, input);
            assert_eq!(report.stdout_is_terminal, output);
            assert!(matches!(
                report.control,
                ExistingTerminalControl::Unavailable
            ));
        }
    }
}
