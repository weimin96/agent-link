//! Native settings ownership for the approved, exact-service HTTP/PAC frontend.
//! This module does not write OS settings by itself. Platform adapters must
//! supply guarded compare/install and marker-only restoration. Until those
//! adapters and crash recovery are validated on their real platforms, the
//! desktop must not expose an enabled system-proxy action.
use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const JOURNAL_NAME: &str = "system-proxy-lease.v1.json";
const LOCK_NAME: &str = "system-proxy-lease.lock";
const RECORD_LIMIT: u64 = 4096;
const HEARTBEAT: u8 = b'H';

fn refused(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, message)
}
fn unavailable(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::InternalError, message)
}
fn conflict(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::RequestConflict, message)
}

/// Only the exact loopback URL created by the approved local PAC frontend is
/// eligible for installation/recovery. Never accept arbitrary local files,
/// remote URLs, credentials, query parameters, DNS names or external scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacMarker(String);
impl PacMarker {
    pub fn parse(url: &str) -> Result<Self, DomainError> {
        let Some(suffix) = url.strip_prefix("http://127.0.0.1:") else {
            return Err(refused("系统代理配置地址不可信"));
        };
        let Some((port, path)) = suffix.split_once('/') else {
            return Err(refused("系统代理配置地址不可信"));
        };
        let valid_port = port
            .parse::<u16>()
            .is_ok_and(|p| p > 0 && p.to_string() == port);
        let token = path
            .strip_prefix("agentlink-")
            .and_then(|value| value.strip_suffix(".pac"));
        if !valid_port
            || !token.is_some_and(|t| {
                t.len() == 48
                    && t.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        {
            return Err(refused("系统代理配置地址不可信"));
        }
        Ok(Self(url.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Platform scope identity, e.g. selected macOS network service UUID or
/// default WinINET LAN setting. Never interpreted as a path or shell syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyScope(String);
impl ProxyScope {
    pub fn parse(scope: &str) -> Result<Self, DomainError> {
        if scope.is_empty()
            || scope.len() > 128
            || !scope
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(refused("系统代理作用范围无法核实"));
        }
        Ok(Self(scope.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An opaque exact observation. The fingerprint covers the relevant native
/// settings and active scope; no previous proxy URL, password, or full system
/// configuration is stored by AgentLink.
pub struct SettingsObservation {
    pub scope: ProxyScope,
    pub fingerprint: [u8; 32],
    /// True only if manual proxies, automatic detection (WPAD), and PAC
    /// configuration are all absent/disabled and no previous PAC URL is set.
    /// Uncertain, policy-managed or unqueryable configurations must be false.
    pub direct_only: bool,
    /// Distinguish a missing PAC enable setting from an explicitly disabled
    /// flag; the validated direct-only profile has no previous PAC URL.
    pub previous_pac_flag_present: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Installed,
    Changed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// Our marker was removed and only our fields were reset to their exact
    /// previous direct/absent values.
    Restored,
    /// Our unique marker is no longer present; a user's/new tool's settings
    /// were not changed.
    NotOwned,
}

/// Deliberate, narrow platform boundary. Installation must compare the
/// snapshot and mutate the native settings atomically under the platform
/// lock/cooperative transaction. Restoration must remove only fields still
/// bearing our exact unique marker; preserve other/new settings, never blindly
/// replay a stale full preference file. Return failure if this cannot be
/// guaranteed. No general registry/path/document writes are accepted.
pub trait NativeProxySettings {
    fn inspect_active(&mut self) -> Result<SettingsObservation, DomainError>;
    fn install_if_unchanged(
        &mut self,
        expected: &SettingsObservation,
        marker: &PacMarker,
    ) -> Result<ApplyOutcome, DomainError>;
    /// True iff the exact lease's scope is still active, its marker still
    /// installed/enabled, and no newly conflicting system proxy is in use.
    fn active_marker_is_owned(
        &mut self,
        scope: &ProxyScope,
        marker: &PacMarker,
    ) -> Result<bool, DomainError>;
    /// Check ownership again *inside* the transaction. Restore only the
    /// AgentLink PAC URL/enabled flag if still owned. Never reset other proxy
    /// fields or a different/new URL; propagate uncertain outcomes as failure.
    fn restore_if_owned(
        &mut self,
        scope: &ProxyScope,
        marker: &PacMarker,
        previous_pac_flag_present: bool,
    ) -> Result<RestoreOutcome, DomainError>;
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryRecord {
    version: u8,
    scope: String,
    marker: String,
    previous_pac_flag_present: bool,
}
impl RecoveryRecord {
    fn new(scope: &ProxyScope, marker: &PacMarker, previous_pac_flag_present: bool) -> Self {
        Self {
            version: 1,
            scope: scope.as_str().to_owned(),
            marker: marker.as_str().to_owned(),
            previous_pac_flag_present,
        }
    }
    fn validated(&self) -> Result<(ProxyScope, PacMarker, bool), DomainError> {
        if self.version != 1 {
            return Err(refused("系统代理恢复记录版本无法核实"));
        }
        Ok((
            ProxyScope::parse(&self.scope)?,
            PacMarker::parse(&self.marker)?,
            self.previous_pac_flag_present,
        ))
    }
}

/// One native guardian (or crash recovery process) may own the private journal
/// at a time. Lock survives until release; never unlink the lock inode.
pub struct ProxyJournal {
    directory: PathBuf,
    lock: File,
}
impl ProxyJournal {
    /// Caller supplies the existing owner-private dedicated directory. No
    /// existing unsafe directory is repaired, followed, or overwritten.
    pub fn open(directory: &Path) -> Result<Self, DomainError> {
        agentlink_storage::verify_private_directory(directory)?;
        let path = directory.join(LOCK_NAME);
        let lock = open_regular(&path, true)?;
        lock.try_lock()
            .map_err(|_| conflict("已有系统代理管理进程"))?;
        Ok(Self {
            directory: directory.to_owned(),
            lock,
        })
    }
    fn verify(&self) -> Result<(), DomainError> {
        agentlink_storage::verify_private_directory(&self.directory)?;
        agentlink_storage::verify_private_file(&self.lock)
    }
    fn path(&self) -> PathBuf {
        self.directory.join(JOURNAL_NAME)
    }
    fn read(&self) -> Result<Option<RecoveryRecord>, DomainError> {
        self.verify()?;
        let path = self.path();
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(meta)
                if meta.is_file()
                    && !meta.file_type().is_symlink()
                    && meta.len() <= RECORD_LIMIT => {}
            _ => return Err(refused("系统代理恢复记录无法安全读取")),
        }
        let mut bytes = Vec::new();
        open_regular(&path, false)?
            .take(RECORD_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable("系统代理恢复记录读取失败"))?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(refused("系统代理恢复记录过大"));
        }
        let record: RecoveryRecord =
            serde_json::from_slice(&bytes).map_err(|_| refused("系统代理恢复记录无法核实"))?;
        record.validated()?;
        Ok(Some(record))
    }
    fn write_new(&self, record: &RecoveryRecord) -> Result<(), DomainError> {
        self.verify()?;
        if self.read()?.is_some() {
            return Err(conflict("请先恢复上次系统代理"));
        }
        // Complete, private and durable journal *before* touching preferences.
        // No existing recovery record can be silently replaced.
        let mut staged = tempfile::NamedTempFile::new_in(&self.directory)
            .map_err(|_| unavailable("系统代理恢复记录创建失败"))?;
        agentlink_storage::verify_private_file(staged.as_file())?;
        serde_json::to_writer(staged.as_file_mut(), record)
            .map_err(|_| unavailable("系统代理恢复记录写入失败"))?;
        staged
            .as_file_mut()
            .flush()
            .and_then(|_| staged.as_file().sync_all())
            .map_err(|_| unavailable("系统代理恢复记录写入失败"))?;
        staged
            .persist_noclobber(self.path())
            .map_err(|_| conflict("系统代理恢复记录已存在"))?;
        sync_directory(&self.directory)
    }
    fn remove_confirmed(&self) -> Result<(), DomainError> {
        self.verify()?;
        fs::remove_file(self.path()).map_err(|_| unavailable("系统代理恢复记录清理失败"))?;
        sync_directory(&self.directory)
    }
    /// Recovery-only entry point: never installs a PAC, even after a restart.
    /// A malformed journal or unconfirmed restore is retained, fail closed.
    pub fn recover(
        &self,
        backend: &mut impl NativeProxySettings,
    ) -> Result<Option<RestoreOutcome>, DomainError> {
        let Some(record) = self.read()? else {
            return Ok(None);
        };
        let (scope, marker, previous) = record.validated()?;
        let outcome = backend.restore_if_owned(&scope, &marker, previous)?;
        self.remove_confirmed()?;
        Ok(Some(outcome))
    }
}
impl Drop for ProxyJournal {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

fn open_regular(path: &Path, create: bool) -> Result<File, DomainError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
            return Err(refused("系统代理恢复文件不安全"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {}
        Err(_) => return Err(refused("系统代理恢复文件不安全")),
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(create)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC;
        options.mode(0o600).custom_flags(flags.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000).share_mode(3); // OPEN_REPARSE_POINT, never share-delete
    }
    let file = options
        .open(path)
        .map_err(|_| refused("系统代理恢复文件不安全"))?;
    agentlink_storage::verify_private_file(&file)?;
    Ok(file)
}
fn sync_directory(directory: &Path) -> Result<(), DomainError> {
    #[cfg(unix)]
    File::open(directory)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| unavailable("系统代理恢复记录同步失败"))?;
    // Windows' production adapter still needs its native durable publication
    // guarantee evaluated; do not claim crash-safe native settings on this
    // generic portable journal alone.
    #[cfg(windows)]
    agentlink_storage::verify_private_directory(directory)?;
    Ok(())
}

pub struct SystemProxyLease<B: NativeProxySettings> {
    backend: B,
    journal: ProxyJournal,
    scope: ProxyScope,
    marker: PacMarker,
    previous_pac_flag_present: bool,
    live: bool,
}
impl<B: NativeProxySettings> SystemProxyLease<B> {
    /// Called only after an explicit native owner action and a live approved
    /// data-plane guard. An existing system/user/enterprise proxy is a blocker,
    /// not something to turn off to make AgentLink work.
    pub fn begin(
        mut backend: B,
        journal: ProxyJournal,
        marker: PacMarker,
    ) -> Result<Self, DomainError> {
        if journal.read()?.is_some() {
            return Err(conflict("请先恢复上次系统代理"));
        }
        let before = backend.inspect_active()?;
        if !before.direct_only {
            return Err(conflict("当前已有系统代理或自动代理配置，不会覆盖"));
        }
        journal.write_new(&RecoveryRecord::new(
            &before.scope,
            &marker,
            before.previous_pac_flag_present,
        ))?;
        let mut lease = Self {
            backend,
            journal,
            scope: before.scope.clone(),
            marker,
            previous_pac_flag_present: before.previous_pac_flag_present,
            live: true,
        };
        let installed = lease.backend.install_if_unchanged(&before, &lease.marker);
        let confirmed = matches!(installed, Ok(ApplyOutcome::Installed))
            && lease
                .backend
                .active_marker_is_owned(&lease.scope, &lease.marker)
                .unwrap_or(false);
        if !confirmed {
            // An OS API failure may occur after a preference write. Always
            // try marker-owned recovery before returning the failed start.
            // If recovery is uncertain the journal survives for the guardian.
            lease.restore()?;
            return Err(conflict("系统代理未确认开启，未覆盖其他配置"));
        }
        Ok(lease)
    }
    /// Conservative monitoring: external configuration/scope change never
    /// automatically reapplies or expands the old lease onto the new network.
    pub fn still_active(&mut self) -> Result<bool, DomainError> {
        if !self.live {
            return Ok(false);
        }
        self.backend
            .active_marker_is_owned(&self.scope, &self.marker)
    }
    fn restore(&mut self) -> Result<RestoreOutcome, DomainError> {
        // No second mutation after an explicit uncertain close. The durable
        // journal retains recovery ownership for a later verified retry.
        self.live = false;
        // A live guardian's immutable in-memory marker remains authoritative
        // even if someone accidentally deleted/corrupted the recovery file.
        // Restore the OS setting first, then remove only our exact record.
        let outcome = self.backend.restore_if_owned(
            &self.scope,
            &self.marker,
            self.previous_pac_flag_present,
        )?;
        if let Some(record) = self.journal.read()? {
            let (scope, marker, previous) = record.validated()?;
            if scope != self.scope
                || marker != self.marker
                || previous != self.previous_pac_flag_present
            {
                return Err(refused("系统代理恢复记录已改变，保留待核实记录"));
            }
            self.journal.remove_confirmed()?;
        }
        Ok(outcome)
    }
    pub fn stop(mut self) -> Result<RestoreOutcome, DomainError> {
        self.restore()
    }

    /// Independent guardian loop. The owner must send heartbeats only while
    /// the approved data-plane guard is live. EOF (parent death), malformed
    /// data, heartbeat timeout, or externally changed settings end the lease.
    /// The helper owning this method exits after restoration; the stdin-reader
    /// thread cannot prevent process shutdown.
    pub fn supervise(
        mut self,
        mut owner: impl Read + Send + 'static,
        max_silence: Duration,
    ) -> Result<RestoreOutcome, DomainError> {
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut byte = [0u8];
            loop {
                match owner.read(&mut byte) {
                    Ok(1) if byte[0] == HEARTBEAT => {
                        // Coalesce heartbeats, never queue an unbounded stream.
                        if matches!(send.try_send(()), Err(mpsc::TrySendError::Disconnected(_))) {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
            // Channel disconnect is a terminal event, including stdin EOF.
        });
        while receive.recv_timeout(max_silence).is_ok() {
            if !self.still_active().unwrap_or(false) {
                break;
            }
        }
        self.restore()
    }
}
impl<B: NativeProxySettings> Drop for SystemProxyLease<B> {
    fn drop(&mut self) {
        if self.live {
            // The explicit stop/guardian result is the normal acknowledgement
            // path. A panic/early return still attempts conditional recovery;
            // failures leave the durable record, not an optimistic success.
            let _ = self.restore();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    const MARKER: &str =
        "http://127.0.0.1:12345/agentlink-0123456789abcdef0123456789abcdef0123456789abcdef.pac";
    const SCOPE: &str = "fixture:lan";

    #[derive(Serialize, Deserialize)]
    struct FakeSettings {
        active_scope: String,
        pac: Option<String>,
        pac_enabled: bool,
        pac_flag_present: bool,
        manual_proxy: bool,
        auto_detect: bool,
        revision: u64,
        applied: u32,
        restored: u32,
        fail_restore: bool,
        fail_after_install: bool,
        changed_on_apply: bool,
        user_setting: String,
    }
    impl Default for FakeSettings {
        fn default() -> Self {
            Self {
                active_scope: SCOPE.into(),
                pac: None,
                pac_enabled: false,
                pac_flag_present: false,
                manual_proxy: false,
                auto_detect: false,
                revision: 0,
                applied: 0,
                restored: 0,
                fail_restore: false,
                fail_after_install: false,
                changed_on_apply: false,
                user_setting: "untouched fixture".into(),
            }
        }
    }
    impl FakeSettings {
        fn direct(&self) -> bool {
            !self.manual_proxy && !self.auto_detect && !self.pac_enabled && self.pac.is_none()
        }
        fn observation(&self) -> Result<SettingsObservation, DomainError> {
            let mut fingerprint = [0u8; 32];
            fingerprint[..8].copy_from_slice(&self.revision.to_be_bytes());
            Ok(SettingsObservation {
                scope: ProxyScope::parse(&self.active_scope)?,
                fingerprint,
                direct_only: self.direct(),
                previous_pac_flag_present: self.pac_flag_present,
            })
        }
    }
    // Separate files emulate a native settings backend shared across actual
    // fixture processes. This is never connected to system network settings.
    struct FakeBackend {
        file: PathBuf,
    }
    impl FakeBackend {
        fn read(&self) -> Result<FakeSettings, DomainError> {
            serde_json::from_slice(&fs::read(&self.file).map_err(|_| unavailable("fixture read"))?)
                .map_err(|_| unavailable("fixture decode"))
        }
        fn save(&self, state: &FakeSettings) -> Result<(), DomainError> {
            let parent = self
                .file
                .parent()
                .ok_or_else(|| unavailable("fixture parent"))?;
            let mut staged = tempfile::NamedTempFile::new_in(parent)
                .map_err(|_| unavailable("fixture stage"))?;
            serde_json::to_writer(staged.as_file_mut(), state)
                .map_err(|_| unavailable("fixture encode"))?;
            staged
                .as_file()
                .sync_all()
                .map_err(|_| unavailable("fixture sync"))?;
            staged
                .persist(&self.file)
                .map_err(|_| unavailable("fixture commit"))?;
            Ok(())
        }
    }
    impl NativeProxySettings for FakeBackend {
        fn inspect_active(&mut self) -> Result<SettingsObservation, DomainError> {
            self.read()?.observation()
        }
        fn install_if_unchanged(
            &mut self,
            expected: &SettingsObservation,
            marker: &PacMarker,
        ) -> Result<ApplyOutcome, DomainError> {
            let mut current = self.read()?;
            if current.changed_on_apply {
                current.manual_proxy = true;
                current.revision += 1;
                self.save(&current)?;
            }
            let fresh = current.observation()?;
            if !fresh.direct_only
                || fresh.scope != expected.scope
                || fresh.fingerprint != expected.fingerprint
            {
                return Ok(ApplyOutcome::Changed);
            }
            current.pac = Some(marker.as_str().to_owned());
            current.pac_enabled = true;
            current.pac_flag_present = true;
            current.revision += 1;
            current.applied += 1;
            self.save(&current)?;
            if current.fail_after_install {
                Err(unavailable("fixture ambiguous apply"))
            } else {
                Ok(ApplyOutcome::Installed)
            }
        }
        fn active_marker_is_owned(
            &mut self,
            scope: &ProxyScope,
            marker: &PacMarker,
        ) -> Result<bool, DomainError> {
            let state = self.read()?;
            Ok(state.active_scope == scope.as_str()
                && !state.manual_proxy
                && !state.auto_detect
                && state.pac_enabled
                && state.pac.as_deref() == Some(marker.as_str()))
        }
        fn restore_if_owned(
            &mut self,
            scope: &ProxyScope,
            marker: &PacMarker,
            previous_pac_flag_present: bool,
        ) -> Result<RestoreOutcome, DomainError> {
            let mut current = self.read()?;
            if scope.as_str() != SCOPE || current.pac.as_deref() != Some(marker.as_str()) {
                return Ok(RestoreOutcome::NotOwned);
            }
            if current.fail_restore {
                return Err(unavailable("fixture uncertain restore"));
            }
            current.pac = None;
            current.pac_enabled = false;
            current.pac_flag_present = previous_pac_flag_present;
            current.revision += 1;
            current.restored += 1;
            // Other user/OS configuration is preserved, including a newer
            // network service selection or explicit proxy mode.
            self.save(&current)?;
            Ok(RestoreOutcome::Restored)
        }
    }
    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        directory: PathBuf,
    }
    impl Fixture {
        fn new(state: FakeSettings) -> Result<Self, Box<dyn std::error::Error>> {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().canonicalize()?;
            let directory = agentlink_storage::ensure_private_directory(&root.join("lease"))?;
            let f = Self {
                _tmp: tmp,
                root,
                directory,
            };
            f.backend().save(&state)?;
            Ok(f)
        }
        fn backend(&self) -> FakeBackend {
            FakeBackend {
                file: self.root.join("settings.fixture.json"),
            }
        }
        fn store(&self) -> Result<ProxyJournal, DomainError> {
            ProxyJournal::open(&self.directory)
        }
        fn begin(&self) -> Result<SystemProxyLease<FakeBackend>, DomainError> {
            SystemProxyLease::begin(self.backend(), self.store()?, PacMarker::parse(MARKER)?)
        }
        fn journal(&self) -> PathBuf {
            self.directory.join(JOURNAL_NAME)
        }
    }
    #[test]
    fn rejects_untrusted_markers_and_existing_or_changed_proxy_configs(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for invalid in [
            "http://192.168.1.1:12345/agentlink-0123456789abcdef0123456789abcdef0123456789abcdef.pac",
            "https://127.0.0.1:12345/agentlink-0123456789abcdef0123456789abcdef0123456789abcdef.pac",
            "http://127.0.0.1:012345/agentlink-0123456789abcdef0123456789abcdef0123456789abcdef.pac",
            "http://127.0.0.1:12345/agentlink-token.pac",
            "http://127.0.0.1:12345/agentlink-0123456789abcdef0123456789abcdef0123456789abcdef.pac?evil=1",
        ] {assert!(PacMarker::parse(invalid).is_err());}
        for state in [
            FakeSettings {
                manual_proxy: true,
                ..Default::default()
            },
            FakeSettings {
                auto_detect: true,
                ..Default::default()
            },
            FakeSettings {
                pac: Some("https://corp.invalid/pac".into()),
                ..Default::default()
            },
            FakeSettings {
                pac_enabled: true,
                ..Default::default()
            },
            FakeSettings {
                changed_on_apply: true,
                ..Default::default()
            },
        ] {
            let f = Fixture::new(state)?;
            assert!(f.begin().is_err());
            assert_eq!(f.backend().read()?.applied, 0);
            assert!(!f.journal().exists());
        }
        Ok(())
    }

    #[test]
    fn conditional_restore_preserves_new_preferences_and_releases_exact_marker(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings::default())?;
        let mut lease = f.begin()?;
        assert!(lease.still_active()?);
        assert!(f.store().is_err(), "no second guardian while active");
        let mut state = f.backend().read()?;
        assert_eq!(state.pac.as_deref(), Some(MARKER));
        state.manual_proxy = true;
        state.user_setting = "new user configuration".into();
        state.active_scope = "fixture:other".into();
        state.revision += 1;
        f.backend().save(&state)?;
        assert!(!lease.still_active()?);
        assert_eq!(lease.stop()?, RestoreOutcome::Restored);
        let state = f.backend().read()?;
        assert!(state.manual_proxy);
        assert_eq!(state.active_scope, "fixture:other");
        assert_eq!(state.user_setting, "new user configuration");
        assert!(!state.pac_enabled && state.pac.is_none());
        assert!(!f.journal().exists());
        let f = Fixture::new(FakeSettings::default())?;
        let lease = f.begin()?;
        let mut changed = f.backend().read()?;
        changed.pac = Some("https://different.fixture.invalid/pac".into());
        changed.revision += 1;
        f.backend().save(&changed)?;
        assert_eq!(lease.stop()?, RestoreOutcome::NotOwned);
        let changed = f.backend().read()?;
        assert_eq!(
            changed.pac.as_deref(),
            Some("https://different.fixture.invalid/pac")
        );
        assert!(changed.pac_enabled);
        assert_eq!(changed.restored, 0);
        Ok(())
    }

    #[test]
    fn uncertain_write_and_restore_keep_durable_recovery_and_never_reenable(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings {
            fail_after_install: true,
            ..Default::default()
        })?;
        assert!(f.begin().is_err());
        let state = f.backend().read()?;
        assert_eq!((state.applied, state.restored), (1, 1));
        assert!(state.direct());
        assert!(!f.journal().exists());
        let f = Fixture::new(FakeSettings {
            fail_restore: true,
            ..Default::default()
        })?;
        let lease = f.begin()?;
        assert!(lease.stop().is_err());
        assert!(f.journal().exists(), "journal survives uncertain recovery");
        let mut state = f.backend().read()?;
        assert_eq!(state.pac.as_deref(), Some(MARKER));
        state.fail_restore = false;
        f.backend().save(&state)?;
        let journal = f.store()?;
        assert_eq!(
            journal.recover(&mut f.backend())?,
            Some(RestoreOutcome::Restored)
        );
        assert_eq!(journal.recover(&mut f.backend())?, None);
        let state = f.backend().read()?;
        assert_eq!((state.applied, state.restored), (1, 1));
        assert!(state.direct());
        Ok(())
    }

    #[test]
    fn ordinary_drop_and_lost_recovery_record_still_restore_owned_marker(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings::default())?;
        let lease = f.begin()?;
        fs::remove_file(f.journal())?;
        drop(lease);
        assert!(
            f.backend().read()?.direct(),
            "in-memory ownership survives journal deletion"
        );
        Ok(())
    }

    #[test]
    fn malformed_recovery_record_is_not_followed_or_overwritten(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings::default())?;
        let record = RecoveryRecord {
            version: 1,
            scope: SCOPE.into(),
            marker: "https://other.invalid/pac".into(),
            previous_pac_flag_present: false,
        };
        let mut invalid = tempfile::NamedTempFile::new_in(&f.directory)?;
        serde_json::to_writer(invalid.as_file_mut(), &record)?;
        invalid.persist(f.journal())?;
        assert!(f.store()?.recover(&mut f.backend()).is_err());
        assert!(f.journal().exists());
        assert_eq!(f.backend().read()?.applied, 0);
        Ok(())
    }
    struct FixtureProcess(Child);
    impl Drop for FixtureProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn start_guardian(f: &Fixture) -> Result<FixtureProcess, Box<dyn std::error::Error>> {
        let mut child = FixtureProcess(
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "system_proxy_lease::tests::guardian_process_fixture",
                    "--ignored",
                    "--nocapture",
                ])
                .env("AGENTLINK_SYSTEM_PROXY_TEST_ROOT", &f.root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let stdout = child
            .0
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("fixture stdout"))?;
        let (ready, read) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line == "AGENTLINK_PROXY_FIXTURE_READY" {
                    let _ = ready.try_send(());
                }
            }
        });
        read.recv_timeout(Duration::from_secs(6))?;
        Ok(child)
    }
    #[test]
    #[ignore = "internal subprocess fixture, invoked only by isolated guardian tests"]
    fn guardian_process_fixture() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::var_os("AGENTLINK_SYSTEM_PROXY_TEST_ROOT")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("missing fixture root"))?;
        let lease = SystemProxyLease::begin(
            FakeBackend {
                file: root.join("settings.fixture.json"),
            },
            ProxyJournal::open(&root.join("lease"))?,
            PacMarker::parse(MARKER)?,
        )?;
        println!("AGENTLINK_PROXY_FIXTURE_READY");
        io::stdout().flush()?;
        lease.supervise(io::stdin(), Duration::from_secs(3))?;
        Ok(())
    }
    #[test]
    fn independent_guardian_restores_on_owner_pipe_eof_and_recovers_after_guardian_kill(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings::default())?;
        let mut child = start_guardian(&f)?;
        assert_eq!(f.backend().read()?.pac.as_deref(), Some(MARKER));
        assert!(f.journal().exists());
        let mut pipe = child
            .0
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("fixture stdin"))?;
        pipe.write_all(b"H")?;
        drop(pipe); // the same EOF the real guardian observes after owner death
        assert!(child.0.wait()?.success());
        assert!(f.backend().read()?.direct());
        assert!(!f.journal().exists());

        let f = Fixture::new(FakeSettings::default())?;
        let mut child = start_guardian(&f)?;
        assert_eq!(f.backend().read()?.pac.as_deref(), Some(MARKER));
        child.0.kill()?; // simulate abrupt guardian/OS termination; no Drop path
        let _ = child.0.wait()?;
        assert!(f.journal().exists());
        assert_eq!(f.backend().read()?.pac.as_deref(), Some(MARKER));
        let store = f.store()?;
        assert_eq!(
            store.recover(&mut f.backend())?,
            Some(RestoreOutcome::Restored)
        );
        assert_eq!(
            f.backend().read()?.applied,
            1,
            "recovery is never a fresh install"
        );
        assert!(f.backend().read()?.direct());
        assert!(!f.journal().exists());
        Ok(())
    }
    #[test]
    fn independent_guardian_restores_without_owner_heartbeats_even_if_pipe_stays_open(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let f = Fixture::new(FakeSettings::default())?;
        let mut child = start_guardian(&f)?;
        assert_eq!(f.backend().read()?.pac.as_deref(), Some(MARKER));
        let pipe = child
            .0
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("fixture stdin"))?;
        // Keep the pipe open while the (simulated hung) owner stops heartbeats.
        // The helper independently restores on timeout, not an EOF signal.
        assert!(child.0.wait()?.success());
        drop(pipe);
        assert!(f.backend().read()?.direct());
        assert!(!f.journal().exists());
        Ok(())
    }
    #[test]
    fn restores_absent_or_explicitly_disabled_pac_flag_exactly(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for previous in [false, true] {
            let f = Fixture::new(FakeSettings {
                pac_flag_present: previous,
                ..Default::default()
            })?;
            let lease = f.begin()?;
            assert!(f.backend().read()?.pac_flag_present);
            lease.stop()?;
            let state = f.backend().read()?;
            assert!(state.direct());
            assert_eq!(state.pac_flag_present, previous);
        }
        Ok(())
    }
}
