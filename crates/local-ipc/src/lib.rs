//! Owner-local authenticated transport; independent of daemon business state.
#[cfg(any(unix, windows))]
pub mod ipc;
#[cfg(unix)]
pub mod ipc_unix;
#[cfg(windows)]
pub mod ipc_windows;
