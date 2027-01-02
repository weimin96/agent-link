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
  $exe = Join-Path $Probe 'agentlink-desktop.exe'
  $fixture = @{
    DesktopNew = Join-Path $desktop 'AgentLink.lnk'
    MenuNew = Join-Path $programs 'AgentLink.lnk'
    Exe = $exe
  }
  foreach ($key in @('DesktopNew','MenuNew')) {
    if (Test-Path -LiteralPath $fixture[$key]) { throw 'Unexpected existing shortcut on disposable runner' }
  }
  if (-not (Test-Path -LiteralPath $desktop -PathType Container) -or
      -not (Test-Path -LiteralPath $programs -PathType Container)) { throw 'Shell folders unavailable' }
  return $fixture
}

function Assert-AgentLinkShortcutFixture($Fixture) {
  $shell = New-Object -ComObject WScript.Shell
  foreach ($key in @('DesktopNew','MenuNew')) {
    $path = $Fixture[$key]
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing AgentLink shortcut: $key" }
    $link = $shell.CreateShortcut($path)
    if ($link.TargetPath -ine $Fixture.Exe -or $link.Arguments) { throw "Wrong AgentLink shortcut target: $key" }
  }
  Write-Host 'PASS native AgentLink desktop/start menu shortcuts'
}

function Assert-AgentLinkShortcutUninstalled($Fixture) {
  foreach ($key in @('DesktopNew','MenuNew')) {
    if (Test-Path -LiteralPath $Fixture[$key]) { throw "Managed shortcut survived uninstall: $key" }
  }
  Write-Host 'PASS native uninstall removed managed shortcuts'
}

function Clear-AgentLinkShortcutFixture($Fixture) {
  $shell = New-Object -ComObject WScript.Shell
  foreach ($key in @('DesktopNew','MenuNew')) {
    $path = $Fixture[$key]
    if (Test-Path -LiteralPath $path -PathType Leaf) {
      if ($shell.CreateShortcut($path).TargetPath -ieq $Fixture.Exe) { Remove-Item -LiteralPath $path -Force }
    }
  }
}
