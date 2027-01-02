# Windows performance baseline runner (PowerShell 5.1+ / PowerShell 7).
# Measures real process trees (including msedgewebview2 WebView2 processes and
# ConPTY helper/daemon processes), single-core % CPU via TotalProcessorTime
# deltas, Private Bytes, Working Set, Handle Count and opt-in native metrics.
# Unmeasured fields are emitted as $null.
[CmdletBinding()]
param(
    [string]$AppExe = "",
    [string[]]$Scenario = @("P01","P02","P03","P05"),
    [double]$DurationSeconds = 60,
    [double]$DurationScale = 1.0,
    [int]$ColdStartRepetitions = 3,
    [double]$ReadyTimeoutSeconds = 300,
    [string]$OutDir = "",
    [string]$InstallerPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not ("AgentLinkPerfWindow" -as [type])) {
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class AgentLinkPerfWindow {
  [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr hWnd, int nCmdShow);
  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
}
"@ -ErrorAction Stop
}

function Get-ProcessSnapshot {
    $table = @{}; $procMap = @{}
    Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | ForEach-Object {
        $procMap[[int]$_.ProcessId] = [int]$_.ParentProcessId
    }
    Get-Process -ErrorAction SilentlyContinue | ForEach-Object {
        try {
            # PID alone is not an identity: reject inaccessible start times.
            $table[[int]$_.Id] = @{
                CpuS = $_.TotalProcessorTime.TotalSeconds
                StartTicks = $_.StartTime.ToUniversalTime().Ticks
                PrivateMiB = [math]::Round($_.PrivateMemorySize64 / 1MB, 4)
                WorkingSetMiB = [math]::Round($_.WorkingSet64 / 1MB, 4)
                Handles = $_.HandleCount; Name = $_.ProcessName
            }
        } catch { }
    }
    return @{ Table = $table; Ppid = $procMap; Mono = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0 }
}

function Get-Descendants([int[]]$Roots, $PpidMap, $Table) {
    $children = @{}
    foreach ($kv in $PpidMap.GetEnumerator()) {
        $parent = [int]$kv.Value; $child = [int]$kv.Key
        if (-not $Table.ContainsKey($parent) -or -not $Table.ContainsKey($child)) { continue }
        if ($Table[$child].StartTicks -lt $Table[$parent].StartTicks) { continue }
        if (-not $children.ContainsKey($parent)) { $children[$parent] = New-Object System.Collections.ArrayList }
        [void]$children[$parent].Add($child)
    }
    $seen = @{}; $stack = New-Object System.Collections.ArrayList
    foreach ($r in $Roots) { if ($Table.ContainsKey($r)) { [void]$stack.Add($r) } }
    while ($stack.Count -gt 0) {
        $pidItem = $stack[$stack.Count - 1]; $stack.RemoveAt($stack.Count - 1)
        if ($seen.ContainsKey($pidItem)) { continue }
        $seen[$pidItem] = $true
        if ($children.ContainsKey($pidItem)) {
            foreach ($c in $children[$pidItem]) { [void]$stack.Add($c) }
        }
    }
    return $seen.Keys
}

function Get-OwnedProcessIds($Snapshot, $Handle) {
    $root = [int]$Handle.Proc.Id; $table = $Snapshot.Table
    $tree = @()
    if ($null -ne $Handle.StartTicks -and $table.ContainsKey($root) -and $table[$root].StartTicks -eq $Handle.StartTicks) {
        $tree = @(Get-Descendants -Roots @($root) -PpidMap $Snapshot.Ppid -Table $table)
    }
    # A reparented WebView2 process is attributable only by this run's unique
    # user-data directory, an exact path boundary, and its creation time.
    $matched = New-Object System.Collections.ArrayList
    $wvProfile = [IO.Path]::GetFullPath($Handle.WebViewProfile).TrimEnd([IO.Path]::DirectorySeparatorChar)
    $allCim = Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue
    foreach ($row in $allCim) {
        $id = [int]$row.ProcessId
        if ($null -eq $Handle.StartTicks) { continue }
        if (-not $table.ContainsKey($id) -or $table[$id].StartTicks -lt $Handle.StartTicks) { continue }
        $cmd = [string]$row.CommandLine
        if ($cmd -match '(?:^|\s)--user-data-dir=(?:"([^"]+)"|([^\s]+))') {
            $arg = if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
            try {
                $path = [IO.Path]::GetFullPath($arg).TrimEnd([IO.Path]::DirectorySeparatorChar)
                if ($path.Equals($wvProfile, [StringComparison]::OrdinalIgnoreCase) -or
                    $path.StartsWith($wvProfile + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
                    [void]$matched.Add($id)
                }
            } catch { }
        }
    }
    return @($tree + @($matched.ToArray()) | Select-Object -Unique)
}

function Get-UnexpectedManagedProcessIds($Snapshot, $Handle, [int[]]$OwnedIds) {
    $root = [int]$Handle.Proc.Id
    $unexpected = New-Object System.Collections.ArrayList
    foreach ($id in $OwnedIds) {
        if ($id -eq $root) { continue }
        if (-not $Snapshot.Table.ContainsKey($id)) { continue }
        # WebView2 runtime processes are expected only because they were
        # attributed by the exact tree or this run's unique user-data dir.
        if ($Snapshot.Table[$id].Name -eq "msedgewebview2") { continue }
        [void]$unexpected.Add($id)
    }
    return @($unexpected.ToArray())
}

function Protect-OwnerPrivateDirectory([string]$Path) {
    # The real desktop rejects credential/state directories with inherited
    # broad ACLs from %TEMP% (sandbox users, ALL APPLICATION PACKAGES, ...).
    # Match the application's own contract: protected DACL, only SYSTEM,
    # Administrators and the current user, inherited by run-owned children.
    $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $inheritance = [System.Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $propagation = [System.Security.AccessControl.PropagationFlags]::None
    foreach ($trustee in @(
        $sid,
        [System.Security.Principal.SecurityIdentifier]'S-1-5-18',
        [System.Security.Principal.SecurityIdentifier]'S-1-5-32-544'
    )) {
        $rule = New-Object System.Security.AccessControl.FileSystemAccessRule(
            $trustee,
            [System.Security.AccessControl.FileSystemRights]::FullControl,
            $inheritance,
            $propagation,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        $acl.AddAccessRule($rule)
    }
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        Set-Acl -LiteralPath $Path -AclObject $acl
    } else {
        (Get-Item -LiteralPath $Path -Force).SetAccessControl($acl)
    }
}

function Get-JsonField($Object, [string]$Name) {
    if ($null -ne $Object -and $null -ne $Object.PSObject.Properties[$Name]) { return $Object.$Name }
    return $null
}

function Get-WindowsBuildReceiptCheck([string]$ExePath, [string]$SourceRoot) {
    $directory = Split-Path -Parent $ExePath
    $empty = [ordered]@{
        status = "unverified"; reason = $null; receipt_sha256 = $null; checks = $null
        binary_sha256 = [ordered]@{ "agentlink-desktop.exe" = $null; "agentlink.exe" = $null; "agentlink-mcp.exe" = $null }
    }
    $python = $env:AGENTLINK_PERF_PYTHON
    if ([string]::IsNullOrWhiteSpace($python)) {
        $command = Get-Command python -ErrorAction SilentlyContinue
        if ($null -ne $command) { $python = $command.Source }
    }
    if ([string]::IsNullOrWhiteSpace($python)) {
        $empty.reason = "Python interpreter unavailable for build receipt verification"
        return $empty
    }
    $verifier = Join-Path $PSScriptRoot "verify-receipt.py"
    try {
        $output = & $python $verifier --repo $SourceRoot --directory $directory 2>$null | Out-String
        if ([string]::IsNullOrWhiteSpace($output)) { throw "empty receipt verifier output" }
        $parsed = $output | ConvertFrom-Json -ErrorAction Stop
        $rawHashes = Get-JsonField $parsed "binary_sha256"
        $binaries = [ordered]@{}
        foreach ($name in @("agentlink-desktop.exe","agentlink.exe","agentlink-mcp.exe")) {
            $binaries[$name] = [string](Get-JsonField $rawHashes $name)
            if ([string]::IsNullOrEmpty($binaries[$name])) { $binaries[$name] = $null }
        }
        $parsedChecks = Get-JsonField $parsed "checks"
        $checks = $null
        if ($null -ne $parsedChecks) {
            $checks = [ordered]@{}
            foreach ($property in $parsedChecks.PSObject.Properties) { $checks[$property.Name] = [bool]$property.Value }
        }
        return [ordered]@{
            status = [string](Get-JsonField $parsed "status")
            reason = Get-JsonField $parsed "reason"
            receipt_sha256 = Get-JsonField $parsed "receipt_sha256"
            checks = $checks
            binary_sha256 = $binaries
        }
    } catch {
        $empty.reason = "receipt verification failed: $($_.Exception.Message)"
        return $empty
    }
}

function Get-WindowHidden([IntPtr]$Hwnd, $Handle) {
    if ($Hwnd -eq [IntPtr]::Zero -or -not [AgentLinkPerfWindow]::IsWindow($Hwnd)) { return $null }
    [uint32]$ownerPid = 0
    [void][AgentLinkPerfWindow]::GetWindowThreadProcessId($Hwnd, [ref]$ownerPid)
    if ($ownerPid -ne [uint32]$Handle.Proc.Id) { return $null }
    try {
        $process = Get-Process -Id $ownerPid -ErrorAction Stop
        if ($process.StartTime.ToUniversalTime().Ticks -ne $Handle.StartTicks) { return $null }
    } catch { return $null }
    return (-not [AgentLinkPerfWindow]::IsWindowVisible($Hwnd) -or [AgentLinkPerfWindow]::IsIconic($Hwnd))
}

function Get-NativeMetric($Handle) {
    if (-not (Test-Path -LiteralPath $Handle.MetricsFile -PathType Leaf)) { return $null }
    # A concurrent JSONL append can leave one incomplete final line.
    $rows = @(Get-Content -LiteralPath $Handle.MetricsFile -Tail 4 -ErrorAction SilentlyContinue)
    for ($i = $rows.Count - 1; $i -ge 0; $i--) {
        try {
            $row = $rows[$i] | ConvertFrom-Json -ErrorAction Stop
            $age = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - [long]$row.ts_unix_ms
            if ($age -ge 0 -and $age -le 1500 -and $row.ts_unix_ms -ge $Handle.SpawnMs) { return $row }
        } catch { }
    }
    return $null
}

function Get-MetricField($Row, [string]$Key, [string]$Section = "desktop") {
    if ($null -eq $Row) { return $null }
    $group = $Row.PSObject.Properties[$Section]
    if ($null -eq $group -or $null -eq $group.Value) { return $null }
    $field = $group.Value.PSObject.Properties[$Key]
    if ($null -eq $field) { return $null }
    return $field.Value
}

function Get-CounterDelta($First, $Last, [string]$Key) {
    $a = Get-MetricField $First $Key; $b = Get-MetricField $Last $Key
    if ($null -eq $a -or $null -eq $b -or $b -lt $a) { return $null }
    return ([double]$b - [double]$a)
}

function Wait-AppReady($Handle, [double]$TimeoutSeconds) {
    # Cold start is not a fixed delay: on Windows the first run validates the
    # owner-private profile through many sequential ACL checks before the
    # WebView and its native first-state IPC exist. Sample before measuring so
    # a slow but healthy startup is never reported as missing native counters.
    $started = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $deadline = $started + [long]($TimeoutSeconds * 1000)
    while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $deadline) {
        if ($Handle.Proc.HasExited) { break }
        $native = Get-NativeMetric $Handle
        if ((Get-MetricField $native "webview_ready") -eq $true) {
            $Handle.Proc.Refresh()
            if ($Handle.Proc.MainWindowHandle -ne [IntPtr]::Zero) {
                return @{ Ready = $true; WaitedMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $started }
            }
        }
        Start-Sleep -Milliseconds 200
    }
    return @{ Ready = $false; WaitedMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $started }
}

function Measure-Window($Handle, [double]$Seconds, [IntPtr]$Hwnd = [IntPtr]::Zero) {
    $RootPid = [int]$Handle.Proc.Id
    $firstMetric = Get-NativeMetric $Handle; $lastMetric = $firstMetric
    $hiddenVerified = 0; $visibleVerified = 0; $nativeSamples = 0; $absentSamples = 0; $sampleCount = 0
    $unexpectedPeak = $null; $unexpectedDetails = @{}
    $lastSampleMetricMs = 0
    $memoryPeaks = @{}
    $end = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0 + $Seconds
    $prev = Get-ProcessSnapshot
    $intervals = New-Object System.Collections.ArrayList
    while (([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0) -lt $end) {
        Start-Sleep -Milliseconds 1000
        $cur = Get-ProcessSnapshot
        $wall = $cur.Mono - $prev.Mono
        if ($wall -gt 0) {
            $allIds = @(Get-OwnedProcessIds $cur $Handle)
            $unexpectedIds = @(Get-UnexpectedManagedProcessIds $cur $Handle $allIds)
            $unexpectedCount = $unexpectedIds.Count
            if ($null -eq $unexpectedPeak -or $unexpectedCount -gt $unexpectedPeak) { $unexpectedPeak = $unexpectedCount }
            foreach ($uid in $unexpectedIds) {
                if (-not $unexpectedDetails.ContainsKey([string]$uid)) {
                    $unexpectedDetails[[string]$uid] = [ordered]@{
                        pid = [int]$uid
                        name = if ($cur.Table.ContainsKey($uid)) { $cur.Table[$uid].Name } else { $null }
                    }
                }
            }
            $sampleCount++
            $native = Get-NativeMetric $Handle
            if ($null -ne $native -and [long]$native.ts_unix_ms -gt $lastSampleMetricMs) {
                $lastSampleMetricMs = [long]$native.ts_unix_ms
                if ($null -eq $firstMetric) { $firstMetric = $native }
                $lastMetric = $native
                $visible = Get-MetricField $native "window_visible"
                if ($visible -is [bool]) {
                    $nativeSamples++
                    $osHidden = Get-WindowHidden $Hwnd $Handle
                    if ($osHidden -eq $true -and $visible -eq $false) { $hiddenVerified++ }
                    if ($osHidden -eq $false -and $visible -eq $true) { $visibleVerified++ }
                }
                if ((Get-MetricField $native "shared_endpoint_present") -eq $false) { $absentSamples++ }
                $memory = $native.PSObject.Properties["transfer_memory"]
                if ($null -ne $memory -and $null -ne $memory.Value) {
                    foreach ($property in $memory.Value.PSObject.Properties) {
                        if ($property.Value -is [ValueType]) {
                            if (-not $memoryPeaks.ContainsKey($property.Name) -or $property.Value -gt $memoryPeaks[$property.Name]) { $memoryPeaks[$property.Name] = $property.Value }
                        }
                    }
                }
            }
            $cpuDelta = 0.0
            $coreDelta = 0.0
            $privateSum = 0.0
            $wsSum = 0.0
            $handlesSum = 0
            $coreFound = $false
            foreach ($id in $allIds) {
                if ($prev.Table.ContainsKey($id) -and $cur.Table.ContainsKey($id) -and $prev.Table[$id].StartTicks -eq $cur.Table[$id].StartTicks) {
                    $cpuDelta += [math]::Max(0.0, ($cur.Table[$id].CpuS - $prev.Table[$id].CpuS))
                }
            }
            if ($cur.Table.ContainsKey($RootPid) -and $prev.Table.ContainsKey($RootPid) -and $cur.Table[$RootPid].StartTicks -eq $Handle.StartTicks -and $prev.Table[$RootPid].StartTicks -eq $Handle.StartTicks) {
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
    $privMean = ($intervals | ForEach-Object { $_.PrivateMiB } | Measure-Object -Average).Average
    $privPeak = ($intervals | ForEach-Object { $_.PrivateMiB } | Measure-Object -Maximum).Maximum
    $wsMean = ($intervals | ForEach-Object { $_.WsMiB } | Measure-Object -Average).Average
    $handlePeak = ($intervals | ForEach-Object { $_.Handles } | Measure-Object -Maximum).Maximum
    $procPeak = ($intervals | ForEach-Object { $_.Count } | Measure-Object -Maximum).Maximum
    $metricSpan = if ($null -ne $firstMetric -and $null -ne $lastMetric) { ([double]$lastMetric.ts_unix_ms - [double]$firstMetric.ts_unix_ms) / 1000.0 } else { 0.0 }
    $probeDelta = Get-CounterDelta $firstMetric $lastMetric "shared_discovery_probes"
    $sharedDelta = Get-CounterDelta $firstMetric $lastMetric "shared_tauri_ipc_requests"
    $stateDelta = Get-CounterDelta $firstMetric $lastMetric "state_ipc_requests"
    $reasonDeltas = @{}
    $firstReasons = Get-MetricField $firstMetric "shared_probe_reasons"
    $lastReasons = Get-MetricField $lastMetric "shared_probe_reasons"
    if ($null -ne $firstReasons -and $null -ne $lastReasons) {
        foreach ($property in $lastReasons.PSObject.Properties) {
            $prior = $firstReasons.PSObject.Properties[$property.Name]
            if ($null -ne $prior -and $property.Value -ge $prior.Value) { $reasonDeltas[$property.Name] = [long]$property.Value - [long]$prior.Value }
        }
    }
    return @{
        duration_seconds = [math]::Round($wallSum, 2)
        cpu_average = if ($wallSum -gt 0) { [math]::Round(($cpuSum / $wallSum) * 100.0, 4) } else { $null }
        core_cpu_average = if ($coreWall -gt 0) { [math]::Round(($coreSum / $coreWall) * 100.0, 4) } else { $null }
        memory_private_mib = if ($privMean -ne $null) { [math]::Round($privMean, 3) } else { $null }
        memory_working_set_mib = if ($wsMean -ne $null) { [math]::Round($wsMean, 3) } else { $null }
        memory_private_peak_mib = $privPeak
        max_handle_count = $handlePeak
        max_process_count = $procPeak
        state_materializations = Get-CounterDelta $firstMetric $lastMetric "state_materialization_passes"
        ipc_requests = $stateDelta
        state_ipc_per_min = if ($metricSpan -gt 0 -and $null -ne $stateDelta) { [math]::Round(60*$stateDelta/$metricSpan, 4) } else { $null }
        shared_probe_reason_deltas = $reasonDeltas
        database_reads = $null
        daemon_absent_probes_per_min = if ($metricSpan -gt 0 -and $null -ne $probeDelta) { [math]::Round(60*$probeDelta/$metricSpan, 4) } else { $null }
        shared_tauri_ipc_per_min = if ($metricSpan -gt 0 -and $null -ne $sharedDelta) { [math]::Round(60*$sharedDelta/$metricSpan, 4) } else { $null }
        window_hidden_fraction = if ($sampleCount -gt 0 -and $Hwnd -ne [IntPtr]::Zero) { $hiddenVerified / [double]$sampleCount } else { $null }
        window_visible_fraction = if ($sampleCount -gt 0 -and $Hwnd -ne [IntPtr]::Zero) { $visibleVerified / [double]$sampleCount } else { $null }
        native_visibility_samples = $nativeSamples; sampled_intervals = $sampleCount
        daemon_absent_samples = $absentSamples
        native_metric_span_seconds = $metricSpan
        transfer_memory_peaks = $memoryPeaks
        native_metrics_file = $Handle.MetricsFile
        unexpected_managed_processes = $unexpectedPeak
        unexpected_managed_details = @($unexpectedDetails.Values)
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
    $tag = [guid]::NewGuid().ToString("N")
    $tmp = Join-Path $env:TEMP ("alp-win-" + $tag)
    $wvProfile = Join-Path $tmp "webview"
    $metricsFile = Join-Path (Resolve-Path -LiteralPath $OutDir).Path ("metrics-" + $tag + ".jsonl")
    New-Item -ItemType Directory -Path $tmp | Out-Null
    Protect-OwnerPrivateDirectory $tmp
    foreach ($dir in @($wvProfile, (Join-Path $tmp "local"), (Join-Path $tmp "roaming"))) {
        New-Item -ItemType Directory -Path $dir | Out-Null
    }
    $saved = @{}
    $names = @("HOME","USERPROFILE","LOCALAPPDATA","APPDATA","WEBVIEW2_USER_DATA_FOLDER","AGENTLINK_DATA_DIR","RUST_LOG","AGENTLINK_PERF_METRICS_FILE")
    $names += @(Get-ChildItem Env: | Where-Object { $_.Name -like "AGENTLINK_*" } | ForEach-Object { $_.Name })
    foreach ($name in ($names | Select-Object -Unique)) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
        [Environment]::SetEnvironmentVariable($name, $null, "Process")
        # PowerShell 7 keeps a present-but-empty provider entry when only the
        # .NET API clears it; remove the provider entry so children do not see
        # an inherited key at all (5.1 is unaffected by the extra removal).
        Remove-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
    }
    try {
        $env:HOME = $tmp; $env:USERPROFILE = $tmp
        $env:LOCALAPPDATA = Join-Path $tmp "local"; $env:APPDATA = Join-Path $tmp "roaming"
        $env:WEBVIEW2_USER_DATA_FOLDER = $wvProfile
        $env:AGENTLINK_PERF_METRICS_FILE = $metricsFile
        $env:RUST_LOG = "warn"
        $spawnMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $p = Start-Process -FilePath $AppExe -WorkingDirectory (Split-Path -Parent $AppExe) -PassThru
        $startTicks = $null
        try {
            # A process that exits immediately no longer exposes StartTime. Keep
            # the handle for diagnostics, but never attribute a guessed PID.
            $p.Refresh()
            if ($p.HasExited) {
                $startTicks = $null
            } else {
                $startTicks = $p.StartTime.ToUniversalTime().Ticks
            }
        } catch { $startTicks = $null }
        return @{ Proc = $p; TmpHome = $tmp; WebViewProfile = $wvProfile; MetricsFile = $metricsFile; StartTicks = $startTicks; SpawnMs = $spawnMs }
    } catch {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        throw
    } finally {
        foreach ($name in $saved.Keys) {
            if ($null -eq $saved[$name]) {
                [Environment]::SetEnvironmentVariable($name, $null, "Process")
                Remove-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
            } else {
                [Environment]::SetEnvironmentVariable($name, $saved[$name], "Process")
            }
        }
    }
}

function Stop-IsolatedApp($Handle) {
    $snap = Get-ProcessSnapshot
    foreach ($id in @(Get-OwnedProcessIds $snap $Handle)) {
        try {
            $current = Get-Process -Id $id -ErrorAction Stop
            if ($current.StartTime.ToUniversalTime().Ticks -eq $snap.Table[$id].StartTicks) {
                Stop-Process -InputObject $current -Force -ErrorAction SilentlyContinue
            }
        } catch { }
    }
    # Wait briefly for the OS to release handles before deciding that an
    # attributed process survived. Only exact snapshot identities are queried.
    $remaining = @()
    $deadline = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + 2000
    while ($true) {
        $remaining = @(Get-OwnedProcessIds (Get-ProcessSnapshot) $Handle)
        if ($remaining.Count -eq 0 -or [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -ge $deadline) { break }
        Start-Sleep -Milliseconds 100
    }
    # If a verified process could not be stopped, preserve its private test
    # directory instead of removing live state. Raw metrics stay in OutDir.
    if ($remaining.Count -eq 0) {
        for ($attempt = 0; $attempt -lt 5; $attempt++) {
            Remove-Item -LiteralPath $Handle.TmpHome -Recurse -Force -ErrorAction SilentlyContinue
            if (-not (Test-Path -LiteralPath $Handle.TmpHome)) { break }
            Start-Sleep -Milliseconds 100
        }
    } else {
        Write-Warning "Isolated processes remain; retaining this run's test profile"
    }
}

if ($MyInvocation.InvocationName -ne '.') {
if (-not (Test-Path -LiteralPath $AppExe -PathType Leaf)) {
    throw "App executable not found: $AppExe"
}
$AppExe = (Resolve-Path -LiteralPath $AppExe).Path
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $stamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $OutDir = Join-Path (Get-Location) "target/perf-results/windows-$stamp"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# `powershell -File run.ps1 -Scenario P01,P02` passes the comma list as one
# string under -File; split it so the documented command really runs each ID.
$Scenario = @($Scenario | ForEach-Object { ([string]$_).Split(',') } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$sourceRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "../../..")).Path
$identityBefore = Get-WindowsBuildReceiptCheck $AppExe $sourceRoot

$results = New-Object System.Collections.ArrayList
foreach ($id in $Scenario) {
    if ($id -eq "P01") {
        $times = New-Object System.Collections.ArrayList
        $readyTimes = New-Object System.Collections.ArrayList
        for ($i = 0; $i -lt $ColdStartRepetitions; $i++) {
            $h = Start-IsolatedApp
            try {
                $seenWv2 = $false
                $nextWvCheck = 0
                $deadline = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + [long]($ReadyTimeoutSeconds * 1000)
                while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $deadline) {
                    if ($h.Proc.HasExited) {
                        Write-Warning "P01 run $i exited before WebView2 readiness"
                        break
                    }
                    $native = Get-NativeMetric $h
                    $readyAt = Get-MetricField $native "webview_ready_unix_ms"
                    if ((Get-MetricField $native "webview_ready") -eq $true -and $null -ne $readyAt -and $readyAt -ge $h.SpawnMs) {
                        [void]$readyTimes.Add(([long]$readyAt - $h.SpawnMs))
                        break
                    }
                    if (-not $seenWv2 -and [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -ge $nextWvCheck) {
                        $nextWvCheck = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + 1000
                        $candidates = @(Get-Process -Name "msedgewebview2" -ErrorAction SilentlyContinue)
                        if ($candidates.Count -gt 0) {
                            $snap = Get-ProcessSnapshot
                            $tree = @(Get-OwnedProcessIds $snap $h)
                            foreach ($tid in $tree) {
                                if ($snap.Table.ContainsKey($tid) -and $snap.Table[$tid].Name -eq "msedgewebview2") {
                                    [void]$times.Add(([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $h.SpawnMs))
                                    $seenWv2 = $true
                                    break
                                }
                            }
                        }
                    }
                    Start-Sleep -Milliseconds 50
                }
                if (-not $seenWv2) { Write-Warning "P01 run $i timed out waiting for WebView2 process" }
            } finally { Stop-IsolatedApp $h }
        }
        $complete = $readyTimes.Count -eq $ColdStartRepetitions
        $r = New-Result "P01" $(if ($complete) { "measured" } else { "partial" }) $(if ($complete) { $null } else { "native first-state IPC was not observed for every repetition" })
        $mean = ($times | Measure-Object -Average).Average
        $readyMean = ($readyTimes | Measure-Object -Average).Average
        $r.duration_seconds = if ($readyTimes.Count -gt 0) { [math]::Round(($readyTimes | Measure-Object -Sum).Sum / 1000.0, 3) } else { $null }
        $r.observations = @{ first_webview2_process_ms_values = @($times); first_webview2_process_ms_mean = $mean; cold_start_ms_values = @($readyTimes); cold_start_ms_mean = $readyMean; definition = "process launch to native first-state IPC, not interactive DOM readiness" }
        [void]$results.Add($r)
    } elseif ($id -in @("P02","P03","P05")) {
        $h = Start-IsolatedApp
        try {
            $ready = Wait-AppReady $h $ReadyTimeoutSeconds
            $readyWaitMs = $ready.WaitedMs
            $seconds = [math]::Max(2.0, $DurationSeconds * $DurationScale)
            if ($id -eq "P02") {
                $h.Proc.Refresh()
                $hwnd = $h.Proc.MainWindowHandle
                $m = Measure-Window $h $seconds $hwnd
                $verified = $ready.Ready -and $null -ne $m.core_cpu_average -and $null -ne $m.ipc_requests -and $null -ne $m.window_visible_fraction -and $m.window_visible_fraction -ge 0.8
                $r = New-Result "P02" $(if ($verified) { "measured" } else { "partial" }) $(if ($verified) { $null } else { "root CPU, native counters or verified visible foreground unavailable" })
                foreach ($k in $m.Keys) { $r[$k] = $m[$k] }
                $r.observations = @{ condition = "visible foreground window, isolated profile"; app_ready = $ready.Ready; ready_wait_ms = $readyWaitMs }
                [void]$results.Add($r)
            } elseif ($id -eq "P03") {
                $h.Proc.Refresh()
                $hwnd = $h.Proc.MainWindowHandle
                $ownedWindow = Get-WindowHidden $hwnd $h
                $hidePosted = $false
                if ($null -ne $ownedWindow) { $hidePosted = [AgentLinkPerfWindow]::ShowWindowAsync($hwnd, 0) }
                Start-Sleep -Seconds 2
                $m = Measure-Window $h $seconds $hwnd
                if ($hidePosted -and ($null -ne (Get-WindowHidden $hwnd $h))) { [void][AgentLinkPerfWindow]::ShowWindowAsync($hwnd, 5) }
                $verified = $hidePosted -and $null -ne $m.window_hidden_fraction -and $m.window_hidden_fraction -ge 0.8
                $r = New-Result "P03" $(if ($verified) { "measured" } else { "partial" }) $(if ($verified) { $null } else { "OS window ownership/visibility and native window_visible did not corroborate hidden state for >=80% of intervals" })
                foreach ($k in $m.Keys) { $r[$k] = $m[$k] }
                $r.observations = @{ hwnd = [string]$hwnd; hide_request_posted = $hidePosted; state_ipc_per_min = $m.state_ipc_per_min; app_ready = $ready.Ready; ready_wait_ms = $readyWaitMs; hidden_evidence = "IsWindowVisible/IsIconic and fresh native window_visible must both agree; missing samples count as unverified" }
                [void]$results.Add($r)
            } else {
                $h.Proc.Refresh()
                $hwnd = $h.Proc.MainWindowHandle
                $fg = Measure-Window $h $seconds $hwnd
                $h.Proc.Refresh()
                $hwnd = $h.Proc.MainWindowHandle
                $hidePosted = $false
                if ($null -ne (Get-WindowHidden $hwnd $h)) { $hidePosted = [AgentLinkPerfWindow]::ShowWindowAsync($hwnd, 0) }
                Start-Sleep -Seconds 2
                $bg = Measure-Window $h $seconds $hwnd
                if ($hidePosted -and ($null -ne (Get-WindowHidden $hwnd $h))) { [void][AgentLinkPerfWindow]::ShowWindowAsync($hwnd, 5) }
                $fgVerified = $ready.Ready -and $null -ne $fg.window_visible_fraction -and $fg.window_visible_fraction -ge 0.8 -and $fg.sampled_intervals -gt 0 -and ($fg.daemon_absent_samples / [double]$fg.sampled_intervals) -ge 0.8 -and $null -ne $fg.daemon_absent_probes_per_min -and $null -ne $fg.shared_tauri_ipc_per_min
                $bgVerified = $bg.sampled_intervals -gt 0 -and ($bg.daemon_absent_samples / [double]$bg.sampled_intervals) -ge 0.8 -and $hidePosted -and $null -ne $bg.window_hidden_fraction -and $bg.window_hidden_fraction -ge 0.8 -and $null -ne $bg.daemon_absent_probes_per_min
                $verified = $fgVerified -and $bgVerified
                $r = New-Result "P05" $(if ($verified) { "measured" } else { "partial" }) $(if ($verified) { $null } else { "daemon absence, native counters or hidden phase not verified" })
                foreach ($k in $fg.Keys) { $r[$k] = $fg[$k] }
                $r.unexpected_managed_processes = if ($null -ne $fg.unexpected_managed_processes -and $null -ne $bg.unexpected_managed_processes) { [math]::Max($fg.unexpected_managed_processes, $bg.unexpected_managed_processes) } else { $null }
                $r.observations = @{ foreground = $fg; background = $bg; foreground_shared_tauri_ipc_per_min = $fg.shared_tauri_ipc_per_min; background_discovery_probes_per_min = $bg.daemon_absent_probes_per_min; daemon_absence_verified = $verified; app_ready = $ready.Ready; ready_wait_ms = $readyWaitMs }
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
$binaryHashes = [ordered]@{}
foreach ($name in @("agentlink-desktop.exe","agentlink.exe","agentlink-mcp.exe")) {
    $file = Join-Path (Split-Path -Parent $AppExe) $name
    if (Test-Path -LiteralPath $file -PathType Leaf) { $binaryHashes[$name] = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() }
    else { $binaryHashes[$name] = $null }
}
$identityAfter = Get-WindowsBuildReceiptCheck $AppExe $sourceRoot
$beforeVerified = $identityBefore.status -eq "verified"
$afterVerified = $identityAfter.status -eq "verified"
$hashesMatch = $beforeVerified -and $afterVerified
if ($hashesMatch) {
    foreach ($name in @("agentlink-desktop.exe","agentlink.exe","agentlink-mcp.exe")) {
        $expected = [string]$binaryHashes[$name]
        if ([string]::IsNullOrEmpty($expected) -or
            [string]$identityBefore.binary_sha256[$name] -ne $expected -or
            [string]$identityAfter.binary_sha256[$name] -ne $expected) { $hashesMatch = $false }
    }
    if ([string]$identityBefore.receipt_sha256 -ne [string]$identityAfter.receipt_sha256) { $hashesMatch = $false }
}
$identityVerified = $beforeVerified -and $afterVerified -and $hashesMatch
$identityReason = $null
if (-not $identityVerified) {
    $identityReason = if (-not $beforeVerified) { [string]$identityBefore.reason }
        elseif (-not $afterVerified) { [string]$identityAfter.reason }
        else { "executed binary hashes or receipt changed during sampling" }
}
$sourceReference = [ordered]@{ git_head = $null; dirty_files = $null; locks_sha256 = @{} }
if (Get-Command git -ErrorAction SilentlyContinue) {
    $head = & git -C $sourceRoot rev-parse HEAD 2>$null
    if ($LASTEXITCODE -eq 0) { $sourceReference.git_head = [string]$head }
    $dirty = @(& git -C $sourceRoot status --porcelain 2>$null)
    if ($LASTEXITCODE -eq 0) { $sourceReference.dirty_files = $dirty.Count }
}
foreach ($name in @("Cargo.lock","Cargo.toml","frontend/pnpm-lock.yaml")) {
    $file = Join-Path $sourceRoot $name
    if (Test-Path -LiteralPath $file -PathType Leaf) { $sourceReference.locks_sha256[$name] = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() }
}
$metadata = [ordered]@{
    build_identity = [ordered]@{
        status = $(if ($identityVerified) { "verified" } else { "unverified" })
        binary_sha256 = $binaryHashes
        receipt_path = (Join-Path (Split-Path -Parent $AppExe) "build-receipt.json")
        receipt_sha256 = $(if ($afterVerified) { [string]$identityAfter.receipt_sha256 } else { $null })
        verified_before_run = $beforeVerified
        verified_after_run = $afterVerified
        executed_directory = (Split-Path -Parent $AppExe)
        checks_before = $identityBefore.checks
        checks_after = $identityAfter.checks
        reason = $identityReason
        checkout_reference = $sourceReference
        note = "Verified only when the canonical three executables and their adjacent build receipt match the current clean checkout before and after sampling; otherwise unverified."
    }
    platform = "Windows"
    os_version = [Environment]::OSVersion.VersionString
    logical_cores = [Environment]::ProcessorCount
    app_path = $AppExe
    duration_scale = $DurationScale
    ready_timeout_seconds = $ReadyTimeoutSeconds
    installer_nsis_mib = $installerMiB
    generated_at = (Get-Date).ToUniversalTime().ToString("o")
}
$payload = [ordered]@{ schema_version = 1; generated_at_unix_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); metadata = $metadata; results = $results }
$outFile = Join-Path $OutDir "results.json"
$payload | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $outFile -Encoding UTF8
Write-Host "Wrote $outFile"

}
