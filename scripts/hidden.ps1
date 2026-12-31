<#
.SYNOPSIS
  What an oxidows app costs while nobody can see it: CPU use with the window in view, fully covered
  by another window and minimized, and the memory it gains while minimized.
  With -Taskmgr, also checks what must go on meanwhile: the timeline recording, "Hide when
  minimized" with the memory use in the tray, and a fresh picture once the window is back.

.EXAMPLE
  ./scripts/hidden.ps1 -Exe target/release/oxi-taskmgr.exe -Name taskmgr -Taskmgr
#>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Name,
    [string] $OutDir = "hidden",
    [int] $Seconds = 20,
    [switch] $Taskmgr,
    # Report only: never fail (to measure a build without the feature).
    [switch] $ReportOnly
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Hidden -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
delegate bool EnumProc(IntPtr h, IntPtr l);
[DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] static extern int GetWindowTextLength(IntPtr h);
// The app's own window: the visible one with a title (winit also keeps a small untitled one, which
// Process.MainWindowHandle may give).
public static IntPtr Titled(uint pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
        uint p; GetWindowThreadProcessId(h, out p);
        if (p != pid || !IsWindowVisible(h) || GetWindowTextLength(h) == 0) return true;
        found = h; return false;
    }, IntPtr.Zero);
    return found;
}
'@
[Hidden.Win]::SetProcessDPIAware() | Out-Null
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$exePath = (Resolve-Path $Exe).Path
$stderr = Join-Path $OutDir "$Name-stderr.txt"
$problems = @()

# Waits while this script's own windows keep answering.
function Wait-Ms([int] $ms) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 }
}
# CPU time as a share of one core, and the private memory gained, over $Seconds.
function Measure-Phase([string] $what, [int] $time = $Seconds) {
    Wait-Ms 2000
    $script:p.Refresh(); $c0 = $script:p.TotalProcessorTime; $m0 = $script:p.PrivateMemorySize64
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Wait-Ms ($time * 1000)
    $script:p.Refresh()
    if ($script:p.HasExited) { throw "$Name exited while $what" }
    $o = [pscustomobject]@{
        phase     = "$what, $time s"
        core_pct  = [math]::Round(($script:p.TotalProcessorTime - $c0).TotalMilliseconds / $sw.ElapsedMilliseconds * 100, 2)
        gained_kb = [math]::Round(($script:p.PrivateMemorySize64 - $m0) / 1KB)
    }
    Write-Host ("  {0,-24} {1,6} % of a core, {2,7} KB gained" -f $o.phase, $o.core_pct, $o.gained_kb)
    $o
}
function Start-App {
    $script:p = Start-Process -FilePath $exePath -PassThru -RedirectStandardError $stderr
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $script:p.Refresh()
        if ($script:p.HasExited) { throw "$Name exited during startup" }
        $script:h = [Hidden.Win]::Titled($script:p.Id)
        if ($script:h -ne [IntPtr]::Zero) { break }
        if ($sw.Elapsed.TotalSeconds -gt 30) { throw "$Name showed no window" }
        Start-Sleep -Milliseconds 50
    }
    # SWP_NOSIZE | SWP_NOZORDER: into the corner of the runner's small screen.
    [Hidden.Win]::SetWindowPos($script:h, [IntPtr]::Zero, 0, 0, 0, 0, 5) | Out-Null
    [Hidden.Win]::SetForegroundWindow($script:h) | Out-Null
    [Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point 32000, 300
    Wait-Ms 5000
}

$timeline = Join-Path $OutDir "timeline"
$saved = @{ OXI_TASKMGR_TIMING = $env:OXI_TASKMGR_TIMING; OXI_TASKMGR_TIMELINE = $env:OXI_TASKMGR_TIMELINE
    OXI_TASKMGR_TIMELINE_DIR = $env:OXI_TASKMGR_TIMELINE_DIR; OXI_TASKMGR_TAB = $env:OXI_TASKMGR_TAB
    OXI_TASKMGR_INTERVAL_MS = $env:OXI_TASKMGR_INTERVAL_MS }
$cover = $null
try {
    if ($Taskmgr) {
        $env:OXI_TASKMGR_TIMING = "1"; $env:OXI_TASKMGR_TIMELINE = "1"
        $env:OXI_TASKMGR_TIMELINE_DIR = $timeline; $env:OXI_TASKMGR_TAB = "performance"
    }
    Write-Host "${Name}:"
    Start-App
    $rows = @(Measure-Phase "in view")

    $cover = New-Object Windows.Forms.Form -Property @{
        FormBorderStyle = "None"; StartPosition = "Manual"; ShowInTaskbar = $false; TopMost = $true
        BackColor = [Drawing.Color]::Black; Bounds = [Windows.Forms.SystemInformation]::VirtualScreen
    }
    $cover.Show()
    $rows += Measure-Phase "covered"
    if ($Taskmgr) {
        # Recording goes on: a row is written every minute.
        # From the open file: a folder listing shows the old size until the writer closes it.
        $size = {
            $sum = 0
            foreach ($f in Get-ChildItem $timeline -Recurse -File -ErrorAction SilentlyContinue) {
                $s = [IO.File]::Open($f.FullName, "Open", "Read", "ReadWrite, Delete")
                $sum += $s.Length; $s.Dispose()
            }
            $sum
        }
        $before = & $size
        Wait-Ms 62000
        $after = & $size
        Write-Host "  timeline while covered: $before -> $after bytes"
        if (-not ($after -gt $before)) { $problems += "the timeline wrote nothing while the window was covered" }
    }
    $cover.Close(); $cover = $null
    $rows += Measure-Phase "in view again"
    if ($Taskmgr) {
        $log = @(Get-Content $stderr)
        $log | Where-Object { $_ -match '^drawing' } | ForEach-Object { Write-Host "  $_" }
        if (-not ($log -match '^drawing stopped')) { $problems += "drawing did not stop under another window" }
        if (-not ($log -match '^drawing again')) { $problems += "drawing did not start again once the window was back" }
    }

    [Hidden.Win]::ShowWindow($h, 6) | Out-Null # SW_MINIMIZE
    if (-not [Hidden.Win]::IsIconic($h)) { throw "$Name did not minimize" }
    $rows += Measure-Phase "minimized"
    [Hidden.Win]::ShowWindow($h, 9) | Out-Null # SW_RESTORE
    Wait-Ms 1000
    Stop-Process -Id $p.Id -Force

    if ($Taskmgr) {
        # Hide when minimized: the window leaves the taskbar.
        $ini = Join-Path $env:APPDATA "oxidows\taskmgr.ini"
        $old = if (Test-Path $ini) { Get-Content $ini -Raw } else { $null }
        New-Item -ItemType Directory -Force -Path (Split-Path $ini) | Out-Null
        Set-Content $ini "hide_when_minimized=true"
        # Four samples a second, so that keeping them would show.
        $env:OXI_TASKMGR_INTERVAL_MS = "250"
        try {
            Start-App
            [Hidden.Win]::ShowWindow($h, 6) | Out-Null
            Wait-Ms 3000
            $gone = -not [Hidden.Win]::IsWindowVisible($h)
            Write-Host "  hide when minimized: $(if ($gone) { 'hidden' } else { 'still in the taskbar' })"
            if (-not $gone) { $problems += "'Hide when minimized' did not hide the window" }
            $tray = Measure-Phase "in the tray, fast" 60
            $rows += $tray
            if ($tray.gained_kb -gt 10240) { $problems += "memory grew by $($tray.gained_kb) KB in the tray" }
            Stop-Process -Id $p.Id -Force
        } finally {
            if ($null -eq $old) { Remove-Item $ini -ErrorAction SilentlyContinue } else { Set-Content $ini $old -NoNewline }
        }
    }
} finally {
    if ($cover) { $cover.Close() }
    if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force }
    foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
}

$md = "### Out of sight: $Name`n`n| Window | CPU (one core) | Memory gained |`n| --- | --- | --- |`n"
$md += ($rows | ForEach-Object { "| $($_.phase) | $($_.core_pct) % | $($_.gained_kb) KB |" }) -join "`n"
if ($env:GITHUB_STEP_SUMMARY) { "$md`n" | Add-Content $env:GITHUB_STEP_SUMMARY }
Write-Host $md
if ($problems) {
    $problems | ForEach-Object { Write-Host "PROBLEM: $_" }
    if (-not $ReportOnly) { throw "$Name out of sight: $($problems -join '; ')" }
}
