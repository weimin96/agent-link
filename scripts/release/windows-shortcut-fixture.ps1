# Native acceptance on the disposable GitHub-hosted Windows packaging runner.
# Never dot-source/call this against a user's real desktop.
function New-AgentLinkShortcutFixture([string]$Probe) {
  if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Shortcut fixture requires the disposable GitHub-hosted runner'
  }
  $desktop = [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory, [Environment+SpecialFolderOption]::DoNotVerify)
  $programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs, [Environment+SpecialFolderOption]::DoNotVerify)
  if (-not $desktop -or -not $programs) { throw 'Shell folders unavailable' }
  foreach ($folder in @($desktop,$programs)) {
    New-Item -ItemType Directory -Path $folder -Force | Out-Null
  }
  $exe = Join-Path $Probe 'devbridge-desktop.exe'
  $fixture = @{
    DesktopOld = Join-Path $desktop 'DevBridge.lnk'
    DesktopNew = Join-Path $desktop 'AgentLink.lnk'
    MenuOld = Join-Path $programs 'DevBridge.lnk'
    MenuNew = Join-Path $programs 'AgentLink.lnk'
    Exe = $exe
  }
  foreach ($key in @('DesktopOld','DesktopNew','MenuOld','MenuNew')) {
    if (Test-Path -LiteralPath $fixture[$key]) { throw 'Unexpected existing shortcut on disposable runner' }
  }
  if (-not (Test-Path -LiteralPath $desktop -PathType Container) -or
      -not (Test-Path -LiteralPath $programs -PathType Container)) { throw 'Shell folders unavailable' }
  $shell = New-Object -ComObject WScript.Shell
  $created = @()
  try {
    $legacy = $shell.CreateShortcut($fixture.DesktopOld)
    $legacy.TargetPath = $exe
    $legacy.WorkingDirectory = $Probe
    $legacy.IconLocation = "$exe,0"
    $legacy.Save()
    $created += $fixture.DesktopOld
    # Same-target custom link: both migration AND legacy uninstall cleanup
    # must preserve its existing args and contents. A mere target check is
    # insufficient.
    $custom = $shell.CreateShortcut($fixture.MenuOld)
    $custom.TargetPath = $exe
    $custom.WorkingDirectory = $Probe
    $custom.Arguments = '--fixture-user-custom'
    $custom.Description = 'Synthetic custom shortcut, do not overwrite'
    $custom.Save()
    $created += $fixture.MenuOld
    $fixture.CustomHash = (Get-FileHash -LiteralPath $fixture.MenuOld -Algorithm SHA256).Hash
    return $fixture
  } catch {
    foreach ($path in $created) { Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue }
    throw
  }
}

function Assert-AgentLinkShortcutFixture($Fixture) {
  $shell = New-Object -ComObject WScript.Shell
  foreach ($key in @('DesktopNew','MenuNew')) {
    $path = $Fixture[$key]
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing AgentLink shortcut: $key" }
    $link = $shell.CreateShortcut($path)
    if ($link.TargetPath -ine $Fixture.Exe -or $link.Arguments) { throw "Wrong AgentLink shortcut target: $key" }
  }
  if (Test-Path -LiteralPath $Fixture.DesktopOld) { throw 'Legacy default desktop shortcut did not migrate' }
  if ((Get-FileHash -LiteralPath $Fixture.MenuOld -Algorithm SHA256).Hash -ne $Fixture.CustomHash) {
    throw 'Installer changed the custom legacy shortcut'
  }
  Write-Host 'PASS native AgentLink desktop/start menu shortcuts and exact custom-link preservation'
}

function Assert-AgentLinkShortcutUninstalled($Fixture) {
  foreach ($key in @('DesktopNew','MenuNew','DesktopOld')) {
    if (Test-Path -LiteralPath $Fixture[$key]) { throw "Managed shortcut survived uninstall: $key" }
  }
  if ((Get-FileHash -LiteralPath $Fixture.MenuOld -Algorithm SHA256).Hash -ne $Fixture.CustomHash) {
    throw 'Uninstaller changed or removed the custom legacy shortcut'
  }
  Write-Host 'PASS native uninstall removed managed shortcuts and preserved user-custom link'
}

function Clear-AgentLinkShortcutFixture($Fixture) {
  # Names were observed absent before we created this disposable fixture.
  # Still recheck the target, and refuse to remove unexpected links.
  $shell = New-Object -ComObject WScript.Shell
  foreach ($key in @('DesktopOld','DesktopNew','MenuOld','MenuNew')) {
    $path = $Fixture[$key]
    if (Test-Path -LiteralPath $path -PathType Leaf) {
      if (($key -eq 'MenuOld' -and (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $Fixture.CustomHash) -or
          $shell.CreateShortcut($path).TargetPath -ieq $Fixture.Exe) { Remove-Item -LiteralPath $path -Force }
    }
  }
}
