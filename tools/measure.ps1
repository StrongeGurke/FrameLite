# Measures CPU, RAM and VRAM of the given processes over a time window.
#   .\tools\measure.ps1 -Name frame-lite -Seconds 20
# CPU comes from the cycle counter. The usual process time only advances in 15.6 ms steps, which is
# pure chance for programs that work less than 1 ms per frame.
param(
    [Parameter(Mandatory)][string[]]$Name,
    [int[]]$Id,
    [int]$Seconds = 20
)
$api = Add-Type -Name Cycles -Namespace Tools -PassThru -MemberDefinition '
[DllImport("kernel32")] public static extern bool QueryProcessCycleTime(IntPtr process, out ulong cycles);'
function Read-Cycles($p) { $c = [uint64]0; if ($api::QueryProcessCycleTime($p.Handle, [ref]$c)) { $c } }

$perMs = (Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0').'~MHz' * 1000
$processes = Get-Process -Name $Name -ErrorAction SilentlyContinue | Where-Object { -not $Id -or $_.Id -in $Id }
$before = @{}
$processes | ForEach-Object { $before[$_.Id] = Read-Cycles $_ }
$clock = [Diagnostics.Stopwatch]::StartNew()
Start-Sleep -Seconds $Seconds
$elapsed = $clock.Elapsed.TotalMilliseconds
$after = @{}
$processes | ForEach-Object { $_.Refresh(); $after[$_.Id] = Read-Cycles $_ }

$private = @{}; $gpu = @{}
Get-CimInstance Win32_PerfRawData_PerfProc_Process | ForEach-Object { $private[[int]$_.IDProcess] = $_.WorkingSetPrivate }
Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -ErrorAction SilentlyContinue |
    ForEach-Object { if ($_.Name -match 'pid_(\d+)_') { $gpu[[int]$Matches[1]] += $_.DedicatedUsage } }

$processes | Where-Object { -not $_.HasExited } | ForEach-Object {
    $ms = ($after[$_.Id] - $before[$_.Id]) / $perMs
    [pscustomobject]@{
        Process      = $_.ProcessName
        PID          = $_.Id
        'CPU %'      = [math]::Round(100 * $ms / $elapsed / [Environment]::ProcessorCount, 3)
        'CPU ms/s'   = [math]::Round(1000 * $ms / $elapsed, 2)
        'TaskMgr MB' = [math]::Round($private[$_.Id] / 1MB, 1)
        'Commit MB'  = [math]::Round($_.PrivateMemorySize64 / 1MB, 1)
        'VRAM MB'    = [math]::Round($gpu[$_.Id] / 1MB, 1)
        Threads      = $_.Threads.Count
    }
} | Format-Table -AutoSize
