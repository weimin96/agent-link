#[cfg(any(unix, windows))]
mod connect_attempts;
#[cfg(any(unix, windows))]
pub mod connectivity;
#[cfg(any(unix, windows))]
mod controller_history;
pub mod daemon;
pub mod daemon_start;
mod daemon_task_index;
#[cfg(any(unix, windows))]
mod daemon_transfer_index;
pub mod events;
pub mod preflight;
#[cfg(any(unix, windows))]
pub use controller_history::{HistoryPayload, HistoryRecord, HistoryView};
#[cfg(any(unix, windows))]
mod device_book;
#[cfg(any(unix, windows))]
pub use device_book::{DeviceDirectoryRow, IncomingPeerBook};
pub mod network;
pub mod shared_daemon;
#[cfg(any(unix, windows))]
mod stop_intent;
#[cfg(any(unix, windows))]
pub mod terminal_workspace;
pub use daemon_task_index::{DaemonTaskList, DaemonTaskReceipt};

#[cfg(any(unix, windows))]
use agentlink_local_ipc::ipc;
#[cfg(unix)]
use agentlink_local_ipc::ipc_unix;
#[cfg(windows)]
use agentlink_local_ipc::ipc_windows;

#[cfg(windows)]
pub use agentlink_runtime::run_windows_conpty_helper;
