//! Owner-local, automatically unlocked encrypted SQLite credential vault.
//! The 256-bit random master key is a separate private file; the database,
//! journal and backups contain authenticated ciphertext only. A full profile
//! copy including the key is intentionally NOT protected against its recipient.
use agentlink_domain::{DomainError, ErrorCode};
use rand::{rngs::OsRng, RngCore};
use ring::{aead, hmac};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    process::CommandExt,
};

const KEY_FILE: &str = "master.key";
const DB_FILE: &str = "credentials.sqlite3";
const LOCK_FILE: &str = "initialize.lock";
// Existing encrypted-vault format and cryptographic domains are not branding.
const MAGIC: &[u8] = b"DevBridge encrypted SQLite credential vault v1";
const MAX_RECORD: usize = 64 * 1024;
const NONCE_LEN: usize = 12;
const FORMAT_VERSION: i32 = 1;
static DEFAULT_VAULT: OnceLock<Mutex<Option<Arc<Vault>>>> = OnceLock::new();

fn unavailable(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::Unauthenticated, message)
}
fn unsafe_path() -> DomainError {
    unavailable("本机加密凭据库目录或文件权限不安全；拒绝明文回退")
}
fn corrupt() -> DomainError {
    unavailable("加密凭据库无法验证，密钥缺失或数据损坏；不会自动重建设备身份")
}
fn storage(_: rusqlite::Error) -> DomainError {
    unavailable("无法访问加密 SQLite 凭据库；未使用明文存储")
}
fn random<T: AsMut<[u8]>>(mut bytes: T) -> Result<T, DomainError> {
    OsRng
        .try_fill_bytes(bytes.as_mut())
        .map_err(|_| unavailable("系统随机数不可用"))?;
    Ok(bytes)
}

pub(crate) fn default_vault() -> Result<Arc<Vault>, DomainError> {
    let mut guard = DEFAULT_VAULT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| unsafe_path())?;
    if let Some(vault) = guard.as_ref() {
        // Pin the already-authenticated vault for this process; do not run
        // repeated Windows ACL subprocesses or ever switch to a new identity.
        if !crate::local_paths::is_credential_candidate(&vault.root) {
            return Err(unsafe_path());
        }
        return Ok(vault.clone());
    }
    let vault = crate::local_paths::with_prepared_profile(|paths| {
        let vault = Arc::new(Vault::open(paths.credential_root.clone())?);
        paths.record_vault_initialized()?;
        Ok(vault)
    })?;
    *guard = Some(vault.clone());
    Ok(vault)
}

pub(crate) fn safe_metadata(path: &Path, directory: bool) -> Result<(), DomainError> {
    let m = fs::symlink_metadata(path).map_err(|_| unsafe_path())?;
    if m.file_type().is_symlink() || (directory && !m.is_dir()) || (!directory && !m.is_file()) {
        return Err(unsafe_path());
    }
    #[cfg(unix)]
    if m.uid() != nix::unistd::geteuid().as_raw()
        || m.mode() & 0o7777 != if directory { 0o700 } else { 0o600 }
        || (!directory && m.nlink() != 1)
    {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    if m.file_attributes() & 0x400 != 0 {
        return Err(unsafe_path());
    }
    Ok(())
}

// Windows has no std::fs owner ACL API. Use the native Windows ACL API through
// the built-in PowerShell host with a fixed script; the path is an environment
// value, never interpolated, and keys/credentials are never sent to PowerShell.
// New directories are restricted before writing anything; an existing unsafe
// directory/file is rejected rather than silently altering another ACL.
#[cfg(windows)]
pub(crate) fn windows_acl(path: &Path, restrict: bool) -> Result<(), DomainError> {
    let script = r#"$ErrorActionPreference='Stop'; $p=$env:AGENTLINK_PRIVATE_ACL_PATH; if($p.StartsWith('\\?\')){$p=$p.Substring(4)}; $sid=[System.Security.Principal.WindowsIdentity]::GetCurrent().User; $allowed=@($sid.Value,'S-1-5-18','S-1-5-32-544'); $acl=Get-Acl -LiteralPath $p; if($acl.GetOwner([System.Security.Principal.SecurityIdentifier]).Value -ne $sid.Value){throw 'owner'}; if($env:AGENTLINK_PRIVATE_ACL_RESTRICT -eq '1'){ $acl.SetAccessRuleProtection($true,$false); foreach($r in @($acl.GetAccessRules($true,$false,[System.Security.Principal.SecurityIdentifier]))){$acl.RemoveAccessRuleAll($r)}; $rule=[System.Security.AccessControl.FileSystemAccessRule]::new($sid,[System.Security.AccessControl.FileSystemRights]::FullControl,([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),[System.Security.AccessControl.PropagationFlags]::None,[System.Security.AccessControl.AccessControlType]::Allow); $acl.AddAccessRule($rule); Set-Acl -LiteralPath $p -AclObject $acl; $acl=Get-Acl -LiteralPath $p }; function Check-PrivateAcl($target){$a=Get-Acl -LiteralPath $target; if($a.GetOwner([System.Security.Principal.SecurityIdentifier]).Value -ne $sid.Value){throw 'owner'}; foreach($r in $a.GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier])){if($r.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and $allowed -notcontains $r.IdentityReference.Value){throw 'unsafe rule'}}}; Check-PrivateAcl $p; foreach($name in @('initialize.lock','master.key','credentials.sqlite3')){$f=Join-Path $p $name;if(Test-Path -LiteralPath $f){Check-PrivateAcl $f}}"#;
    let system = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .ok_or_else(unsafe_path)?;
    let powershell = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut child = std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("AGENTLINK_PRIVATE_ACL_PATH", path)
        .env(
            "AGENTLINK_PRIVATE_ACL_RESTRICT",
            if restrict { "1" } else { "0" },
        )
        .creation_flags(0x08000000)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| unsafe_path())?;
    for _ in 0..160 {
        if let Some(status) = child.try_wait().map_err(|_| unsafe_path())? {
            return if status.success() {
                Ok(())
            } else {
                Err(unsafe_path())
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(unavailable("无法确认本机凭据目录 ACL"))
}
#[cfg(unix)]
fn trusted_ancestors(path: &Path) -> Result<(), DomainError> {
    let uid = nix::unistd::geteuid().as_raw();
    for path in path.ancestors() {
        let m = fs::symlink_metadata(path).map_err(|_| unsafe_path())?;
        if !m.is_dir()
            || (m.uid() != 0 && m.uid() != uid)
            || (m.mode() & 0o022 != 0 && !(m.uid() == 0 && m.mode() & 0o1000 != 0))
        {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

pub(crate) fn init_dir(root: &Path) -> Result<(), DomainError> {
    #[cfg(unix)]
    trusted_ancestors(root.parent().ok_or_else(unsafe_path)?)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    let created = match builder.create(root) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => return Err(unsafe_path()),
    };
    safe_metadata(root, true)?;
    #[cfg(windows)]
    windows_acl(root, created)?;
    #[cfg(unix)]
    let _ = created;
    Ok(())
}
pub(crate) fn open_private(path: &Path, create: bool) -> Result<File, DomainError> {
    if !create {
        safe_metadata(path, false)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(create);
    #[cfg(unix)]
    opts.mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    #[cfg(windows)]
    opts.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    let f = opts.open(path).map_err(|_| unsafe_path())?;
    safe_metadata(path, false)?;
    let opened = f.metadata().map_err(|_| unsafe_path())?;
    if !opened.is_file() {
        return Err(unsafe_path());
    }
    #[cfg(unix)]
    {
        let after = fs::symlink_metadata(path).map_err(|_| unsafe_path())?;
        if opened.ino() != after.ino()
            || opened.dev() != after.dev()
            || opened.uid() != nix::unistd::geteuid().as_raw()
            || opened.mode() & 0o7777 != 0o600
            || opened.nlink() != 1
        {
            return Err(unsafe_path());
        }
    }
    #[cfg(windows)]
    if opened.file_attributes() & 0x400 != 0 {
        return Err(unsafe_path());
    }
    Ok(f)
}
fn exists(path: &Path) -> Result<bool, DomainError> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            safe_metadata(path, false)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(unsafe_path()),
    }
}
fn init_lock(root: &Path) -> Result<File, DomainError> {
    let path = root.join(LOCK_FILE);
    let file = match open_private(&path, true) {
        Ok(f) => f,
        Err(_) if exists(&path)? => open_private(&path, false)?,
        Err(e) => return Err(e),
    };
    // Bound init contention; never wait forever behind an abandoned process.
    for _ in 0..100 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err(unsafe_path()),
        }
    }
    Err(unavailable("加密凭据库初始化正在运行，请稍后重试"))
}

pub(crate) struct Vault {
    root: PathBuf,
    key: Zeroizing<[u8; 32]>,
}
impl Vault {
    fn open(root: PathBuf) -> Result<Self, DomainError> {
        // Canonicalize the parent, not the target itself; links at the vault boundary are rejected.
        #[cfg(unix)]
        let root = root
            .parent()
            .ok_or_else(unsafe_path)?
            .canonicalize()
            .map_err(|_| unsafe_path())?
            .join(root.file_name().ok_or_else(unsafe_path)?);
        init_dir(&root)?;
        let _lock = init_lock(&root)?;
        let key_file = root.join(KEY_FILE);
        let db = root.join(DB_FILE);
        let key_exists = exists(&key_file)?;
        let db_exists = exists(&db)?;
        let fresh = !key_exists && !db_exists;
        if key_exists != db_exists {
            return Err(corrupt());
        }
        let key = if fresh {
            let key = Zeroizing::new(random([0u8; 32])?);
            let mut f = open_private(&key_file, true)?;
            f.write_all(&*key)
                .and_then(|_| f.sync_all())
                .map_err(|_| corrupt())?;
            let f = open_private(&db, true)?;
            f.sync_all().map_err(|_| corrupt())?;
            key
        } else {
            let mut f = open_private(&key_file, false)?;
            let mut key = Zeroizing::new([0u8; 32]);
            f.read_exact(&mut *key).map_err(|_| corrupt())?;
            if f.read(&mut [0u8; 1]).map_err(|_| corrupt())? != 0 {
                return Err(corrupt());
            }
            key
        };
        let vault = Self { root, key };
        let mut conn = vault.connection()?;
        if fresh {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            tx.execute_batch("CREATE TABLE vault_meta (id INTEGER PRIMARY KEY CHECK(id=1),version INTEGER NOT NULL, verification BLOB NOT NULL); CREATE TABLE credentials (id BLOB PRIMARY KEY CHECK(length(id)=32), sealed BLOB NOT NULL) WITHOUT ROWID; PRAGMA user_version=1;").map_err(storage)?;
            tx.execute(
                "INSERT INTO vault_meta VALUES(1,?1,?2)",
                params![FORMAT_VERSION, vault.seal(MAGIC, MAGIC)?],
            )
            .map_err(storage)?;
            tx.commit().map_err(storage)?;
            #[cfg(unix)]
            File::open(&vault.root)
                .and_then(|dir| dir.sync_all())
                .map_err(|_| corrupt())?;
        }
        vault.verify(&conn)?;
        Ok(vault)
    }
    fn connection(&self) -> Result<Connection, DomainError> {
        safe_metadata(&self.root, true)?;
        #[cfg(unix)]
        trusted_ancestors(self.root.parent().ok_or_else(unsafe_path)?)?;
        let mut f = open_private(&self.root.join(KEY_FILE), false)?;
        let mut current = Zeroizing::new([0u8; 32]);
        f.read_exact(&mut *current).map_err(|_| corrupt())?;
        if *current != *self.key || f.read(&mut [0u8; 1]).map_err(|_| corrupt())? != 0 {
            return Err(corrupt());
        }
        let db = self.root.join(DB_FILE);
        safe_metadata(&db, false)?;
        let conn = Connection::open_with_flags(
            &db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage)?;
        conn.busy_timeout(Duration::from_secs(3)).map_err(storage)?;
        // Rollback journal contains only encrypted values. Do not use shared-cache mode.
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
        )
        .map_err(storage)?;
        Ok(conn)
    }
    fn verify(&self, conn: &Connection) -> Result<(), DomainError> {
        let (version, verification): (i32, Vec<u8>) = conn
            .query_row(
                "SELECT version,verification FROM vault_meta WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| corrupt())?;
        if version != FORMAT_VERSION || *self.open_seal(&verification, MAGIC)? != MAGIC {
            return Err(corrupt());
        }
        Ok(())
    }
    fn subkey(&self, label: &[u8]) -> Zeroizing<[u8; 32]> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &*self.key);
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(hmac::sign(&key, label).as_ref());
        out
    }
    fn name(&self, service: &str, account: &str, kind: &str) -> Result<[u8; 32], DomainError> {
        if [service, account, kind]
            .iter()
            .any(|s| s.is_empty() || s.len() > 4096)
        {
            return Err(DomainError::invalid_argument("无效的凭据名称"));
        }
        let index = self.subkey(b"devbridge-sqlite-index-key-v1");
        let key = hmac::Key::new(hmac::HMAC_SHA256, &*index);
        let mut context = hmac::Context::with_key(&key);
        context.update(b"devbridge-sqlite-record-index-v1");
        for part in [service, account, kind] {
            context.update(&(part.len() as u32).to_le_bytes());
            context.update(part.as_bytes());
        }
        let mut id = [0; 32];
        id.copy_from_slice(context.sign().as_ref());
        Ok(id)
    }
    fn seal(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, DomainError> {
        if plain.len() > MAX_RECORD {
            return Err(DomainError::invalid_argument("凭据超过大小上限"));
        }
        let encryption = self.subkey(b"devbridge-sqlite-encryption-key-v1");
        let key = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &*encryption).map_err(|_| corrupt())?,
        );
        let nonce = random([0u8; NONCE_LEN])?;
        let mut body = Zeroizing::new(plain.to_vec());
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            &mut *body,
        )
        .map_err(|_| corrupt())?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&body);
        Ok(sealed)
    }
    fn open_seal(&self, sealed: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, DomainError> {
        if sealed.len() < NONCE_LEN + 16 || sealed.len() > MAX_RECORD + NONCE_LEN + 16 {
            return Err(corrupt());
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| corrupt())?;
        let encryption = self.subkey(b"devbridge-sqlite-encryption-key-v1");
        let key = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &*encryption).map_err(|_| corrupt())?,
        );
        let mut body = Zeroizing::new(body.to_vec());
        let len = key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut body,
            )
            .map_err(|_| corrupt())?
            .len();
        body.truncate(len);
        Ok(body)
    }
    fn read_row(
        &self,
        conn: &Connection,
        id: &[u8; 32],
    ) -> Result<Option<Zeroizing<String>>, DomainError> {
        let sealed: Option<Vec<u8>> = conn
            .query_row(
                "SELECT sealed FROM credentials WHERE id=?1",
                params![id.as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        sealed
            .map(|s| {
                let plain = self.open_seal(&s, id)?;
                std::str::from_utf8(&plain)
                    .map(|s| Zeroizing::new(s.to_owned()))
                    .map_err(|_| corrupt())
            })
            .transpose()
    }
    pub(crate) fn read(
        &self,
        service: &str,
        account: &str,
        kind: &str,
    ) -> Result<Option<Zeroizing<String>>, DomainError> {
        let id = self.name(service, account, kind)?;
        let conn = self.connection()?;
        self.verify(&conn)?;
        self.read_row(&conn, &id)
    }
    pub(crate) fn write(
        &self,
        service: &str,
        account: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), DomainError> {
        let id = self.name(service, account, kind)?;
        let conn = self.connection()?;
        self.verify(&conn)?;
        let sealed = self.seal(value.as_bytes(), &id)?;
        conn.execute("INSERT INTO credentials(id,sealed) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET sealed=excluded.sealed",params![id.as_slice(),sealed]).map_err(storage)?;
        Ok(())
    }
    pub(crate) fn delete(
        &self,
        service: &str,
        account: &str,
        kind: &str,
    ) -> Result<(), DomainError> {
        let id = self.name(service, account, kind)?;
        let conn = self.connection()?;
        self.verify(&conn)?;
        conn.execute(
            "DELETE FROM credentials WHERE id=?1",
            params![id.as_slice()],
        )
        .map_err(storage)?;
        Ok(())
    }
    pub(crate) fn read_or_create<F>(
        &self,
        service: &str,
        account: &str,
        kind: &str,
        generate: F,
    ) -> Result<Zeroizing<String>, DomainError>
    where
        F: FnOnce() -> Result<Zeroizing<String>, DomainError>,
    {
        let id = self.name(service, account, kind)?;
        let mut conn = self.connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        self.verify(&tx)?;
        if let Some(value) = self.read_row(&tx, &id)? {
            tx.commit().map_err(storage)?;
            return Ok(value);
        }
        let value = generate()?;
        tx.execute(
            "INSERT INTO credentials(id,sealed) VALUES(?1,?2)",
            params![id.as_slice(), self.seal(value.as_bytes(), &id)?],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_records_persist_tampering_and_missing_key_fail_closed() -> Result<(), DomainError>
    {
        let dir = tempfile::tempdir().map_err(|_| unsafe_path())?;
        let root = dir.path().join("vault");
        let v = Vault::open(root.clone())?;
        let secret = "fixture-private-never-plaintext-123456789";
        v.write("fixture", "account", "secret", secret)?;
        assert_eq!(
            v.read("fixture", "account", "secret")?
                .as_deref()
                .map(String::as_str),
            Some(secret)
        );
        let raw = fs::read(root.join(DB_FILE)).map_err(|_| corrupt())?;
        assert!(!raw.windows(secret.len()).any(|w| w == secret.as_bytes()));
        assert!(!raw.windows(7).any(|w| w == b"account"));
        drop(v);
        let v = Vault::open(root.clone())?;
        assert_eq!(
            v.read("fixture", "account", "secret")?
                .as_deref()
                .map(String::as_str),
            Some(secret)
        );
        let conn = v.connection()?;
        conn.execute("UPDATE credentials SET sealed=zeroblob(48)", [])
            .map_err(storage)?;
        assert!(v.read("fixture", "account", "secret").is_err());
        drop(conn);
        drop(v);
        fs::remove_file(root.join(KEY_FILE)).map_err(|_| corrupt())?;
        assert!(Vault::open(root.clone()).is_err());
        assert!(!root.join(KEY_FILE).exists());
        Ok(())
    }
    #[test]
    fn repeated_and_concurrent_identity_creation_is_atomic() -> Result<(), DomainError> {
        let dir = tempfile::tempdir().map_err(|_| unsafe_path())?;
        let root = dir.path().join("vault");
        let vault = Arc::new(Vault::open(root)?);
        let a = vault.clone();
        let b = vault.clone();
        let (x, y) = std::thread::scope(|s| {
            let x = s.spawn(move || {
                a.read_or_create("test", "same", "identity", || {
                    Ok(Zeroizing::new("one".into()))
                })
            });
            let y = s.spawn(move || {
                b.read_or_create("test", "same", "identity", || {
                    Ok(Zeroizing::new("two".into()))
                })
            });
            (x.join(), y.join())
        });
        let x = x.map_err(|_| corrupt())??;
        let y = y.map_err(|_| corrupt())??;
        assert_eq!(*x, *y);
        vault.delete("test", "same", "identity")?;
        assert!(vault.read("test", "same", "identity")?.is_none());
        Ok(())
    }
    #[test]
    fn record_swap_or_wrong_master_key_cannot_be_decrypted() -> Result<(), DomainError> {
        let dir = tempfile::tempdir().map_err(|_| unsafe_path())?;
        let root = dir.path().join("vault");
        let v = Vault::open(root.clone())?;
        v.write("svc", "one", "secret", "first")?;
        v.write("svc", "two", "secret", "second")?;
        let conn = v.connection()?;
        let first = v.name("svc", "one", "secret")?;
        let second = v.name("svc", "two", "secret")?;
        let sealed: Vec<u8> = conn
            .query_row(
                "SELECT sealed FROM credentials WHERE id=?1",
                params![first.as_slice()],
                |r| r.get(0),
            )
            .map_err(storage)?;
        conn.execute(
            "UPDATE credentials SET sealed=?1 WHERE id=?2",
            params![sealed, second.as_slice()],
        )
        .map_err(storage)?;
        assert!(v.read("svc", "two", "secret").is_err());
        assert_eq!(
            v.read("svc", "one", "secret")?
                .as_deref()
                .map(String::as_str),
            Some("first")
        );
        drop(conn);
        drop(v);
        fs::write(root.join(KEY_FILE), [9u8; 32]).map_err(|_| corrupt())?;
        assert!(Vault::open(root).is_err());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn rejects_broad_file_modes_symlinks_and_missing_database() -> Result<(), DomainError> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().map_err(|_| unsafe_path())?;
        let root = dir.path().join("vault");
        let v = Vault::open(root.clone())?;
        let key = root.join(KEY_FILE);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).map_err(|_| unsafe_path())?;
        assert!(v.read("a", "b", "secret").is_err());
        assert!(Vault::open(root.clone()).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).map_err(|_| unsafe_path())?;
        drop(v);
        let link = dir.path().join("symlink");
        symlink(&root, &link).map_err(|_| unsafe_path())?;
        assert!(Vault::open(link).is_err());
        fs::remove_file(root.join(DB_FILE)).map_err(|_| corrupt())?;
        assert!(Vault::open(root.clone()).is_err());
        assert!(!root.join(DB_FILE).exists());
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn windows_extended_length_path_acl_check_succeeds() -> Result<(), DomainError> {
        let dir = tempfile::tempdir().map_err(|_| unsafe_path())?;
        let extended = PathBuf::from(format!(r"\\?\{}", dir.path().join("vault").display()));
        init_dir(&extended)?;
        windows_acl(&extended, false)?;
        Ok(())
    }
}
