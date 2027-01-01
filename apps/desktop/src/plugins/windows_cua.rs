//! One immutable official Windows x64 slim ZIP. This is not a general archive
//! installer: first authenticate ALL original archive bytes; extract only the four
//! compile-time approved deflate slices, then independently check each output.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::Path,
};
type Result<T> = std::result::Result<T, String>;
pub(super) const ENTRY: &str = "cua-driver.exe";
pub(super) const VERSION: &str = "0.87.0";
pub(super) const URL:&str="https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.87.0/cua-driver-rs-0.87.0-windows-x86_64-cli.zip";
pub(super) const ARCHIVE_SHA256: &str =
    "3318de3886c23a0724a31b163daf24260e8ccce78384299cb0e58ad6ea4bd03b";
pub(super) const ENTRY_SHA256: &str =
    "4b90fd6bd42090d3fe168d0f9831f43144c51302d6c60ddf6b0054be649f9d57";
const ARCHIVE_BYTES: u64 = 18_323_680;
struct Member {
    name: &'static str,
    offset: u64,
    compressed: u64,
    size: u64,
    sha: &'static str,
    cert_offset: Option<u32>,
}
const FILES: &[Member] = &[
    Member {
        name: "cua-driver-uia.exe",
        offset: 88,
        compressed: 6_709_832,
        size: 17_894_224,
        sha: "039db14a93a26e1abac08bfb508b830bbf52dfe703399884ea2572266057c1d8",
        cert_offset: Some(17_878_528),
    },
    Member {
        name: ENTRY,
        offset: 6_710_004,
        compressed: 11_607_138,
        size: 30_275_408,
        sha: ENTRY_SHA256,
        cert_offset: Some(30_259_712),
    },
    Member {
        name: "LICENSE",
        offset: 18_317_219,
        compressed: 650,
        size: 1_090,
        sha: "d0a32419a44fa38d5023d1431dfcbedd1457eb5e7b2e6c7c87ca064facb41b41",
        cert_offset: None,
    },
    Member {
        name: "THIRD_PARTY_NOTICES.md",
        offset: 18_317_961,
        compressed: 5_292,
        size: 18_529,
        sha: "68794ba6b48078f50139d264180122662c112c684e0d4e819a952ea7b7e842ff",
        cert_offset: None,
    },
];
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn private(path: &Path) -> Result<()> {
    agentlink_storage::verify_private_directory(path).map_err(err)
}
fn anchor(path: &Path) -> Result<&Path> {
    path.parent()
        .ok_or_else(|| "Windows Cua 路径无效".to_owned())
}
fn open(path: &Path) -> Result<File> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("Windows Cua 文件不是普通文件".into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000).share_mode(1);
    }
    let f = opts.open(path).map_err(err)?;
    agentlink_storage::verify_private_file(&f).map_err(err)?;
    Ok(f)
}
fn exact(f: &mut File, size: u64, sha: &str) -> Result<()> {
    if f.metadata().map_err(err)?.len() != size {
        return Err("Windows Cua 文件大小不正确".into());
    }
    f.rewind().map_err(err)?;
    let mut digest = Sha256::new();
    let bytes = std::io::copy(&mut f.take(size + 1), &mut digest).map_err(err)?;
    if bytes != size || format!("{:x}", digest.finalize()) != sha {
        return Err("Windows Cua 原始文件摘要不匹配".into());
    }
    Ok(())
}
fn validate_pe(f: &mut File, cert: u32) -> Result<()> {
    fn read<const N: usize>(f: &mut File, at: u64) -> Result<[u8; N]> {
        f.seek(SeekFrom::Start(at)).map_err(err)?;
        let mut b = [0; N];
        f.read_exact(&mut b).map_err(err)?;
        Ok(b)
    }
    if read::<2>(f, 0)? != *b"MZ" {
        return Err("Windows Cua PE 格式错误".into());
    }
    let pe = u64::from(u32::from_le_bytes(read(f, 0x3c)?));
    if !(64..=4096).contains(&pe)
        || read::<4>(f, pe)? != *b"PE\0\0"
        || u16::from_le_bytes(read(f, pe + 4)?) != 0x8664
        || u16::from_le_bytes(read(f, pe + 24)?) != 0x20b
    {
        return Err("Windows Cua 不是 AMD64 原生程序".into());
    }
    let dir = pe + 24 + 112 + 32;
    if u32::from_le_bytes(read(f, dir)?) != cert
        || u32::from_le_bytes(read(f, dir + 4)?) != 15_696
        || u16::from_le_bytes(read(f, u64::from(cert) + 4)?) != 0x200
        || u16::from_le_bytes(read(f, u64::from(cert) + 6)?) != 2
    {
        return Err("Windows Cua 缺少固定 Authenticode 签名表".into());
    }
    Ok(())
}
pub(super) fn extract(archive: &Path, dest: &Path) -> Result<()> {
    private(dest)?;
    if fs::read_dir(dest).map_err(err)?.next().is_some() {
        return Err("Windows Cua 必须解包到新的私有空目录".into());
    }
    private(anchor(archive)?)?;
    let mut source = open(archive)?;
    exact(&mut source, ARCHIVE_BYTES, ARCHIVE_SHA256)?;
    for m in FILES {
        source.seek(SeekFrom::Start(m.offset)).map_err(err)?;
        let stream = flate2::read::DeflateDecoder::new((&mut source).take(m.compressed));
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut output = opts.open(dest.join(m.name)).map_err(err)?;
        agentlink_storage::verify_private_file(&output).map_err(err)?;
        let n = std::io::copy(&mut stream.take(m.size + 1), &mut output).map_err(err)?;
        if n != m.size {
            return Err("Windows Cua 成员解压大小不正确".into());
        }
        output.sync_all().map_err(err)?;
    }
    verify_files(&dest.join(ENTRY))
}
/// Keep both selected executable images read-locked through the driver/helper lifetime.
#[cfg(windows)]
pub(super) fn hold_executables(entry: &Path) -> Result<[File; 2]> {
    Ok([
        open(entry)?,
        open(&anchor(entry)?.join("cua-driver-uia.exe"))?,
    ])
}
pub(super) fn verify_files(entry: &Path) -> Result<()> {
    if entry.file_name().and_then(|n| n.to_str()) != Some(ENTRY) {
        return Err("意外的 Windows Cua 入口".into());
    }
    let dir = anchor(entry)?;
    private(dir)?;
    let mut names = BTreeSet::new();
    for x in fs::read_dir(dir).map_err(err)? {
        let n = x
            .map_err(err)?
            .file_name()
            .into_string()
            .map_err(|_| "Windows Cua 成员名称错误")?;
        if !FILES.iter().any(|m| m.name == n) || !names.insert(n) {
            return Err("Windows Cua 安装目录含未批准成员".into());
        }
    }
    if names.len() != FILES.len() {
        return Err("Windows Cua 入口、UIA helper 或许可证不完整".into());
    }
    for m in FILES {
        let mut f = open(&dir.join(m.name))?;
        exact(&mut f, m.size, m.sha)?;
        if let Some(cert) = m.cert_offset {
            validate_pe(&mut f, cert)?;
        }
    }
    Ok(())
}
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) async fn verify_signatures(entry: &Path, private_work: &Path) -> Result<()> {
    windows_host::verify_signatures(entry, private_work).await
}
#[cfg(windows)]
pub(super) async fn no_managed_process(entry: &Path, dir: &Path) -> Result<()> {
    windows_host::check_absent(entry, dir).await
}
pub(super) async fn probe(entry: &Path, isolated: &Path) -> Result<()> {
    windows_host::probe(entry, isolated).await
}
#[cfg(not(windows))]
mod windows_host {
    use super::*;
    pub(super) async fn verify_signatures(_: &Path, _: &Path) -> Result<()> {
        Err("只有目标 Windows 能验证 Authenticode 系统信任链".into())
    }
    pub(super) async fn probe(_: &Path, _: &Path) -> Result<()> {
        Err("只有目标 Windows 能进行 Cua 原生版本预检".into())
    }
}
#[cfg(windows)]
mod windows_host {
    use super::*;
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        process::Command,
    };
    fn sys() -> Result<PathBuf> {
        let p = fs::canonicalize(
            r"\\?\GLOBALROOT\SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe",
        )
        .map_err(err)?;
        let s = p.to_str().ok_or("系统组件目录无效")?;
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        if s.len() < 3 || !s.as_bytes()[0].is_ascii_alphabetic() || !s[1..].starts_with(r":\") {
            return Err("系统组件目录不可核验".into());
        }
        Ok(PathBuf::from(s))
    }
    async fn call(
        exe: &Path,
        args: &[&str],
        dir: &Path,
        input: Vec<u8>,
        shell: &Path,
    ) -> Result<Vec<u8>> {
        let ps = shell.parent().ok_or("无效系统路径")?;
        let system = ps.ancestors().nth(2).ok_or("无效系统路径")?;
        let root = system.parent().ok_or("无效系统路径")?;
        let mut child = Command::new(exe)
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("SystemRoot", root)
            .env("windir", root)
            .env("PATH", system)
            .env("PSModulePath", ps.join("Modules"))
            .env("HOME", dir)
            .env("LOCALAPPDATA", dir)
            .env("APPDATA", dir)
            .env("TEMP", dir)
            .env("TMP", dir)
            .env("CUA_DRIVER_RS_HOME", dir)
            .env("CUA_DRIVER_TELEMETRY_HOME", dir)
            .env("CUA_DRIVER_EMBEDDED", "1")
            .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0")
            .env("DO_NOT_TRACK", "1")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(err)?;
        let mut stdin = child.stdin.take().ok_or("探测输入管道缺失")?;
        let mut stdout = child.stdout.take().ok_or("探测输出管道缺失")?.take(4097);
        let r = tokio::time::timeout(Duration::from_secs(12), async {
            stdin.write_all(&input).await.map_err(err)?;
            stdin.shutdown().await.map_err(err)?;
            drop(stdin);
            let mut v = Vec::new();
            stdout.read_to_end(&mut v).await.map_err(err)?;
            if v.len() > 4096 {
                return Err("探测输出超限".to_owned());
            }
            if !child.wait().await.map_err(err)?.success() {
                return Err("Windows Cua 签名或版本验证未通过".into());
            }
            Ok(v)
        })
        .await
        .unwrap_or_else(|_| Err("Windows Cua 签名或版本验证超时".into()));
        if r.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.start_kill();
            tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .map_err(|_| "Windows Cua 探测进程清理未确认")?
                .map_err(err)?;
        }
        r
    }
    pub(super) async fn check_absent(entry: &Path, dir: &Path) -> Result<()> {
        let shell = sys()?;
        // GetProcessesByName uses the system process snapshot. Never inspect
        // command lines or call Stop-Process. An inaccessible candidate blocks.
        let script = r#"
$ErrorActionPreference='Stop'
try {
    $root=[IO.Path]::GetFullPath([string](ConvertFrom-Json -InputObject ([Console]::In.ReadToEnd()))).TrimEnd('\')+'\'
    if ($root.StartsWith('\\?\')) { $root=$root.Substring(4) }
    foreach($name in @('cua-driver','cua-driver-uia')) {
        foreach ($p in [Diagnostics.Process]::GetProcessesByName($name)) {
            try {
                $file=$p.MainModule.FileName
                if (!$file -or ![IO.Path]::IsPathRooted($file)) {exit 2}
                $path=[IO.Path]::GetFullPath($file)
                if ($path.StartsWith('\\?\')) {$path=$path.Substring(4)}
                if ($path.StartsWith($root,[StringComparison]::OrdinalIgnoreCase)) {
                    [Console]::Out.Write('busy'); exit 0
                }
            } finally { $p.Dispose() }
        }
    }
    [Console]::Out.Write('absent');exit 0
} catch {exit 2}
"#;
        if !entry.starts_with(dir) {
            return Err("受管驱动位置不一致".into());
        }
        let canonical = fs::canonicalize(dir).map_err(err)?;
        let output = call(
            &shell,
            &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ],
            dir,
            serde_json::to_vec(&canonical).map_err(err)?,
            &shell,
        )
        .await
        .map_err(|_| "无法核实驱动进程或资源。请关闭本机 CUA 驱动后重试。")?;
        match output.as_slice() {
            b"absent" => Ok(()),
            b"busy" => Err("受管驱动仍在运行。请先结束本机窗口操作，再重试。".into()),
            _ => Err("驱动进程状态未知，未恢复。".into()),
        }
    }
    pub(super) async fn verify_signatures(entry: &Path, private_work: &Path) -> Result<()> {
        let p = entry.to_owned();
        let (shell, dir) = tokio::task::spawn_blocking(move || {
            verify_files(&p)?;
            Ok::<_, String>((sys()?, anchor(&p)?.to_owned()))
        })
        .await
        .map_err(err)??;
        let scratch = tempfile::Builder::new()
            .prefix("cua-trust-")
            .tempdir_in(private_work)
            .map_err(err)?;
        private(scratch.path())?;
        let data = serde_json::to_vec(&dir).map_err(err)?;
        let v = call(
            &shell,
            &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("windows_cua_verify.ps1"),
            ],
            scratch.path(),
            data,
            &shell,
        )
        .await?;
        scratch.close().map_err(err)?;
        if v != b"trusted-cua-pair" {
            return Err("Windows 本机未验证 Cua 的两个签名".into());
        }
        Ok(())
    }
    pub(super) async fn probe(entry: &Path, isolated: &Path) -> Result<()> {
        let _images = hold_executables(entry)?;
        verify_signatures(entry, isolated).await?;
        let d = isolated.to_owned();
        let shell = tokio::task::spawn_blocking(move || {
            private(&d)?;
            sys()
        })
        .await
        .map_err(err)??;
        // No User Interface Access helper, daemon, screenshot, keystroke or
        // remote action is launched by a version probe.
        let v = call(entry, &["--version"], isolated, Vec::new(), &shell).await?;
        if std::str::from_utf8(&v).map(str::trim) != Ok("cua-driver 0.87.0") {
            return Err("Windows Cua 版本响应不符".into());
        }
        Ok(())
    }
}
