# Build and exercise the exact NSIS installer on an ephemeral Windows runner.
# Only the public update key is used; this candidate is NOT a signed release.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (Join-Path $PSScriptRoot '../..')
$root = (Get-Location).Path
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:GITHUB_EVENT_NAME -ne 'workflow_dispatch' -or $env:GITHUB_REF -ne 'refs/heads/main' -or $env:GITHUB_REPOSITORY -ne 'weimin96/agent-link') { throw 'Expected reviewed main on a GitHub-hosted Windows runner' }
if ((git rev-parse HEAD) -ne $env:AGENTLINK_WINDOWS_ARTIFACT_COMMIT -or $env:GITHUB_SHA -ne $env:AGENTLINK_WINDOWS_ARTIFACT_COMMIT) { throw 'Unexpected source commit' }
python scripts/release/version.py $env:AGENTLINK_WINDOWS_ARTIFACT_VERSION
if ((rustc -vV | Out-String) -notmatch 'host: x86_64-pc-windows-msvc') { throw 'Expected native Windows x64 MSVC' }
$key = $env:AGENTLINK_UPDATE_PUBLIC_KEY
if (-not $key -or -not [Convert]::FromBase64String($key).Length -or $env:AGENTLINK_UPDATE_ENDPOINT -notmatch '^https://[^/]+/updates/latest\.json$') { throw 'Missing public update configuration' }
if ($env:TAURI_SIGNING_PRIVATE_KEY -or $env:TAURI_SIGNING_PRIVATE_KEY_PATH -or $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) { throw 'Never supply updater signing credentials here' }
$env:CARGO_TARGET_DIR = (python scripts/worktree-build.py target).Trim()
$env:CARGO_BUILD_TARGET_DIR = $env:CARGO_TARGET_DIR
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$target = Join-Path $env:CARGO_TARGET_DIR 'release'
$tauri = Join-Path $root 'frontend/node_modules/.bin/tauri.CMD'
$out = New-Item -ItemType Directory (Join-Path $root 'release-output')
$env:VITE_AGENTLINK_BUNDLED_TOOLS = '1'
$config = @{ bundle = @{active=$true; createUpdaterArtifacts=$false}; plugins = @{updater=@{pubkey=$key; endpoints=@($env:AGENTLINK_UPDATE_ENDPOINT)}} }
$configPath = Join-Path $env:RUNNER_TEMP 'desktop-candidate.json'
$config | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM $configPath
$phase = [System.Diagnostics.Stopwatch]::StartNew()
cargo build --release --locked -p agentlink-cli --bins
python scripts/release/bundled-tools.py stage
Write-Host ("AgentLink build timing: sidecar freshness + staging = {0:N1}s" -f $phase.Elapsed.TotalSeconds)
$phase.Restart()
Push-Location apps/desktop
try { & $tauri build --bundles nsis --config tauri.bundle-tools.conf.json --config $configPath -- --locked } finally { Pop-Location }
Write-Host ("AgentLink build timing: Tauri frontend + native compile + bundle = {0:N1}s" -f $phase.Elapsed.TotalSeconds)
$phase.Restart()
$installers = @(Get-ChildItem (Join-Path $target 'bundle/nsis') -Filter '*.exe' -File)
if ($installers.Count -ne 1) { throw 'Expected exactly one installer' }
$setup = Join-Path $out.FullName 'AgentLink-setup.exe'
Copy-Item -LiteralPath $installers[0].FullName $setup
$probe = Join-Path $env:RUNNER_TEMP ('agentlink-install-' + [guid]::NewGuid().ToString('N'))
function Get-AgentLinkFixtureUserPath {
  $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
  if (-not $key) { return @{Exists=$false; Raw=$null; Kind=$null} }
  try {
    if ($key.GetValueNames() -notcontains 'Path') { return @{Exists=$false; Raw=$null; Kind=$null} }
    return @{Exists=$true; Raw=$key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames); Kind=$key.GetValueKind('Path')}
  } finally { $key.Dispose() }
}
$beforePath = Get-AgentLinkFixtureUserPath
function Assert-AgentLinkFixtureUserPath {
  $current = Get-AgentLinkFixtureUserPath
  $expected = if ([string]::IsNullOrEmpty($beforePath.Raw)) { $probe } else { $beforePath.Raw + ';' + $probe }
  if ($current.Raw -cne $expected -or ($beforePath.Exists -and $current.Kind -ne $beforePath.Kind)) { throw 'Current-user PATH install/update was not append-only or idempotent' }
}
. (Join-Path $PSScriptRoot "windows-shortcut-fixture.ps1")
$shortcutFixture = New-AgentLinkShortcutFixture $probe
try {
  $p = Start-Process -FilePath $setup -ArgumentList ('/S /D=' + $probe) -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw 'Silent installer failed' }
  python scripts/release/bundled-tools.py installed $probe
  Assert-AgentLinkShortcutFixture $shortcutFixture
  Assert-AgentLinkFixtureUserPath
  # Exercise the real in-place update (no second compilation).
  $p = Start-Process -FilePath $setup -ArgumentList ('/S /UPDATE /D=' + $probe) -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw 'Silent in-place update failed' }
  python scripts/release/bundled-tools.py installed $probe
  Assert-AgentLinkShortcutFixture $shortcutFixture
  Assert-AgentLinkFixtureUserPath
  foreach ($sub in @('host','connect')) {
    $helpText = & (Join-Path $probe 'agentlink.exe') $sub --help | Out-String
    if ($LASTEXITCODE -ne 0 -or $helpText.Contains('--ephemeral-test-identity')) { throw 'Production CLI identity smoke failed' }
  }
  python scripts/verify-mcp-stdio.py (Join-Path $probe 'agentlink-mcp.exe')
  python scripts/release/check-windows-installed-profile.py $probe
} finally {
  try {
    $uninstaller = Join-Path $probe 'uninstall.exe'
    if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
      $p = Start-Process -FilePath $uninstaller -ArgumentList ('/S _?=' + $probe) -Wait -PassThru
      if ($p.ExitCode -ne 0) { throw 'Fixture uninstall failed' }
      Assert-AgentLinkShortcutUninstalled $shortcutFixture
      $afterPath = Get-AgentLinkFixtureUserPath
      if ($beforePath.Exists -ne $afterPath.Exists -or $beforePath.Raw -cne $afterPath.Raw -or $beforePath.Kind -ne $afterPath.Kind) { throw 'Uninstaller changed unrelated user PATH data' }
    }
  } finally {
    Clear-AgentLinkShortcutFixture $shortcutFixture
  }
}

Write-Host ("AgentLink build timing: native installer install + update + uninstall verification = {0:N1}s" -f $phase.Elapsed.TotalSeconds)
