//! Immutable, platform-specific fixed releases. No downloads or mutable state.
use super::{windows_browser_package, windows_cua, Result};
use serde::{Deserialize, Serialize};

// Version records are deliberately immutable and compiled into the host. To
// approve a new artifact, add a verified record at the front; keep the prior
// record to allow explicit local rollback. No mutable online catalog.
pub(super) const MAX_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const CUA_ENTRY: &str = "CuaDriver.app/Contents/MacOS/cua-driver";
const NPM_MIRROR_HOSTS: &[&str] = &["registry.npmmirror.com", "cdn.npmmirror.com"];
const WEBSITE_MIRROR_HOSTS: &[&str] = &["dev.wiblog.cn"];
const MAC_CUA_ARCHIVE_SHA: &str =
    "0506b681f714c0c727137157a58694656a25fbce73f656868e006c4297c06f6f";
/// A mirror is a pinned download of either the upstream original or a
/// platform-specific npm tarball containing the exact upstream executable.
#[derive(Clone, Copy)]
pub(super) struct Mirror {
    pub(super) url: &'static str,
    pub(super) sha: &'static str,
    pub(super) hosts: &'static [&'static str],
    pub(super) npm_entry: Option<&'static str>,
}

#[derive(Clone, Copy)]
pub(super) struct Release {
    pub(super) platform: &'static str,
    pub(super) version: &'static str,
    pub(super) github_url: &'static str,
    pub(super) github_sha: &'static str,
    pub(super) mirror: Option<Mirror>,
    pub(super) entry: &'static str,
    pub(super) entry_sha: &'static str,
    pub(super) license: &'static str,
    pub(super) minimum_host: &'static str,
}
pub(super) const BROWSER_RELEASES: &[Release] = &[Release {
    platform: "darwin-aarch64",
    version: "0.45.1",
    github_url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-darwin-arm64",
    github_sha: "2d066f18d715ef7e89eb5bd4026cd2a266e9532c9e1dcd07fe018bdf87183fc7",
    mirror: Some(Mirror{
        url:"https://registry.npmmirror.com/@agent-browser/cli-darwin-arm64/-/cli-darwin-arm64-0.45.1.tgz",
        sha:"3b7c1c18aaef89fb0f4c0753a175357e7eec76a0b825db81ba573392095a931d",
        hosts:NPM_MIRROR_HOSTS,
        npm_entry:Some("package/bin/agent-browser"),
    }),
    entry: "agent-browser",
    entry_sha: "2d066f18d715ef7e89eb5bd4026cd2a266e9532c9e1dcd07fe018bdf87183fc7",
    license: "Apache-2.0",
    minimum_host: "0.1.1",
}];
pub(super) const WINDOWS_BROWSER_RELEASES: &[Release] = &[Release {
    platform: "windows-x86_64",
    version: "0.45.1",
    github_url: windows_browser_package::URL,
    github_sha: windows_browser_package::SHA,
    mirror: Some(Mirror{
        url:"https://registry.npmmirror.com/@agent-browser/cli-win32-x64-msvc/-/cli-win32-x64-msvc-0.45.1.tgz",
        sha:"9361e7f87a51203a4b6f3c896e91620d34bcca7170650b67d1b64a5c5fbac590",
        hosts:NPM_MIRROR_HOSTS,
        npm_entry:Some("package/bin/agent-browser.exe"),
    }),
    entry: windows_browser_package::ENTRY,
    entry_sha: windows_browser_package::SHA,
    license: "Apache-2.0",
    minimum_host: "0.1.1",
}];
pub(super) const WINDOWS_CUA_RELEASES: &[Release] = &[Release {
    platform: "windows-x86_64",
    version: windows_cua::VERSION,
    github_url: windows_cua::URL,
    github_sha: windows_cua::ARCHIVE_SHA256,
    mirror:Some(Mirror{
        url:"https://dev.wiblog.cn/plugins/cua-driver/0.87.0/cua-driver-rs-0.87.0-windows-x86_64-cli.zip",
        sha:windows_cua::ARCHIVE_SHA256,
        hosts:WEBSITE_MIRROR_HOSTS,
        npm_entry:None,
    }),
    entry: windows_cua::ENTRY,
    entry_sha: windows_cua::ENTRY_SHA256,
    license: "MIT / upstream third-party notices",
    minimum_host: "0.1.5",
}];
pub(super) const CUA_RELEASES: &[Release] = &[Release {
    platform: "darwin-aarch64",
    version: "0.87.0",
    github_url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.87.0/cua-driver-rs-0.87.0-darwin-arm64-cli.tar.gz",
    github_sha: MAC_CUA_ARCHIVE_SHA,
    mirror:Some(Mirror{
        url:"https://dev.wiblog.cn/plugins/cua-driver/0.87.0/cua-driver-rs-0.87.0-darwin-arm64-cli.tar.gz",
        sha:MAC_CUA_ARCHIVE_SHA,
        hosts:WEBSITE_MIRROR_HOSTS,
        npm_entry:None,
    }),
    entry: CUA_ENTRY,
    entry_sha: "6425841f2d00e10da6b3967047ccf2f369b9c93947faa0ebcf3de8b7a10764af",
    license: "MIT / upstream third-party notices",
    minimum_host: "0.1.1",
}];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PluginId {
    AgentBrowser,
    CuaDriver,
}
impl PluginId {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::AgentBrowser => "agent-browser",
            Self::CuaDriver => "cua-driver",
        }
    }
    pub(super) fn releases(self) -> &'static [Release] {
        match self {
            Self::AgentBrowser if self.unsigned_windows_browser() => WINDOWS_BROWSER_RELEASES,
            Self::AgentBrowser => BROWSER_RELEASES,
            Self::CuaDriver if cfg!(all(windows, target_arch = "x86_64")) => WINDOWS_CUA_RELEASES,
            Self::CuaDriver => CUA_RELEASES,
        }
    }
    pub(super) fn latest(self) -> Release {
        self.releases()[0]
    }
    pub(super) fn release(self, version: &str) -> Result<Release> {
        self.releases()
            .iter()
            .copied()
            .find(|r| r.version == version)
            .ok_or_else(|| "插件版本未在当前受信记录中".into())
    }
    pub(super) fn admitted(self) -> bool {
        cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        )) && semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .ok()
            .zip(semver::Version::parse(self.latest().minimum_host).ok())
            .is_some_and(|(host, minimum)| host >= minimum)
    }
    pub(super) fn unsigned_windows_browser(self) -> bool {
        self == Self::AgentBrowser && cfg!(all(target_os = "windows", target_arch = "x86_64"))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Auto,
    Github,
    Mirror,
}
