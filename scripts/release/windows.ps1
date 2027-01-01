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
cargo build --release --locked -p agentlink-cli --bins
python scripts/release/bundled-tools.py stage
Push-Location apps/desktop
try { & $tauri build --bundles nsis --config tauri.bundle-tools.conf.json --config $configPath -- --locked } finally { Pop-Location }
$installers = @(Get-ChildItem (Join-Path $target 'bundle/nsis') -Filter '*.exe' -File)
if ($installers.Count -ne 1) { throw 'Expected exactly one installer' }
$setup = Join-Path $out.FullName 'AgentLink-setup.exe'
Copy-Item -LiteralPath $installers[0].FullName $setup
$probe = Join-Path $env:RUNNER_TEMP ('agentlink-install-' + [guid]::NewGuid().ToString('N'))
. (Join-Path $PSScriptRoot "windows-shortcut-fixture.ps1")
$shortcutFixture = New-AgentLinkShortcutFixture $probe
try {
  $p = Start-Process -FilePath $setup -ArgumentList ('/S /D=' + $probe) -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw 'Silent installer failed' }
  python scripts/release/bundled-tools.py installed $probe
  Assert-AgentLinkShortcutFixture $shortcutFixture
  # Reproduce the exact redundant files installed by previous versions,
  # then exercise the real in-place update (no second compilation).
  $retired = @{ 'devbridge.exe' = 'agentlink.exe'; 'devbridge-mcp.exe' = 'agentlink-mcp.exe' }
  foreach ($name in $retired.Keys) {
    Copy-Item -LiteralPath (Join-Path $probe $retired[$name]) (Join-Path $probe $name)
  }
  $p = Start-Process -FilePath $setup -ArgumentList ('/S /UPDATE /D=' + $probe) -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw 'Silent in-place update failed' }
  python scripts/release/bundled-tools.py installed $probe
  Assert-AgentLinkShortcutFixture $shortcutFixture

  # A custom executable and a hardlink to even an exact copy outside the
  # installation are not owned installer files. Preserve both on update.
  $collision = Join-Path $probe 'devbridge.exe'
  $external = Join-Path $env:RUNNER_TEMP ('agentlink-unowned-' + [guid]::NewGuid().ToString('N') + '.exe')
  $linked = Join-Path $probe 'devbridge-mcp.exe'
  Set-Content -LiteralPath $collision -Value 'unowned fixture' -Encoding utf8NoBOM
  Copy-Item -LiteralPath (Join-Path $probe 'agentlink-mcp.exe') $external
  $externalHash = (Get-FileHash -LiteralPath $external).Hash
  $collisionHash = (Get-FileHash -LiteralPath $collision).Hash
  New-Item -ItemType HardLink -Path $linked -Target $external | Out-Null
  try {
    $p = Start-Process -FilePath $setup -ArgumentList ('/S /UPDATE /D=' + $probe) -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw 'Collision-preserving update failed' }
    if ((Get-FileHash -LiteralPath $collision).Hash -ne $collisionHash -or (Get-FileHash -LiteralPath $linked).Hash -ne $externalHash -or (Get-FileHash -LiteralPath $external).Hash -ne $externalHash) { throw 'Unowned file/link was changed by update' }
  } finally {
    # Remove only the explicit, synthetic files created by this test.
    Remove-Item -LiteralPath $collision,$linked,$external
  }
  python scripts/release/bundled-tools.py installed $probe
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
    }
  } finally {
    Clear-AgentLinkShortcutFixture $shortcutFixture
  }
}
