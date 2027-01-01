pub mod ipc;

pub mod ui;

pub mod state_delta;

pub(crate) mod shared_observer;

mod picker;

mod update;

mod plugins;

pub mod skill_link;

// Native internal ownership contract; not exposed to WebView or remote tools.
#[doc(hidden)]
pub mod system_proxy_lease;
