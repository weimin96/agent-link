# Native Windows verification tests for scripts/perf/windows/run.ps1.
# Uses a synthetic WinForms process/fake-WebView2 child; never touches the
# owner's real AgentLink profile, existing WebView2 processes or network.
param(
    [string]$Only = ""
)

$ErrorActionPreference = 'Stop'
$script:Failures = New-Object System.Collections.ArrayList
$script:Passed = 0
$script:Tracked = New-Object System.Collections.ArrayList
$script:OrigEnv = @{}
$script:TmpRoot = Join-Path $env:TEMP ('alp-runner-test-' + [guid]::NewGuid().ToString('N'))

function Write-Ok([string]$Message) { $script:Passed++; Write-Host "  ok: $Message" }
function Assert-True($Condition, [string]$Message) {
    if ($Condition) { Write-Ok $Message } else {
        [void]$script:Failures.Add($Message); Write-Host "  FAIL: $Message" -ForegroundColor Red
    }
}
function Assert-Equal($Actual, $Expected, [string]$Message) {
    Assert-True ($Actual -eq $Expected) ($Message + ' [expected=' + $Expected + ' actual=' + $Actual + ']')
}
function Get-Prop($Object, [string]$Name) {
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}
function Wait-Until([scriptblock]$Condition, [int]$TimeoutMs = 8000) {
    $deadline = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + $TimeoutMs
    while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return (& $Condition)
}
function Save-Env([string[]]$Names) {
    foreach ($name in $Names) {
        if (-not $script:OrigEnv.ContainsKey($name)) {
            $script:OrigEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        }
    }
}
function Restore-AllEnv {
    foreach ($name in $script:OrigEnv.Keys) {
        $value = $script:OrigEnv[$name]
        if ($null -eq $value) {
            [Environment]::SetEnvironmentVariable($name, $null, 'Process')
            Remove-Item -LiteralPath ('Env:' + $name) -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable($name, $value, 'Process')
        }
    }
}
function Start-Tracked([string]$FilePath, [string[]]$Arguments = @()) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    if ($Arguments.Count -gt 0) {
        $psi.Arguments = ($Arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }) -join ' '
    }
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    [void]$script:Tracked.Add($proc)
    return $proc
}
function Stop-Tracked($Proc) {
    if ($null -eq $Proc) { return }
    try {
        if (-not $Proc.HasExited) { Stop-Process -InputObject $Proc -Force -ErrorAction SilentlyContinue }
    } catch { }
}
function Start-Fixture([string]$Mode, [string]$OutDir) {
    $env:ALP_FIXTURE_MODE = $Mode
    $script:OutDir = $OutDir
    $handle = Start-IsolatedApp
    [void]$script:Tracked.Add($handle.Proc)
    return $handle
}
function Wait-Window($Handle, [int]$TimeoutMs = 8000) {
    $deadline = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + $TimeoutMs
    while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $deadline) {
        try { $Handle.Proc.Refresh() } catch { }
        if ($Handle.Proc.MainWindowHandle -ne [IntPtr]::Zero) { return $Handle.Proc.MainWindowHandle }
        Start-Sleep -Milliseconds 100
    }
    try { $Handle.Proc.Refresh() } catch { }
    return $Handle.Proc.MainWindowHandle
}
function Invoke-Runner([string]$Scenarios, [int]$DurationSeconds, [int]$ColdStartRepetitions, [string]$OutDir) {
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $hostExe = (Get-Process -Id $PID).Path
    $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'run.ps1'),
        '-AppExe', $AppExe, '-Scenario', $Scenarios, '-DurationSeconds', "$DurationSeconds",
        '-ColdStartRepetitions', "$ColdStartRepetitions", '-OutDir', $OutDir)
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $hostExe
    $psi.Arguments = ($arguments | ForEach-Object { '"' + ($_ -replace '"', '\"') + '"' }) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit(300000)) {
        try { $proc.Kill() } catch { }
        throw "runner timed out for scenarios $Scenarios"
    }
    $stdout = $outTask.Result; $stderr = $errTask.Result
    if ($proc.ExitCode -ne 0) {
        throw "runner failed exit=$($proc.ExitCode) for $Scenarios`nSTDOUT:`n$stdout`nSTDERR:`n$stderr"
    }
    $resultsFile = Join-Path $OutDir 'results.json'
    if (-not (Test-Path -LiteralPath $resultsFile -PathType Leaf)) {
        throw "runner produced no results.json for $Scenarios`nSTDOUT:`n$stdout`nSTDERR:`n$stderr"
    }
    return (Get-Content -LiteralPath $resultsFile -Raw | ConvertFrom-Json)
}
function Find-Scenario($Payload, [string]$Id) {
    foreach ($row in $Payload.results) { if ($row.scenario -eq $Id) { return $row } }
    return $null
}

Save-Env @('HOME','USERPROFILE','APPDATA','LOCALAPPDATA','WEBVIEW2_USER_DATA_FOLDER','AGENTLINK_SENTINEL','AGENTLINK_DATA_DIR','RUST_LOG','ALP_FIXTURE_MODE','ALP_FIXTURE_DUMP','ALP_FIXTURE_DELAY_MS')

try {
    New-Item -ItemType Directory -Force -Path $script:TmpRoot | Out-Null
    $resultsDir = Join-Path $script:TmpRoot 'out'
    New-Item -ItemType Directory -Force -Path $resultsDir | Out-Null

    Write-Host '== compile synthetic fixture =='
    $fixture = Join-Path $script:TmpRoot 'synthetic-window.exe'
    & (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'build-fixture.ps1') -Output $fixture
    Assert-True (Test-Path -LiteralPath $fixture -PathType Leaf) 'synthetic fixture compiled'

    $runScript = Join-Path $PSScriptRoot 'run.ps1'
    . $runScript -AppExe $fixture -OutDir $resultsDir
    Assert-True ([bool](Get-Command Get-OwnedProcessIds -ErrorAction SilentlyContinue)) 'run.ps1 dot-sources functions without executing scenarios'

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'identity') {
        Write-Host '== PID reuse and identity table rules =='
        $fakeTable = @{
            100 = @{ StartTicks = 1000L; Name = 'root' }
            101 = @{ StartTicks = 900L; Name = 'reused-pid' }
            102 = @{ StartTicks = 1100L; Name = 'grandchild-of-reused' }
            103 = @{ StartTicks = 1200L; Name = 'real-child' }
        }
        $fakePpid = @{ 100 = 1; 101 = 100; 102 = 101; 103 = 100 }
        $desc = @(Get-Descendants -Roots @(100) -PpidMap $fakePpid -Table $fakeTable)
        Assert-True ($desc -contains 100) 'root retained in descendant set'
        Assert-True ($desc -contains 103) 'child created after parent included'
        Assert-True (-not ($desc -contains 101)) 'PID reused child (older start time) excluded'
        Assert-True (-not ($desc -contains 102)) 'descendant of rejected reused PID excluded'
        $fakeSnap = @{ Table = $fakeTable; Ppid = $fakePpid; Mono = 0.0 }
        $wrongHandle = @{ Proc = @{ Id = 100 }; StartTicks = 999L; WebViewProfile = (Join-Path $script:TmpRoot 'no-such-webview-profile') }
        $wrongOwned = @(Get-OwnedProcessIds $fakeSnap $wrongHandle)
        Assert-True (-not ($wrongOwned -contains 100)) 'root with mismatched start ticks excluded'
        $rightHandle = @{ Proc = @{ Id = 100 }; StartTicks = 1000L; WebViewProfile = (Join-Path $script:TmpRoot 'no-such-webview-profile') }
        $rightOwned = @(Get-OwnedProcessIds $fakeSnap $rightHandle)
        Assert-True (($rightOwned -contains 100) -and ($rightOwned -contains 103) -and -not ($rightOwned -contains 101)) 'exact identity admits only verified tree'
    }

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'ownership') {
        Write-Host '== unrelated WebView2 attribution and cleanup isolation =='
        $baselineWebView = @(Get-Process -Name 'msedgewebview2' -ErrorAction SilentlyContinue | ForEach-Object { [int]$_.Id })
        $unrelatedDir = Join-Path $script:TmpRoot 'unrelated'
        New-Item -ItemType Directory -Force -Path $unrelatedDir | Out-Null
        $unrelatedExe = Join-Path $unrelatedDir 'msedgewebview2.exe'
        Copy-Item -LiteralPath $fixture -Destination $unrelatedExe
        $unrelated = Start-Tracked $unrelatedExe @('--sleeper', ('--user-data-dir=' + (Join-Path $script:TmpRoot 'unrelated-profile')))
        Start-Sleep -Milliseconds 400
        Assert-True (-not $unrelated.HasExited) 'unrelated WebView2-like process is running'

        $handle = Start-Fixture 'normal' $resultsDir
        [void](Wait-Window $handle)
        Start-Sleep -Milliseconds 700
        $unrelatedOwned = @(Get-OwnedProcessIds (Get-ProcessSnapshot) $handle)
        Assert-True ($unrelatedOwned -contains [int]$handle.Proc.Id) 'test root is owned'
        Assert-True (-not ($unrelatedOwned -contains [int]$unrelated.Id)) 'unrelated WebView2 process is excluded'
        $leakedBaseline = @($baselineWebView | Where-Object { $unrelatedOwned -contains $_ })
        Assert-True ($leakedBaseline.Count -eq 0) 'preexisting machine WebView2 instances are excluded'

        $matchedExe = Join-Path $script:TmpRoot 'matched\msedgewebview2.exe'
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $matchedExe) | Out-Null
        Copy-Item -LiteralPath $fixture -Destination $matchedExe
        $nestedProfile = Join-Path $handle.WebViewProfile 'nested'
        $matched = Start-Tracked $matchedExe @('--sleeper', ('--user-data-dir=' + $nestedProfile))
        $siblingProfile = $handle.WebViewProfile + '-sibling'
        $sibling = Start-Tracked $matchedExe @('--sleeper', ('--user-data-dir=' + $siblingProfile))
        Start-Sleep -Milliseconds 500
        $owned = @(Get-OwnedProcessIds (Get-ProcessSnapshot) $handle)
        Assert-True ($owned -contains [int]$matched.Id) 'nested profile path under run profile is owned'
        Assert-True (-not ($owned -contains [int]$sibling.Id)) 'sibling path sharing only a string prefix is excluded'
        Assert-True (-not ($owned -contains [int]$unrelated.Id)) 'unrelated instance still excluded after nested spawns'

        Stop-IsolatedApp $handle
        Assert-True (Wait-Until { $matched.HasExited } 5000) 'attributed nested WebView2 killed on stop'
        Assert-True (Wait-Until { $handle.Proc.HasExited } 5000) 'root killed on stop'
        Assert-True (-not $unrelated.HasExited) 'unrelated WebView2 survives stop'
        Assert-True (-not $sibling.HasExited) 'sibling-prefix process survives stop'
        Stop-Tracked $unrelated; Stop-Tracked $sibling
    }

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'environment') {
        Write-Host '== environment isolation and restoration =='
        $env:HOME = 'C:\sentinel-home'; $env:USERPROFILE = 'C:\sentinel-home'
        $env:APPDATA = 'C:\sentinel-roaming'; $env:LOCALAPPDATA = 'C:\sentinel-local'
        $env:WEBVIEW2_USER_DATA_FOLDER = 'C:\sentinel-webview'
        $env:AGENTLINK_SENTINEL = 'do-not-inherit'; $env:AGENTLINK_DATA_DIR = 'C:\sentinel-data'
        $env:RUST_LOG = 'trace'
        $env:ALP_FIXTURE_MODE = 'dump-env'
        $dumpFile = Join-Path $script:TmpRoot 'env-dump.txt'
        $env:ALP_FIXTURE_DUMP = $dumpFile
        $script:OutDir = $resultsDir
        $handle = Start-IsolatedApp
        [void]$script:Tracked.Add($handle.Proc)
        $profileAcl = Get-Acl -LiteralPath $handle.TmpHome
        Assert-True $profileAcl.AreAccessRulesProtected 'temporary profile has a protected DACL'
        Assert-Equal @($profileAcl.Access | Where-Object { $_.IsInherited }).Count 0 'temporary profile inherits no broad ACEs'
        Assert-True (Wait-Until { (Test-Path -LiteralPath $dumpFile -PathType Leaf) -and ((Get-Item -LiteralPath $dumpFile).Length -gt 0) } 5000) 'fixture dumped its environment'
        $childEnv = @{}
        foreach ($line in (Get-Content -LiteralPath $dumpFile)) {
            $eq = $line.IndexOf('='); if ($eq -gt 0) { $childEnv[$line.Substring(0, $eq)] = $line.Substring($eq + 1) }
        }
        Assert-Equal $childEnv['HOME'] $handle.TmpHome 'child HOME isolated'
        Assert-Equal $childEnv['USERPROFILE'] $handle.TmpHome 'child USERPROFILE isolated'
        Assert-Equal $childEnv['LOCALAPPDATA'] (Join-Path $handle.TmpHome 'local') 'child LOCALAPPDATA isolated'
        Assert-Equal $childEnv['APPDATA'] (Join-Path $handle.TmpHome 'roaming') 'child APPDATA isolated'
        Assert-Equal $childEnv['WEBVIEW2_USER_DATA_FOLDER'] $handle.WebViewProfile 'child WebView2 profile isolated'
        Assert-True ($childEnv['AGENTLINK_PERF_METRICS_FILE'] -like (Join-Path $resultsDir 'metrics-*')) 'child metrics file isolated to OutDir'
        Assert-True (-not $childEnv.ContainsKey('AGENTLINK_SENTINEL')) 'inherited AGENTLINK variable removed'
        Assert-True (-not $childEnv.ContainsKey('AGENTLINK_DATA_DIR')) 'inherited AGENTLINK_DATA_DIR removed'
        Assert-Equal $childEnv['RUST_LOG'] 'warn' 'RUST_LOG constrained'
        Assert-Equal ([Environment]::GetEnvironmentVariable('HOME', 'Process')) 'C:\sentinel-home' 'parent HOME restored immediately'
        Assert-Equal ([Environment]::GetEnvironmentVariable('WEBVIEW2_USER_DATA_FOLDER', 'Process')) 'C:\sentinel-webview' 'parent WebView2 profile restored'
        Assert-Equal ([Environment]::GetEnvironmentVariable('AGENTLINK_SENTINEL', 'Process')) 'do-not-inherit' 'parent AGENTLINK variable restored'
        Stop-IsolatedApp $handle

        $before = @(Get-ChildItem -LiteralPath $env:TEMP -Directory -Filter 'alp-win-*' -ErrorAction SilentlyContinue).Count
        $badExe = Join-Path $script:TmpRoot 'not-a-valid.exe'
        [System.IO.File]::WriteAllText($badExe, 'not a PE image')
        $savedAppExe = $AppExe
        $AppExe = $badExe
        $threw = $false
        try { [void](Start-IsolatedApp) } catch { $threw = $true } finally { $AppExe = $savedAppExe }
        Assert-True $threw 'invalid executable start fails'
        Assert-Equal ([Environment]::GetEnvironmentVariable('HOME', 'Process')) 'C:\sentinel-home' 'parent HOME restored on failure'
        Assert-Equal ([Environment]::GetEnvironmentVariable('LOCALAPPDATA', 'Process')) 'C:\sentinel-local' 'parent LOCALAPPDATA restored on failure'
        Assert-Equal ([Environment]::GetEnvironmentVariable('AGENTLINK_SENTINEL', 'Process')) 'do-not-inherit' 'parent AGENTLINK variable restored on failure'
        Start-Sleep -Milliseconds 300
        $after = @(Get-ChildItem -LiteralPath $env:TEMP -Directory -Filter 'alp-win-*' -ErrorAction SilentlyContinue).Count
        Assert-Equal $after $before 'failed start leaves no temporary profile directory'
        Restore-AllEnv
    }

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'visibility') {
        Write-Host '== synthetic window visibility cases =='
        $handle = Start-Fixture 'normal' $resultsDir
        $hwnd = Wait-Window $handle
        Assert-True ($hwnd -ne [IntPtr]::Zero) 'foreground fixture window discovered'
        Assert-Equal (Get-WindowHidden $hwnd $handle) $false 'normal foreground window is not hidden'
        Assert-True ([AgentLinkPerfWindow]::ShowWindowAsync($hwnd, 0)) 'hide request posted'
        Assert-True (Wait-Until { (Get-WindowHidden $hwnd $handle) -eq $true } 3000) 'hidden window corroborated by OS visibility'
        Stop-IsolatedApp $handle

        $handle = Start-Fixture 'minimized' $resultsDir
        $minHwnd = Wait-Window $handle
        Assert-True ($minHwnd -ne [IntPtr]::Zero) 'minimized fixture window discovered'
        Assert-Equal (Get-WindowHidden $minHwnd $handle) $true 'minimized window counts as hidden via IsIconic'
        Stop-IsolatedApp $handle

        $handle = Start-Fixture 'reshow' $resultsDir
        $reshowHwnd = Wait-Window $handle
        Assert-True ([AgentLinkPerfWindow]::ShowWindowAsync($reshowHwnd, 0)) 'hide posted to re-showing fixture'
        Start-Sleep -Milliseconds 600
        Assert-Equal (Get-WindowHidden $reshowHwnd $handle) $false 'window that re-shows itself is not counted hidden'
        Stop-IsolatedApp $handle
    }

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'scenarios') {
        Write-Host '== runner positive scenarios P02/P03/P05 =='
        $env:ALP_FIXTURE_MODE = 'normal'
        $posOut = Join-Path $script:TmpRoot 'pos'
        $payload = Invoke-Runner 'P02,P03,P05' 3 1 $posOut
        $p02 = Find-Scenario $payload 'P02'; $p03 = Find-Scenario $payload 'P03'; $p05 = Find-Scenario $payload 'P05'
        Assert-Equal (Get-Prop $p02 'status') 'measured' 'P02 measured on synthetic foreground'
        Assert-True ((Get-Prop $p02 'window_visible_fraction') -ge 0.8) 'P02 foreground verified by native and OS evidence'
        Assert-True ($null -ne (Get-Prop $p02 'core_cpu_average')) 'P02 core CPU measured'
        Assert-True ($null -ne (Get-Prop $p02 'ipc_requests')) 'P02 native IPC counters measured'
        Assert-Equal (Get-Prop $p02 'unexpected_managed_processes') 0 'P02 unexpected managed processes measured as 0'

        Assert-Equal (Get-Prop $p03 'status') 'measured' 'P03 measured with verified hidden window'
        $p03obs = Get-Prop $p03 'observations'
        Assert-Equal (Get-Prop $p03obs 'hide_request_posted') $true 'P03 hide request posted'
        Assert-True ((Get-Prop $p03 'window_hidden_fraction') -ge 0.8) 'P03 hidden fraction >= 0.8'
        Assert-True ((Get-Prop $p03 'native_visibility_samples') -ge (0.8 * (Get-Prop $p03 'sampled_intervals'))) 'P03 native visibility sample coverage >= 80%'
        Assert-Equal (Get-Prop $p03 'unexpected_managed_processes') 0 'P03 unexpected managed processes measured as 0'

        Assert-Equal (Get-Prop $p05 'status') 'measured' 'P05 measured with daemon absent'
        $p05obs = Get-Prop $p05 'observations'
        Assert-Equal (Get-Prop $p05obs 'daemon_absence_verified') $true 'P05 daemon absence verified'
        Assert-Equal (Get-Prop $p05 'daemon_absent_probes_per_min') 0 'P05 foreground probe rate exact zero'
        Assert-Equal (Get-Prop $p05obs 'background_discovery_probes_per_min') 0 'P05 background probe rate exact zero'
        Assert-Equal (Get-Prop $p05obs 'foreground_shared_tauri_ipc_per_min') 0 'P05 shared Tauri IPC rate exact zero'
        Assert-True ((Get-Prop (Get-Prop $p05obs 'background') 'window_hidden_fraction') -ge 0.8) 'P05 background hidden fraction >= 0.8'
        Assert-Equal (Get-Prop $p05 'unexpected_managed_processes') 0 'P05 unexpected managed processes measured as 0'

        Write-Host '== runner P01 cold start =='
        $env:ALP_FIXTURE_MODE = 'with-webview'
        $p01Out = Join-Path $script:TmpRoot 'p01'
        $payload = Invoke-Runner 'P01' 2 2 $p01Out
        $p01 = Find-Scenario $payload 'P01'
        Assert-Equal (Get-Prop $p01 'status') 'measured' 'P01 measured with native ready rows'
        $p01obs = Get-Prop $p01 'observations'
        Assert-True (@(Get-Prop $p01obs 'cold_start_ms_values').Count -eq 2) 'P01 records both cold start repetitions'
        Assert-True (@(Get-Prop $p01obs 'first_webview2_process_ms_values').Count -eq 2) 'P01 records first WebView2 spawn observation'
        foreach ($value in @(Get-Prop $p01obs 'cold_start_ms_values')) { Assert-True ($value -ge 0) 'P01 cold start value non-negative' }

        Write-Host '== runner negative visibility scenarios =='
        $env:ALP_FIXTURE_MODE = 'reshow'
        $negativeOut = Join-Path $script:TmpRoot 'reshow'
        $payload = Invoke-Runner 'P03' 3 1 $negativeOut
        $bad = Find-Scenario $payload 'P03'
        Assert-Equal (Get-Prop $bad 'status') 'partial' 'P03 hide failure is partial, not measured'
        Assert-True ((Get-Prop $bad 'window_hidden_fraction') -lt 0.8) 'P03 hide failure hidden fraction below threshold'
        Assert-Equal (Get-Prop (Get-Prop $bad 'observations') 'hide_request_posted') $true 'hide failure still reports posted request'

        $env:ALP_FIXTURE_MODE = 'reappear'
        $reappearOut = Join-Path $script:TmpRoot 'reappear'
        $payload = Invoke-Runner 'P03' 10 1 $reappearOut
        $re = Find-Scenario $payload 'P03'
        $reFraction = Get-Prop $re 'window_hidden_fraction'
        Assert-Equal (Get-Prop $re 'status') 'partial' 'P03 window reappearing mid-measurement is partial'
        Assert-True (($reFraction -gt 0) -and ($reFraction -lt 0.8)) ('P03 reappear fraction partially hidden [' + $reFraction + ']')

        Write-Host '== runner waits for delayed native startup =='
        # The real desktop validates its owner-private profile before the
        # window and native metrics exist; a fixed short sleep measured an app
        # that had not started yet. The fixture delays its first window and
        # metrics row past the old fixed delay.
        $env:ALP_FIXTURE_MODE = 'slow-start'
        $env:ALP_FIXTURE_DELAY_MS = '8000'
        $slowOut = Join-Path $script:TmpRoot 'slow-start'
        $payload = Invoke-Runner 'P02' 2 1 $slowOut
        $slow = Find-Scenario $payload 'P02'
        Assert-Equal (Get-Prop $slow 'status') 'measured' 'P02 measured after delayed native readiness'
        $slowObs = Get-Prop $slow 'observations'
        Assert-Equal (Get-Prop $slowObs 'app_ready') $true 'delayed native startup reported ready'
        Assert-True ((Get-Prop $slowObs 'ready_wait_ms') -ge 7500) 'runner waited for delayed native readiness instead of a fixed delay'
        Assert-True ($null -ne (Get-Prop $slow 'ipc_requests')) 'native counters captured after delayed readiness'
        $env:ALP_FIXTURE_DELAY_MS = $null
        Remove-Item -LiteralPath 'Env:ALP_FIXTURE_DELAY_MS' -ErrorAction SilentlyContinue
    }

    if ([string]::IsNullOrEmpty($Only) -or $Only -eq 'exit') {
        Write-Host '== root process exit and quick exit =='
        $handle = Start-Fixture 'orphan-webview' $resultsDir
        $pidFile = Join-Path $handle.TmpHome 'webview.pid'
        Assert-True (Wait-Until { (Test-Path -LiteralPath $pidFile) -and $handle.Proc.HasExited } 8000) 'orphan fixture spawned child then root exited'
        $childPid = [int](Get-Content -LiteralPath $pidFile -Raw).Trim()
        $snap = Get-ProcessSnapshot
        $owned = @(Get-OwnedProcessIds $snap $handle)
        Assert-True ($owned -contains $childPid) 'profile-matched WebView2 remains attributable after root exit'
        Stop-IsolatedApp $handle
        $dead = $false
        try { $dead = (Get-Process -Id $childPid -ErrorAction Stop).HasExited } catch { $dead = $true }
        Assert-True $dead 'orphan WebView2 killed by profile path and creation time'
        Assert-True (Wait-Until { -not (Test-Path -LiteralPath $handle.TmpHome) } 3000) 'orphan run temporary profile removed'

        $quick = Start-Fixture 'quickexit' $resultsDir
        $threw = $false
        try { Stop-IsolatedApp $quick } catch { $threw = $true }
        Assert-True (-not $threw) 'immediately exiting app stop does not throw'
        Assert-True (Wait-Until { -not (Test-Path -LiteralPath $quick.TmpHome) } 3000) 'quick-exit temporary profile removed'
    }
} finally {
    foreach ($proc in $script:Tracked) { Stop-Tracked $proc }
    Restore-AllEnv
    Start-Sleep -Milliseconds 300
    Remove-Item -LiteralPath $script:TmpRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ("RESULT passed={0} failed={1}" -f $script:Passed, $script:Failures.Count)
if ($script:Failures.Count -gt 0) {
    foreach ($failure in $script:Failures) { Write-Host ("FAILED: " + $failure) -ForegroundColor Red }
    exit 1
}
exit 0
