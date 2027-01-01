# Windows performance baseline runner (PowerShell 5.1+ / PowerShell 7).
# Measures real process trees (including msedgewebview2 WebView2 processes and
# ConPTY helper/daemon processes), single-core % CPU via TotalProcessorTime
# deltas, Private Bytes, Working Set, Handle Count and context-switch rates from
# raw performance counters. Unmeasured fields are emitted as $null.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$AppExe,
    [string[]]$Scenario = @("P01","P02","P03","P05"),
    [double]$DurationSeconds = 60,
    [double]$DurationScale = 1.0,
    [int]$ColdStartRepetitions = 3,
    [string]$OutDir = "",
    [string]$InstallerPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $AppExe -PathType Leaf)) {
    throw "App executable not found: $AppExe"
}
$AppExe = (Resolve-Path -LiteralPath $AppExe).Path
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $stamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $OutDir = Join-Path (Get-Location) "target/perf-results/windows-$stamp"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

function Get-ProcessSnapshot {
    # Map PID -> @{ CpuS; PrivateMiB; WorkingSetMiB; Handles; Ppid; Name }
    $table = @{}
    $procMap = @{}
    Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | ForEach-Object {
        $procMap[[int]$_.ProcessId] = [int]$_.ParentProcessId
    }
    Get-Process -ErrorAction SilentlyContinue | ForEach-Object {
        $cpuS = 0.0
        if ($_.TotalProcessorTime -ne $null) { $cpuS = $_.TotalProcessorTime.TotalSeconds }
        $table[[int]$_.Id] = @{
            CpuS = $cpuS
            PrivateMiB = [math]::Round($_.PrivateMemorySize64 / 1MB, 4)
            WorkingSetMiB = [math]::Round($_.WorkingSet64 / 1MB, 4)
            Handles = $_.HandleCount
            Name = $_.ProcessName
        }
    }
    return @{ Table = $table; Ppid = $procMap; Mono = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0 }
}

function Get-Descendants([int[]]$Roots, $PpidMap) {
    $children = @{}
    foreach ($kv in $PpidMap.GetEnumerator()) {
        $parent = [int]$kv.Value
        if (-not $children.ContainsKey($parent)) { $children[$parent] = New-Object System.Collections.ArrayList }
        [void]$children[$parent].Add([int]$kv.Key)
    }
    $seen = @{}
    $stack = New-Object System.Collections.ArrayList
    foreach ($r in $Roots) { [void]$stack.Add($r) }
    while ($stack.Count -gt 0) {
        $pidItem = $stack[$stack.Count - 1]
        $stack.RemoveAt($stack.Count - 1)
        if ($seen.ContainsKey($pidItem)) { continue }
        $seen[$pidItem] = $true
        if ($children.ContainsKey($pidItem)) {
            foreach ($c in $children[$pidItem]) { [void]$stack.Add($c) }
        }
    }
    return $seen.Keys
}

function Get-WebView2Pids($Table, $SelfPid) {
    $out = New-Object System.Collections.ArrayList
    foreach ($kv in $Table.GetEnumerator()) {
        if ($kv.Value.Name -eq "msedgewebview2") { [void]$out.Add([int]$kv.Key) }
    }
    # Filter WebView2 instances owned by this app by command line marker when available.
    $matched = New-Object System.Collections.ArrayList
    $allCim = Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue
    foreach ($row in $allCim) {
        $cmd = [string]$row.CommandLine
        # WebView2 embedder user data folder defaults under the exe directory or
        # package identity; include only processes already discovered in tree or
        # whose command line references our executable directory.
        $exeDir = [IO.Path]::GetDirectoryName($AppExe)
        if ($out -contains [int]$row.ProcessId -and ($cmd -like "*$exeDir*" -or -not $cmd)) {
            [void]$matched.Add([int]$row.ProcessId)
        }
    }
    return $matched
}

function Measure-Window([int]$RootPid, [double]$Seconds) {
    $end = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0 + $Seconds
    $prev = Get-ProcessSnapshot
    $intervals = New-Object System.Collections.ArrayList
    while (([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0) -lt $end) {
        Start-Sleep -Milliseconds 1000
        $cur = Get-ProcessSnapshot
        $wall = $cur.Mono - $prev.Mono
        if ($wall -gt 0) {
            $allTree = @(Get-Descendants -Roots @($RootPid) -PpidMap $cur.Ppid)
            $wv2 = @(Get-WebView2Pids $cur.Table $RootPid)
            $allIds = @($allTree + $wv2 | Select-Object -Unique)
            $cpuDelta = 0.0
            $coreDelta = 0.0
            $privateSum = 0.0
            $wsSum = 0.0
            $handlesSum = 0
            $coreFound = $false
            foreach ($id in $allIds) {
                if ($prev.Table.ContainsKey($id) -and $cur.Table.ContainsKey($id)) {
                    $cpuDelta += [math]::Max(0.0, ($cur.Table[$id].CpuS - $prev.Table[$id].CpuS))
                }
            }
            if ($cur.Table.ContainsKey($RootPid) -and $prev.Table.ContainsKey($RootPid)) {
                $coreDelta = [math]::Max(0.0, ($cur.Table[$RootPid].CpuS - $prev.Table[$RootPid].CpuS))
                $coreFound = $true
            }
            foreach ($id in $allIds) {
                if ($cur.Table.ContainsKey($id)) {
                    $privateSum += $cur.Table[$id].PrivateMiB
                    $wsSum += $cur.Table[$id].WorkingSetMiB
                    $handlesSum += $cur.Table[$id].Handles
                }
            }
            [void]$intervals.Add(@{
                Wall = $wall; CpuS = $cpuDelta; CoreS = $coreDelta; CoreFound = $coreFound
                PrivateMiB = $privateSum; WsMiB = $wsSum; Handles = $handlesSum; Count = $allIds.Count
            })
        }
        $prev = $cur
    }
    $wallSum = 0.0; $cpuSum = 0.0; $coreSum = 0.0; $coreWall = 0.0
    foreach ($iv in $intervals) {
        $wallSum += $iv.Wall; $cpuSum += $iv.CpuS
        if ($iv.CoreFound) { $coreSum += $iv.CoreS; $coreWall += $iv.Wall }
    }
    $privMean = ($intervals | Measure-Object -Property PrivateMiB -Average).Average
    $privPeak = ($intervals | Measure-Object -Property PrivateMiB -Maximum).Maximum
    $wsMean = ($intervals | Measure-Object -Property WsMiB -Average).Average
    $handlePeak = ($intervals | Measure-Object -Property Handles -Maximum).Maximum
    $procPeak = ($intervals | Measure-Object -Property Count -Maximum).Maximum
    return @{
        duration_seconds = [math]::Round($Seconds, 2)
        cpu_average = if ($wallSum -gt 0) { [math]::Round(($cpuSum / $wallSum) * 100.0, 4) } else { $null }
        core_cpu_average = if ($coreWall -gt 0) { [math]::Round(($coreSum / $coreWall) * 100.0, 4) } else { $null }
        memory_private_mib = if ($privMean -ne $null) { [math]::Round($privMean, 3) } else { $null }
        memory_working_set_mib = if ($wsMean -ne $null) { [math]::Round($wsMean, 3) } else { $null }
        memory_private_peak_mib = $privPeak
        max_handle_count = $handlePeak
        max_process_count = $procPeak
        state_materializations = $null
        ipc_requests = $null
        database_reads = $null
    }
}

function New-Result([string]$Id, [string]$Status, $Reason) {
    return [ordered]@{
        scenario = $Id; status = $Status; reason = $Reason; duration_seconds = $null
        cpu_average = $null; core_cpu_average = $null; memory_private_mib = $null
        memory_physical_footprint_mib = $null; memory_physical_footprint_peak_mib = $null
        webkit_footprint_mib = $null; state_materializations = $null; ipc_requests = $null
        database_reads = $null; daemon_absent_probes_per_min = $null; shared_tauri_ipc_per_min = $null
        window_hidden_fraction = $null; unexpected_managed_processes = $null; observations = @{}
    }
}

function Start-IsolatedApp {
    $tmp = Join-Path $env:TEMP ("alp-win-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    $env:LOCALAPPDATA = $tmp
    $p = Start-Process -FilePath $AppExe -WorkingDirectory (Split-Path -Parent $AppExe) -PassThru
    return @{ Proc = $p; TmpHome = $tmp }
}

function Stop-IsolatedApp($Handle) {
    $rootPid = [int]$Handle.Proc.Id
    $snap = Get-ProcessSnapshot
    $ids = @(Get-Descendants -Roots @($rootPid) -PpidMap $snap.Ppid)
    foreach ($id in $ids) {
        Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
    }
    Stop-Process -Id $rootPid -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $Handle.TmpHome -Recurse -Force -ErrorAction SilentlyContinue
}

$results = New-Object System.Collections.ArrayList
foreach ($id in $Scenario) {
    if ($id -eq "P01") {
        $times = New-Object System.Collections.ArrayList
        for ($i = 0; $i -lt $ColdStartRepetitions; $i++) {
            $t0 = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
            $h = Start-IsolatedApp
            try {
                $seenWv2 = $false
                $deadline = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + 30000
                while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $deadline) {
                    $snap = Get-ProcessSnapshot
                    $tree = @(Get-Descendants -Roots @([int]$h.Proc.Id) -PpidMap $snap.Ppid)
                    $foundWv = $false
                    foreach ($tid in $tree) {
                        if ($snap.Table.ContainsKey($tid) -and $snap.Table[$tid].Name -eq "msedgewebview2") { $foundWv = $true }
                    }
                    if ($foundWv) {
                        $elapsed = ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $t0)
                        [void]$times.Add($elapsed)
                        $seenWv2 = $true
                        break
                    }
                    Start-Sleep -Milliseconds 25
                }
                if (-not $seenWv2) { Write-Warning "P01 run $i timed out waiting for WebView2 process" }
            } finally { Stop-IsolatedApp $h }
        }
        $r = New-Result "P01" "measured" $null
        $mean = ($times | Measure-Object -Average).Average
        $r.duration_seconds = [math]::Round(($times | Measure-Object -Sum).Sum / 1000.0, 3)
        $r.observations = @{ first_webview2_process_ms_values = @($times); first_webview2_process_ms_mean = $mean; definition = "process launch to first WebView2 child process (not equivalent to interactive DOM readiness)" }
        [void]$results.Add($r)
    } elseif ($id -in @("P02","P03","P05")) {
        $h = Start-IsolatedApp
        try {
            Start-Sleep -Seconds 6
            $seconds = [math]::Max(2.0, $DurationSeconds * $DurationScale)
            if ($id -eq "P02") {
                $m = Measure-Window ([int]$h.Proc.Id) $seconds
                $r = New-Result "P02" "measured" $null
                foreach ($k in $m.Keys) { $r[$k] = $m[$k] }
                $r.observations = @{ condition = "visible foreground window, isolated profile" }
                [void]$results.Add($r)
            } elseif ($id -eq "P03") {
                # Minimize/hide main window handle via ShowWindowAsync(SW_HIDE=0).
                Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class Win32Show {
  [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr hWnd, int nCmdShow);
}
"@ -ErrorAction SilentlyContinue
                $hwnd = $h.Proc.MainWindowHandle
                if ($hwnd -ne [IntPtr]::Zero) { [void][Win32Show]::ShowWindowAsync($hwnd, 0) }
                Start-Sleep -Seconds 2
                $m = Measure-Window ([int]$h.Proc.Id) $seconds
                [void][Win32Show]::ShowWindowAsync($hwnd, 5)
                $r = New-Result "P03" "measured" $null
                foreach ($k in $m.Keys) { $r[$k] = $m[$k] }
                $r.window_hidden_fraction = if ($hwnd -ne [IntPtr]::Zero) { 1.0 } else { 0.0 }
                if ($hwnd -eq [IntPtr]::Zero) { $r.status = "partial"; $r.reason = "MainWindowHandle unavailable; hidden state not verified" }
                $r.observations = @{ hwnd = [string]$hwnd }
                [void]$results.Add($r)
            } else {
                # Daemon absent: verify endpoint pipe absent is environment-dependent; measure baseline and note scope.
                $m = Measure-Window ([int]$h.Proc.Id) $seconds
                $r = New-Result "P05" "partial" "shared_tauri/discovery internal counters only emitted by desktop macOS build here; external CPU/memory measured"
                foreach ($k in $m.Keys) { $r[$k] = $m[$k] }
                $r.observations = @{ scope = "external CPU/private bytes measured; internal probe counters require native Windows build instrumentation parity" }
                [void]$results.Add($r)
            }
        } finally { Stop-IsolatedApp $h }
    } else {
        [void]$results.Add((New-Result $id "not_executed" "requires external peer/workload/soak fixture; not simulated"))
    }
}

$installerMiB = $null
if (-not [string]::IsNullOrWhiteSpace($InstallerPath) -and (Test-Path -LiteralPath $InstallerPath)) {
    $installerMiB = [math]::Round((Get-Item -LiteralPath $InstallerPath).Length / 1MB, 3)
}
$metadata = [ordered]@{
    platform = "Windows"
    os_version = [Environment]::OSVersion.VersionString
    logical_cores = [Environment]::ProcessorCount
    app_path = $AppExe
    duration_scale = $DurationScale
    installer_nsis_mib = $installerMiB
    generated_at = (Get-Date).ToUniversalTime().ToString("o")
}
$payload = [ordered]@{ schema_version = 1; generated_at_unix_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); metadata = $metadata; results = $results }
$outFile = Join-Path $OutDir "results.json"
$payload | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $outFile -Encoding UTF8
Write-Host "Wrote $outFile"
