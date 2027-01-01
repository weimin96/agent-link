//! Debug-only real native provider test. The OS login HOME stays unchanged so
//! Security.framework can find its normal default keychain. This example is not
//! a release binary. It uses an isolated, owner-private data root and a unique
//! isolated encrypted SQLite credential entry; never a production profile or plaintext fallback.
#[cfg(all(debug_assertions, target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use devbridge_desktop::{
        ipc::{DesktopAppCore, DesktopConfig, SameUserIpcGuard},
        ui::run_desktop,
    };
    use devbridge_identity::{CredentialStore, SqliteCredentialStore};
    use devbridge_session_core::shared_daemon::SharedDaemonClient;
    use std::{fs, io::Write, path::PathBuf, sync::Arc};
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(
        args.next()
            .ok_or("provide a newly created owner-private test directory")?,
    )
    .canonicalize()?;
    if args.next().is_some() || !root.starts_with(std::env::temp_dir().canonicalize()?) {
        return Err("test directory must be under the current temporary directory".into());
    }
    devbridge_storage::verify_private_directory(&root)?;
    let caller = SameUserIpcGuard::for_current_user();
    let mut config = DesktopConfig::default_for_user(caller.owner_user());
    config.alias = "DevBridge Native Acceptance (test)".into();
    config.profile = format!("acceptance-{}", uuid::Uuid::new_v4());
    let config_path = root.join("desktop-config.json");
    // Never overwrite any pre-existing configuration or credential.
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(config_path)?;
    f.write_all(&serde_json::to_vec(&config)?)?;
    f.sync_all()?;
    let store = SqliteCredentialStore::new("devbridge-native-acceptance");
    struct Cleanup<'a>(&'a SqliteCredentialStore, &'a str);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if self.0.delete_identity(self.1).is_err() {
                eprintln!("temporary native acceptance credential cleanup could not be confirmed");
            }
        }
    }
    let _cleanup = Cleanup(&store, &config.profile);
    let core = DesktopAppCore::with_store_and_dir(caller, root.clone(), &store)?
        .with_shared_daemon_fixture(SharedDaemonClient::at(root.join("core.sock")));
    // Real native GUI, plugin provider and WSS host; no access to production IPC.
    println!("native_remote_acceptance_ready");
    run_desktop(Arc::new(core))?;
    Ok(())
}
#[cfg(not(all(debug_assertions, target_os = "macos")))]
fn main() {
    eprintln!("native remote acceptance is a macOS debug-only example");
}
