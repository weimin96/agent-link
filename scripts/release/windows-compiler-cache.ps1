param([Parameter(Mandatory)][ValidateSet('Enable','Report')][string]$Mode)
$ErrorActionPreference = 'Stop'
# Cache availability is an optimization, not a signing/package gate.
$PSNativeCommandUseErrorActionPreference = $false

if ($Mode -eq 'Enable') {
  # The pinned action may publish an extensionless SCCACHE_PATH on Windows.
  # Test the actual executable, not only that extensionless string.
  $candidates = @()
  if ($env:SCCACHE_PATH) {
    $candidates += $env:SCCACHE_PATH
    if (-not $env:SCCACHE_PATH.EndsWith('.exe',[StringComparison]::OrdinalIgnoreCase)) {
      $candidates += ($env:SCCACHE_PATH + '.exe')
    }
  }
  foreach ($name in @('sccache.exe','sccache')) {
    $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { $candidates += $command.Path }
  }
  $exe = $candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
  if (-not $exe -or -not $env:SCCACHE_DIR -or -not $env:GITHUB_ENV) {
    Write-Warning 'Compiler cache executable or cache configuration missing; cold build.'
    exit 0
  }
  $exe = (Get-Item -LiteralPath $exe).FullName
  New-Item -ItemType Directory -Path $env:SCCACHE_DIR -Force | Out-Null
  # Starting an already running server can fail. Confirm the actual
  # server responds before exporting the wrapper to subsequent steps.
  & $exe --start-server
  $startCode = $LASTEXITCODE
  & $exe --zero-stats
  $zeroCode = $LASTEXITCODE
  $stats = (& $exe --show-stats 2>&1 | Out-String)
  $statsCode = $LASTEXITCODE
  if ($zeroCode -ne 0 -or $statsCode -ne 0 -or $stats -match 'no server responded' -or $stats -notmatch 'Compile requests') {
    Write-Warning "Compiler cache server not confirmed (start=$startCode); cold build."
    exit 0
  }
  "RUSTC_WRAPPER=$exe" >> $env:GITHUB_ENV
  "AGENTLINK_SCCACHE_EXE=$exe" >> $env:GITHUB_ENV
  Write-Host 'Compiler-object cache enabled and server confirmed; release binaries will still be built and signed.'
  exit 0
}

if (-not $env:AGENTLINK_SCCACHE_EXE -or -not (Test-Path -LiteralPath $env:AGENTLINK_SCCACHE_EXE -PathType Leaf)) {
  Write-Warning 'Compiler cache was not enabled; no populated cache to publish.'
  exit 0
}
$stats = (& $env:AGENTLINK_SCCACHE_EXE --show-stats 2>&1 | Out-String)
$statsCode = $LASTEXITCODE
Write-Host $stats
$requests = [regex]::Match($stats,'(?m)^\s*Compile requests\s+([0-9][0-9,]*)\s*$')
if ($statsCode -ne 0 -or $stats -match 'no server responded' -or -not $requests.Success -or
    [long]($requests.Groups[1].Value.Replace(',','')) -le 0) {
  Write-Warning 'No real compiler requests recorded; skip empty cache save.'
  exit 0
}
$object = if ($env:SCCACHE_DIR -and (Test-Path -LiteralPath $env:SCCACHE_DIR -PathType Container)) {
  Get-ChildItem -LiteralPath $env:SCCACHE_DIR -File -Recurse -ErrorAction Stop | Select-Object -First 1
}
if (-not $object) {
  Write-Warning 'Compiler requests recorded but cache directory is empty; skip cache save.'
  exit 0
}
if ($env:GITHUB_OUTPUT) { 'populated=true' >> $env:GITHUB_OUTPUT }
