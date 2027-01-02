<#
.SYNOPSIS
  End-to-end drag and drop check for oxi-explorer on a real desktop: a drag out of the file list
  into another program (a plain WinForms window), a drag from another program into the window, and
  drags between the two panes of the split view. Also what needs a real desktop: a click and Delete
  while the app stalls, Ctrl+Z after a paste, and a start with a zip file, also from a network share. The mouse is driven with real input events, so the system's own drag loop runs.

.EXAMPLE
  ./scripts/dnd-test.ps1 -Exe target/release/oxi-explorer.exe -OutDir dnd
#>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [string] $OutDir = "dnd"
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Dnd -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, UIntPtr e);
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
[DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
[DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint flags);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
[DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int attr, out int v, int size);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
'@
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class DndEnum {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int Left, Top, Right, Bottom; }
    // Every top-level window of a process: "handle|class|title|style|exstyle|visible|l,t,r,b"
    public static string[] Of(uint pid) {
        var res = new List<string>();
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p != pid) return true;
            var c = new StringBuilder(256); GetClassName(h, c, 256);
            var t = new StringBuilder(256); GetWindowText(h, t, 256);
            RECT r; GetWindowRect(h, out r);
            res.Add(string.Format("{0}|{1}|{2}|0x{3:x}|0x{4:x}|{5}|{6},{7},{8},{9}", h.ToInt64(), c, t,
                GetWindowLong(h, -16), GetWindowLong(h, -20), IsWindowVisible(h), r.Left, r.Top, r.Right, r.Bottom));
            return true;
        }, IntPtr.Zero);
        return res.ToArray();
    }
}
'@
[Dnd.Win]::SetProcessDPIAware() | Out-Null
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$exePath = (Resolve-Path $Exe).Path

function Under($x, $y) {
    $pt = New-Object Dnd.Win+POINT
    $pt.X = [int]$x; $pt.Y = [int]$y
    $h = [Dnd.Win]::GetAncestor([Dnd.Win]::WindowFromPoint($pt), 2)
    $procId = [uint32]0
    [Dnd.Win]::GetWindowThreadProcessId($h, [ref]$procId) | Out-Null
    $name = (Get-Process -Id $procId -ErrorAction SilentlyContinue).ProcessName
    $r = New-Object Dnd.Win+RECT
    [Dnd.Win]::GetWindowRect($h, [ref]$r) | Out-Null
    "$name [$($r.Left),$($r.Top) $($r.Right),$($r.Bottom)]"
}
function Rect-Of($h) {
    $r = New-Object Dnd.Win+RECT
    [Dnd.Win]::GetWindowRect($h, [ref]$r) | Out-Null
    "[$($r.Left),$($r.Top) $($r.Right),$($r.Bottom)]"
}
# The runner's screenshots can't be downloaded; only dump one into the log when asked (large).
function Dump-Shot($name) {
    if (-not $env:DND_DUMP) { return }
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $small = New-Object Drawing.Bitmap $bmp, ([int]($b.Width / 2)), ([int]($b.Height / 2))
    $codec = [Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object MimeType -eq "image/jpeg"
    $ep = New-Object Drawing.Imaging.EncoderParameters 1
    $ep.Param[0] = New-Object Drawing.Imaging.EncoderParameter ([Drawing.Imaging.Encoder]::Quality), 40L
    $ms = New-Object IO.MemoryStream
    $small.Save($ms, $codec, $ep)
    $text = [Convert]::ToBase64String($ms.ToArray())
    Write-Host "SHOT-BEGIN $name"
    for ($i = 0; $i -lt $text.Length; $i += 3000) { Write-Host $text.Substring($i, [Math]::Min(3000, $text.Length - $i)) }
    Write-Host "SHOT-END $name"
    $g.Dispose(); $bmp.Dispose(); $small.Dispose()
}
function Shot($name) {
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path $OutDir "$name.png"), [Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}
function Mouse-To($x, $y) { [Dnd.Win]::SetCursorPos([int]$x, [int]$y) | Out-Null }
function Mouse-Down { [Dnd.Win]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero) }
function Key-Down($vk) { [Dnd.Win]::keybd_event([byte]$vk, 0, 0, [UIntPtr]::Zero) }
function Key-Up($vk) { [Dnd.Win]::keybd_event([byte]$vk, 0, 2, [UIntPtr]::Zero) }
function Mouse-Up { [Dnd.Win]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero) }
function Mouse-Glide($x0, $y0, $x1, $y1, $steps = 25) {
    for ($i = 1; $i -le $steps; $i++) {
        Mouse-To ($x0 + ($x1 - $x0) * $i / $steps) ($y0 + ($y1 - $y0) * $i / $steps)
        Start-Sleep -Milliseconds 25
    }
}
function Wait-Log($path, $pattern, $seconds) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        if ((Test-Path $path) -and (Select-String -Path $path -Pattern $pattern -Quiet)) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

$screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
Write-Host "Screen: $($screen.Width)x$($screen.Height)"
$root = Join-Path $env:RUNNER_TEMP "dnd"
if (-not $env:RUNNER_TEMP) { $root = Join-Path ([IO.Path]::GetTempPath()) "dnd" }
Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
$src = Join-Path $root "src"
$inbox = Join-Path $root "inbox"
New-Item -ItemType Directory -Force -Path "$src\aaa-folder", $inbox | Out-Null
$names = 1..3 | ForEach-Object { "dnd-sample-file-number-$_.txt" }
foreach ($n in $names) { "hello $n" | Set-Content (Join-Path $src $n) }
$incoming = Join-Path $inbox "incoming-from-other-app.txt"
"incoming" | Set-Content $incoming

# Known window size and view, whatever settings the machine has.
$cfgDir = Join-Path $env:APPDATA "oxidows"
New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
"width=620`nheight=520`nmaximized=false`n" | Set-Content (Join-Path $cfgDir "explorer.ini")

$ow = 640; $oh = 560
$stderr = Join-Path $OutDir "explorer-stderr.txt"
$env:OXI_DND_DEBUG = "1"
$p = Start-Process -FilePath $exePath -ArgumentList "`"$src`"" -PassThru -RedirectStandardError $stderr
$end = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $end -and $p.MainWindowHandle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100; $p.Refresh() }
if ($p.MainWindowHandle -eq [IntPtr]::Zero) { throw "no window" }
# MainWindowHandle may be a helper window; the real one has the title.
function Oxi-Hwnd($proc = $p) {
    foreach ($w in [DndEnum]::Of([uint32]$proc.Id)) {
        $f = $w -split '\|'
        if ($f[2] -like "*File Explorer (oxidows)" -and $f[1] -eq "Window Class") { return [IntPtr][int64]$f[0] }
    }
    return $proc.MainWindowHandle
}
$hw = Oxi-Hwnd
Start-Sleep -Seconds 3
$hw = Oxi-Hwnd
# The runner's own terminal windows are in the way: minimise everything, then keep ours on top.
(New-Object -ComObject Shell.Application).MinimizeAll()
foreach ($t in Get-Process WindowsTerminal, conhost, OpenConsole -ErrorAction SilentlyContinue) {
    if ($t.MainWindowHandle -ne [IntPtr]::Zero) {
        # SW_MINIMIZE = 6
        [Dnd.Win]::ShowWindow($t.MainWindowHandle, 6) | Out-Null
        Write-Host "minimised $($t.ProcessName) $($t.Id)"
    }
}
Start-Sleep -Seconds 1
# SW_RESTORE = 9: minimise-all also minimised our window.
[Dnd.Win]::ShowWindow($hw, 9) | Out-Null
[Dnd.Win]::MoveWindow($hw, 0, 0, $ow, $oh, $true) | Out-Null
# HWND_TOPMOST = -1; SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW
[Dnd.Win]::SetWindowPos($hw, [IntPtr]::new(-1), 0, 0, 0, 0, 0x0043) | Out-Null
[Dnd.Win]::SetForegroundWindow($hw) | Out-Null
Start-Sleep -Seconds 2
function Describe-Window($h) {
    $cloaked = 0
    [Dnd.Win]::DwmGetWindowAttribute($h, 14, [ref]$cloaked, 4) | Out-Null
    "visible=$([Dnd.Win]::IsWindowVisible($h)) iconic=$([Dnd.Win]::IsIconic($h)) style=0x{0:x} exstyle=0x{1:x} cloaked=$cloaked" -f [Dnd.Win]::GetWindowLong($h, -16), [Dnd.Win]::GetWindowLong($h, -20)
}
$p.Refresh()
foreach ($w in [DndEnum]::Of([uint32]$p.Id)) { Write-Host "  oxi window: $w" }
Write-Host "oxi: exited=$($p.HasExited) hwnd=$($hw) $(Describe-Window $hw)"
Get-Content $stderr -ErrorAction SilentlyContinue | Select-Object -First 20 | ForEach-Object { Write-Host "  oxi stderr: $_" }
Dump-Shot "oxi-placed"

$tx = $ow + 20; $tw = [Math]::Max(300, $screen.Width - $tx - 10)
$tlog = Join-Path $OutDir "target.log"
$slog = Join-Path $OutDir "source.log"
Remove-Item $tlog, $slog -ErrorAction SilentlyContinue
$ps = (Get-Command powershell.exe).Source
$target = Start-Process $ps -NoNewWindow -ArgumentList "-NoProfile -STA -File `"$PSScriptRoot\dnd\target.ps1`" -Log `"$tlog`" -X $tx -Y 20 -W $tw -H 300" -PassThru
if (-not (Wait-Log $tlog "READY" 30)) { throw "target window did not start" }
Start-Sleep -Seconds 1
Shot "before"
$target.Refresh()
Write-Host "oxi window $(Rect-Of $hw), target window $(Rect-Of $target.MainWindowHandle)"
foreach ($pt in @(@(330, 200), @(450, 470), @(($tx + 100), 100))) {
    Mouse-To $pt[0] $pt[1]
    Start-Sleep -Milliseconds 200
    Write-Host ("Point {0},{1}: cursor {2}, window under it: {3}" -f $pt[0], $pt[1], [Windows.Forms.Cursor]::Position, (Under $pt[0] $pt[1]))
}

$failures = @()

# --- Drag out of oxi-explorer into the other program -------------------------------------
$cx = $tx + $tw / 2; $cy = 160
$hit = $null
foreach ($y in 150..330 | Where-Object { $_ % 12 -eq 0 }) {
    foreach ($x in 330) {
        Remove-Item $tlog -ErrorAction SilentlyContinue
        Mouse-To $x $y; Start-Sleep -Milliseconds 150
        if (-not $script:loggedPress) { $script:loggedPress = $true; Write-Host "first press at $x,$y, window under it: $(Under $x $y)" }
        Mouse-Down; Start-Sleep -Milliseconds 150
        Mouse-Glide $x $y ($x + 30) $y 6
        Mouse-Glide ($x + 30) $y $cx $cy 40
        Start-Sleep -Milliseconds 500
        Mouse-Up
        if (Wait-Log $tlog "DROP" 2) { $hit = "$x,$y"; break }
        # The mouse went up outside any target or the drag never left the window; get clear.
        Start-Sleep -Milliseconds 300
    }
    if ($hit) { break }
}
Shot "after-drag-out"
Dump-Shot "after-drag-out"
Get-Content $stderr -ErrorAction SilentlyContinue | Where-Object { $_ -match "dnd|drop target" } | ForEach-Object { Write-Host "  app: $_" }
if ($hit) {
    Write-Host "Drag out worked, pressed at $hit"
    Get-Content $tlog | ForEach-Object { Write-Host "  $_" }
    $dropLine = @(Get-Content $tlog | Where-Object { $_ -like "DROP*" })[0]
    if ($dropLine -notmatch "dnd-sample-file-number-\d\.txt") { $failures += "drag out delivered the wrong files: $dropLine" }
} else {
    $failures += "drag out: the other program never received a drop"
    if (Test-Path $tlog) { Get-Content $tlog | ForEach-Object { Write-Host "  target: $_" } }
}
Stop-Process -Id $target.Id -Force -ErrorAction SilentlyContinue

# --- Drag from another program into oxi-explorer ---------------------------------------
$sx = $ow + 20
$source = Start-Process $ps -NoNewWindow -ArgumentList "-NoProfile -STA -File `"$PSScriptRoot\dnd\source.ps1`" -Log `"$slog`" -File `"$incoming`" -X $sx -Y 20 -W 300 -H 200" -PassThru
if (-not (Wait-Log $slog "READY" 30)) { throw "source window did not start" }
Start-Sleep -Seconds 1
Mouse-To ($sx + 150) 120; Start-Sleep -Milliseconds 200
Write-Host "drag-in press, window under it: $(Under ($sx + 150) 120); release point under: $(Under 460 470)"
Mouse-Down; Start-Sleep -Milliseconds 150
Mouse-Glide ($sx + 150) 120 ($sx + 120) 130 6
Mouse-Glide ($sx + 120) 130 460 470 40
Start-Sleep -Milliseconds 600
Mouse-Up
# The shell finishes the drop on its own schedule; wait for the source's drag loop to end.
Wait-Log $slog "RESULT" 20 | Out-Null
$arrivedPath = Join-Path $src "incoming-from-other-app.txt"
$end = (Get-Date).AddSeconds(10)
while (-not (Test-Path $arrivedPath) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 200 }
Shot "after-drag-in"
Dump-Shot "after-drag-in"
if (Test-Path $slog) { Get-Content $slog | ForEach-Object { Write-Host "  source: $_" } }
$arrived = Test-Path $arrivedPath
Write-Host "Drag in: file arrived in the folder = $arrived"
if (-not $arrived) {
    $failures += "drag in: the dropped file never reached the folder"
    Get-ChildItem $root -Recurse -File | ForEach-Object { Write-Host "  on disk: $($_.FullName)" }
    Get-Content $stderr -ErrorAction SilentlyContinue | Where-Object { $_ -match "drop target" } | ForEach-Object { Write-Host "  app: $_" }
}
Stop-Process -Id $source.Id -Force -ErrorAction SilentlyContinue

# --- Alt-drag onto a folder inside oxi-explorer makes a shortcut (the shell decides, as in Explorer) ----
$folder = Join-Path $src "aaa-folder"
$pressY = if ($hit) { [int]($hit -split ",")[1] } else { 228 }
$madeShortcut = $false
# Click an empty spot of the list so nothing is selected: a selected folder would be part of the drag.
Mouse-To 330 450; Start-Sleep -Milliseconds 200; Mouse-Down; Start-Sleep -Milliseconds 80; Mouse-Up; Start-Sleep -Milliseconds 400
foreach ($dy in 20..64 | Where-Object { $_ % 4 -eq 0 }) {
    $ty = $pressY - $dy
    if ($ty -lt 90) { break }
    Mouse-To 330 $pressY; Start-Sleep -Milliseconds 150
    Mouse-Down; Start-Sleep -Milliseconds 150
    Mouse-Glide 330 $pressY 330 $ty 14
    Key-Down 0x12; Start-Sleep -Milliseconds 250
    Mouse-Glide 330 $ty 334 $ty 3
    Start-Sleep -Milliseconds 700
    Mouse-Up; Start-Sleep -Milliseconds 100; Key-Up 0x12
    Start-Sleep -Milliseconds 1200
    if (Get-ChildItem $folder -Filter "*.lnk" -ErrorAction SilentlyContinue) { $madeShortcut = $true; Write-Host "Alt-drag inside oxi made a shortcut, dropped $dy px above the press"; break }
}
Shot "after-alt-drag"
Get-Content $stderr -ErrorAction SilentlyContinue | Where-Object { $_ -match "dnd|drop target" } | Select-Object -Last 6 | ForEach-Object { Write-Host "  app: $_" }
if (-not $madeShortcut) { $failures += "Alt-drag inside the window did not create a shortcut in the folder" }

Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue

# --- Split view: drag files from one pane to the other and back ------------------------
Start-Sleep -Seconds 1
$left = Join-Path $root "split-left"
$right = Join-Path $root "split-right"
New-Item -ItemType Directory -Force -Path $left, $right | Out-Null
foreach ($n in 1..3) { "left $n" | Set-Content (Join-Path $left "split-left-file-$n.txt") }
foreach ($n in 1..2) { "right $n" | Set-Content (Join-Path $right "split-right-file-$n.txt") }
"width=980`nheight=520`nmaximized=false`nsplit=$right`n" | Set-Content (Join-Path $cfgDir "explorer.ini")
$sw = 1000; $sh = 560
$stderr2 = Join-Path $OutDir "explorer-split-stderr.txt"
$p = Start-Process -FilePath $exePath -ArgumentList "`"$left`"" -PassThru -RedirectStandardError $stderr2
$end = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $end -and $p.MainWindowHandle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100; $p.Refresh() }
if ($p.MainWindowHandle -eq [IntPtr]::Zero) { throw "no window for the split view" }
Start-Sleep -Seconds 3
$hw = Oxi-Hwnd $p
[Dnd.Win]::ShowWindow($hw, 9) | Out-Null
[Dnd.Win]::MoveWindow($hw, 0, 0, $sw, $sh, $true) | Out-Null
[Dnd.Win]::SetWindowPos($hw, [IntPtr]::new(-1), 0, 0, 0, 0, 0x0043) | Out-Null
[Dnd.Win]::SetForegroundWindow($hw) | Out-Null
Start-Sleep -Seconds 2
Shot "split-before"
Dump-Shot "split-before"
Write-Host "split view: oxi window $(Rect-Of $hw)"
function Drag-Within($x0, $y0, $x1, $y1) {
    Mouse-To $x0 $y0; Start-Sleep -Milliseconds 150
    Mouse-Down; Start-Sleep -Milliseconds 150
    Mouse-Glide $x0 $y0 ($x0 + 30) $y0 6
    Mouse-Glide ($x0 + 30) $y0 $x1 $y1 40
    Start-Sleep -Milliseconds 400
    Mouse-Up
    Start-Sleep -Milliseconds 900
}
# Main pane (left half) to the blank part of the split pane; the press row is found by scanning.
$toSplit = $false
foreach ($y in 150..330 | Where-Object { $_ % 12 -eq 0 }) {
    Drag-Within 250 $y 830 450
    if (@(Get-ChildItem $right -Filter "split-left-file-*.txt" -ErrorAction SilentlyContinue).Count -gt 0) { $toSplit = $true; Write-Host "main to split pane: pressed at 250,$y"; break }
}
Shot "split-after-to-split"
Dump-Shot "split-after-to-split"
if (-not $toSplit) { $failures += "split view: a file dragged from the main pane never reached the split pane's folder" }
# Split pane to the blank part of the main pane.
$toMain = $false
foreach ($y in 150..330 | Where-Object { $_ % 12 -eq 0 }) {
    Drag-Within 700 $y 300 450
    if (@(Get-ChildItem $left -Filter "split-right-file-*.txt" -ErrorAction SilentlyContinue).Count -gt 0) { $toMain = $true; Write-Host "split pane to main: pressed at 700,$y"; break }
}
Shot "split-after-to-main"
Dump-Shot "split-after-to-main"
if (-not $toMain) { $failures += "split view: a file dragged from the split pane never reached the main pane's folder" }
Get-Content $stderr2 -ErrorAction SilentlyContinue | Select-Object -First 20 | ForEach-Object { Write-Host "  split stderr: $_" }

Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue

# --- After a stall: a click on one file and Delete, both while the app can't answer -------
Add-Type -Namespace Dnd -Name Nt -MemberDefinition @'
[DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr h);
[DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr h);
'@
function Click-At($x, $y) { Mouse-To $x $y; Start-Sleep -Milliseconds 120; Mouse-Down; Start-Sleep -Milliseconds 60; Mouse-Up }
function Press-Key($vk) { Key-Down $vk; Start-Sleep -Milliseconds 40; Key-Up $vk }
# Long names, so that the pointer is on them (beside a name a drag selects with a rectangle).
$stall = Join-Path $root "stall"
New-Item -ItemType Directory -Force -Path $stall | Out-Null
$stallLog = Join-Path $OutDir "explorer-stall-stderr.txt"
foreach ($n in "a", "b", "c") { "stall $n" | Set-Content (Join-Path $stall "stall-sample-file-number-$n.txt") }
"width=620`nheight=520`nmaximized=false`n" | Set-Content (Join-Path $cfgDir "explorer.ini")
$p = Start-Process -FilePath $exePath -ArgumentList "`"$stall`"" -PassThru -RedirectStandardError $stallLog
$end = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $end -and $p.MainWindowHandle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100; $p.Refresh() }
Start-Sleep -Seconds 3
$hw = Oxi-Hwnd $p
[Dnd.Win]::ShowWindow($hw, 9) | Out-Null
[Dnd.Win]::MoveWindow($hw, 0, 0, $ow, $oh, $true) | Out-Null
[Dnd.Win]::SetWindowPos($hw, [IntPtr]::new(-1), 0, 0, 0, 0, 0x0043) | Out-Null
[Dnd.Win]::SetForegroundWindow($hw) | Out-Null
Start-Sleep -Seconds 1
# Which file is at which height: the app tells what a short drag takes along (see OXI_DND_DEBUG).
$rows = @{}
foreach ($y in 130..330 | Where-Object { $_ % 8 -eq 0 }) {
    $seen = @(Select-String -Path $stallLog -Pattern "drag_source").Count
    Mouse-To 330 $y; Start-Sleep -Milliseconds 120
    Mouse-Down; Start-Sleep -Milliseconds 120
    Mouse-Glide 330 $y 370 $y 8
    Start-Sleep -Milliseconds 200
    Mouse-Up; Start-Sleep -Milliseconds 400
    $new = @(Select-String -Path $stallLog -Pattern "drag_source" | Select-Object -Skip $seen)
    if ($new -and $new[-1].Line -match "stall-sample-file-number-[abc]\.txt") { $rows[$Matches[0]] = @($rows[$Matches[0]] | Where-Object { $_ }) + $y }
}
Shot "stall-rows"
Dump-Shot "stall-rows"
$rows.GetEnumerator() | ForEach-Object { Write-Host "  row: $($_.Key) at $($_.Value -join ',')" }
$a = Join-Path $stall "stall-sample-file-number-a.txt"; $b = Join-Path $stall "stall-sample-file-number-b.txt"
if (-not $rows["stall-sample-file-number-a.txt"] -or -not $rows["stall-sample-file-number-b.txt"]) {
    $failures += "after a stall: the rows of the test files were not found"
} else {
    $ya = @($rows["stall-sample-file-number-a.txt"])[[int][Math]::Floor(@($rows["stall-sample-file-number-a.txt"]).Count / 2)]
    $yb = @($rows["stall-sample-file-number-b.txt"])[[int][Math]::Floor(@($rows["stall-sample-file-number-b.txt"]).Count / 2)]
    Click-At 330 $ya; Start-Sleep -Milliseconds 800
    $p.Refresh()
    [Dnd.Nt]::NtSuspendProcess($p.Handle) | Out-Null
    try { Click-At 330 $yb; Start-Sleep -Milliseconds 80; Press-Key 0x2E; Start-Sleep -Milliseconds 300 }
    finally { [Dnd.Nt]::NtResumeProcess($p.Handle) | Out-Null }
    Start-Sleep -Seconds 4
    Shot "after-stall"
    Write-Host "after a stall (A selected, then a click on B and Delete): A there = $(Test-Path $a), B there = $(Test-Path $b)"
    if (-not (Test-Path $a)) { $failures += "after a stall: Delete took the file selected before the click" }
    if (-not (Test-Path $b)) { $failures += "after a stall: Delete took a file before it was seen to be selected" }
    # The click did select B, and the next Delete is for it.
    Press-Key 0x2E
    $end = (Get-Date).AddSeconds(10)
    while ((Test-Path $b) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 200 }
    Write-Host "Delete once more: A there = $(Test-Path $a), B there = $(Test-Path $b)"
    if ((Test-Path $b) -or -not (Test-Path $a)) { $failures += "after a stall: the next Delete did not take the clicked file alone" }
}
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue

# --- A copy pasted into the same folder, and Ctrl+Z ----------------------------------------
function Press-Ctrl($vk) {
    Key-Down 0x11; Start-Sleep -Milliseconds 60
    Key-Down $vk; Start-Sleep -Milliseconds 200; Key-Up $vk
    Start-Sleep -Milliseconds 60; Key-Up 0x11
}
function Wait-Until([scriptblock] $what, $seconds = 10) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) { if (& $what) { return $true }; Start-Sleep -Milliseconds 200 }
    return $false
}
$same = Join-Path $root "same"
New-Item -ItemType Directory -Force -Path $same | Out-Null
$orig = Join-Path $same "same-folder-sample-file.txt"
"the original" | Set-Content $orig
"width=620`nheight=520`nmaximized=false`n" | Set-Content (Join-Path $cfgDir "explorer.ini")
$sameLog = Join-Path $OutDir "explorer-same-stderr.txt"
$p = Start-Process -FilePath $exePath -ArgumentList "`"$same`"" -PassThru -RedirectStandardError $sameLog
$end = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $end -and $p.MainWindowHandle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100; $p.Refresh() }
Start-Sleep -Seconds 3
$hw = Oxi-Hwnd $p
[Dnd.Win]::ShowWindow($hw, 9) | Out-Null
[Dnd.Win]::MoveWindow($hw, 0, 0, $ow, $oh, $true) | Out-Null
[Dnd.Win]::SetWindowPos($hw, [IntPtr]::new(-1), 0, 0, 0, 0, 0x0043) | Out-Null
[Dnd.Win]::SetForegroundWindow($hw) | Out-Null
Start-Sleep -Seconds 1
# A click gives the window the keyboard; Home then selects the first row, the only file.
Click-At 330 450; Start-Sleep -Milliseconds 400
Press-Key 0x24; Start-Sleep -Milliseconds 400
Press-Ctrl 0x43; Start-Sleep -Milliseconds 600
function Copies { @(Get-ChildItem $same -File | Where-Object { $_.FullName -ne $orig }) }
Press-Ctrl 0x56
if (-not (Wait-Until { (Copies).Count -eq 1 })) {
    $failures += "same folder: Ctrl+C and Ctrl+V made no copy"
} else {
    Start-Sleep -Seconds 1
    Write-Host "same folder: pasted '$((Copies)[0].Name)'"
    Press-Ctrl 0x5A
    $gone = Wait-Until { (Copies).Count -eq 0 }
    Write-Host "same folder: Ctrl+Z took the copy away = $gone, original there = $(Test-Path $orig)"
    if (-not $gone) { $failures += "same folder: Ctrl+Z left the pasted copy"; Copies | Remove-Item }
    if ($gone) {
        # Done again and taken back again: Windows may give it another name this time.
        Start-Sleep -Seconds 1
        Press-Ctrl 0x59
        $again = Wait-Until { (Copies).Count -eq 1 }
        Start-Sleep -Seconds 1
        Press-Ctrl 0x5A
        $back = Wait-Until { (Copies).Count -eq 0 }
        Write-Host "same folder: Ctrl+Y made it again = $again, Ctrl+Z took it away again = $back"
        if (-not ($again -and $back)) { $failures += "same folder: Ctrl+Y, then Ctrl+Z" }
    }
    # A copy that was worked on since is nobody's to take away.
    Start-Sleep -Seconds 1
    Press-Ctrl 0x56
    if (-not (Wait-Until { (Copies).Count -eq 1 })) {
        $failures += "same folder: the second Ctrl+V made no copy"
    } else {
        Start-Sleep -Seconds 1
        "my own work" | Add-Content (Copies)[0].FullName
        Start-Sleep -Seconds 1
        Press-Ctrl 0x5A
        Start-Sleep -Seconds 4
        Write-Host "same folder: after an edit, Ctrl+Z left $((Copies).Count) copy"
        if ((Copies).Count -ne 1) { $failures += "same folder: Ctrl+Z took a copy that was edited after the paste" }
    }
}
Shot "same-folder"
if (-not (Test-Path $orig) -or (Get-Content $orig) -ne "the original") { $failures += "same folder: the original was touched" }
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue

# --- Ctrl+Z never takes the last one of a file ----------------------------------------------
function Open-Folder($dir) {
    $p = Start-Process -FilePath $exePath -ArgumentList "`"$dir`"" -PassThru -RedirectStandardError $sameLog
    $end = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $end -and $p.MainWindowHandle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100; $p.Refresh() }
    Start-Sleep -Seconds 3
    $h = Oxi-Hwnd $p
    [Dnd.Win]::ShowWindow($h, 9) | Out-Null
    [Dnd.Win]::MoveWindow($h, 0, 0, $ow, $oh, $true) | Out-Null
    [Dnd.Win]::SetWindowPos($h, [IntPtr]::new(-1), 0, 0, 0, 0, 0x0043) | Out-Null
    [Dnd.Win]::SetForegroundWindow($h) | Out-Null
    Start-Sleep -Seconds 1
    Click-At 330 450; Start-Sleep -Milliseconds 400
    return $p
}
function Close-Folder($p) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 }

# The folder it was copied from is still there, the file in it is not.
$last = Join-Path $root "last one"
New-Item -ItemType Directory -Force -Path "$last\album" | Out-Null
"the only photo" | Set-Content "$last\album\photo.txt"
$p = Open-Folder $last
Press-Key 0x24; Start-Sleep -Milliseconds 400
Press-Ctrl 0x43; Start-Sleep -Milliseconds 600
Press-Ctrl 0x56
function Albums { @(Get-ChildItem $last -Directory | Where-Object { $_.Name -ne "album" }) }
if (-not (Wait-Until { (Albums).Count -eq 1 -and (Test-Path "$((Albums)[0].FullName)\photo.txt") })) {
    $failures += "last one: the folder was not pasted"
} else {
    Start-Sleep -Seconds 1
    Remove-Item "$last\album\photo.txt"
    Press-Ctrl 0x5A
    Start-Sleep -Seconds 4
    $left = @(Get-ChildItem $last -Recurse -File).Count
    Write-Host "last one: after Ctrl+Z $left photo is left"
    if ($left -ne 1) { $failures += "last one: Ctrl+Z took the last copy of a file" }
}
Shot "last-one"
Close-Folder $p

# A saved web page: Windows takes its folder along, also when that was worked on.
$web = Join-Path $root "web"
$webTo = Join-Path $root "web to"
New-Item -ItemType Directory -Force -Path "$web\page_files", $webTo | Out-Null
"<html></html>" | Set-Content "$web\page.htm"
"as saved" | Set-Content "$web\page_files\note.txt"
$p = Open-Folder $web
# Folders come first, so the page is the last row.
Press-Key 0x23; Start-Sleep -Milliseconds 400
Press-Ctrl 0x43; Start-Sleep -Milliseconds 600
Close-Folder $p
$p = Open-Folder $webTo
foreach ($edited in $false, $true) {
    Press-Ctrl 0x56
    if (-not (Wait-Until { (Test-Path "$webTo\page.htm") -and (Test-Path "$webTo\page_files\note.txt") })) {
        $failures += "web page: not pasted with its folder"
        break
    }
    Start-Sleep -Seconds 1
    if ($edited) { "my own work" | Add-Content "$webTo\page_files\note.txt" }
    Press-Ctrl 0x5A
    $gone = Wait-Until { -not (Test-Path "$webTo\page.htm") }
    Start-Sleep -Seconds 2
    $folder = Test-Path "$webTo\page_files\note.txt"
    Write-Host "web page: edited = $edited, Ctrl+Z took the page = $gone, its folder is there = $folder"
    if (-not $gone) { $failures += "web page: Ctrl+Z left the page" }
    if ($folder -ne $edited) { $failures += "web page: edited = $edited, but its folder is there = $folder" }
}
Shot "web-page"
Close-Folder $p

# The file deleted first has the name the copy gets later.
$twice = Join-Path $root "twice"
New-Item -ItemType Directory -Force -Path $twice | Out-Null
"the other" | Set-Content "$twice\a.txt"
"my own work" | Set-Content "$twice\a - Copy.txt"
$p = Open-Folder $twice
Press-Key 0x24; Start-Sleep -Milliseconds 400
Press-Key 0x2E
if (-not (Wait-Until { -not (Test-Path "$twice\a - Copy.txt") }) -or -not (Test-Path "$twice\a.txt")) {
    $failures += "twice: the first row was not the one to delete"
} else {
    Start-Sleep -Seconds 1
    Press-Key 0x24; Start-Sleep -Milliseconds 400
    Press-Ctrl 0x43; Start-Sleep -Milliseconds 600
    Press-Ctrl 0x56
    $made = Wait-Until { Test-Path "$twice\a - Copy.txt" }
    Start-Sleep -Seconds 1
    Press-Ctrl 0x5A
    $gone = Wait-Until { -not (Test-Path "$twice\a - Copy.txt") }
    Start-Sleep -Seconds 1
    Press-Ctrl 0x5A
    $back = Wait-Until { Test-Path "$twice\a - Copy.txt" }
    Start-Sleep -Milliseconds 500
    $text = if ($back) { Get-Content "$twice\a - Copy.txt" } else { "nothing" }
    Write-Host "twice: pasted = $made, taken back = $gone, then came back: $text"
    if (-not ($made -and $gone) -or $text -ne "my own work") { $failures += "twice: the second Ctrl+Z did not bring back the deleted file" }
}
Shot "twice"
Close-Folder $p

# --- Started with a zip file: what is in it is shown, also from the network ----------------
$zip = Join-Path $root "started with.zip"
Compress-Archive -Path (Join-Path $src $names[0]) -DestinationPath $zip -Force
net share "oxidnd=$root" "/grant:Everyone,FULL" | Out-Null
$letter = @("X", "Y", "W", "V" | Where-Object { -not (Test-Path "${_}:\") })[0]
net use "${letter}:" "\\localhost\oxidnd" /persistent:no | Out-Null
$env:OXI_EXPLORER_TIMING = "1"
foreach ($start in $zip, "\\localhost\oxidnd\started with.zip", "${letter}:\started with.zip") {
    $zipLog = Join-Path $OutDir "explorer-zip-stderr.txt"
    Remove-Item $zipLog -ErrorAction SilentlyContinue
    if (-not (Test-Path $start)) { $failures += "started with a zip file: $start can't be read here"; continue }
    $p = Start-Process -FilePath $exePath -ArgumentList "`"$start`"" -PassThru -RedirectStandardError $zipLog
    Wait-Log $zipLog "first listing" 30 | Out-Null
    Start-Sleep -Seconds 1
    $title = @([DndEnum]::Of([uint32]$p.Id) | ForEach-Object { ($_ -split '\|')[2] } | Where-Object { $_ -like "*File Explorer (oxidows)" })[0]
    $listing = @(Get-Content $zipLog | Where-Object { $_ -match "first listing" })[0]
    Write-Host "started with ${start}: title '$title', $listing"
    Shot "started-with-zip"
    # Its name in the title is not enough: the file that is in it must be listed.
    if ($title -notlike "started with*" -or $listing -notmatch "first listing: 1 items") {
        $failures += "started with ${start}: the window shows '$title', $listing"
    }
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
}
Remove-Item Env:OXI_EXPLORER_TIMING
net use "${letter}:" /delete /y | Out-Null
net share oxidnd /delete /y | Out-Null

Get-Content $stderr -ErrorAction SilentlyContinue | Where-Object { $_ -match "dnd|drop target" } | Select-Object -Last 40 | ForEach-Object { Write-Host "  app: $_" }
if ($failures) { $failures | ForEach-Object { Write-Host "FAIL: $_" }; exit 1 }
Write-Host "Drag and drop OK (list, drag out, drag in, split view, keys after a stall, Ctrl+Z in the same folder and never for the last one, started with a zip)"
