//! Isolated developer-only native window smoke test; never packaged as AgentLink.
//! Uses synthetic in-memory identity and a newly created temp directory; no production credentials.
#[cfg(debug_assertions)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_desktop::{
        ipc::{DesktopAppCore, SameUserIpcGuard},
        ui::run_desktop,
    };
    use agentlink_identity::MemoryCredentialStore;
    use agentlink_transport::NetworkPolicy;
    use std::sync::Arc;
    let dir = tempfile::tempdir()?;
    // Report the temporary path to let the test assert the native IPC readiness event.
    println!("fixture_dir={}", dir.path().display());
    let core = Arc::new(DesktopAppCore::with_store_and_dir(
        SameUserIpcGuard::with_owner("native-smoke-fixture"),
        dir.path().to_owned(),
        &MemoryCredentialStore::new(),
    )?);
    core.update_network_policy(core.owner_user(), NetworkPolicy::Offline)?;
    run_desktop(core)?;
    Ok(())
}
#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("native smoke fixture is debug-only");
}
