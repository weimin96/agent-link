//! Portable business use cases. The default native composition is retained
//! for existing clients; disable default features for a domain-and-ports build.
mod host_admission;
pub mod verification;
pub mod workflow;
pub use host_admission::{HostOperationGate, PendingAdmission};

#[cfg(feature = "native-adapters")]
include!("native.rs");
