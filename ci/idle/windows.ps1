# Disposable Windows runner only. Never drive an existing Capscr instance.
param([switch]$WithHistory, [switch]$FreeMemory)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Requires a fresh hosted Windows runner'
}
if (Get-Process -Name capscr -ErrorAction SilentlyContinue) { throw 'Capscr already running' }
. ./.sampler/tests/idle/process-memory.ps1

Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class CapscrProbe {
    delegate bool Callback(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")] static extern bool EnumWindows(Callback callback, IntPtr param);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder title, int capacity);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr hwnd, int cmd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(
        IntPtr hwnd, uint msg, UIntPtr w, IntPtr l, uint flags, uint timeout, out UIntPtr result);
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr hwnd);
    [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
    [DllImport("gdi32.dll")] static extern uint GetPixel(IntPtr dc, int x, int y);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleBitmap(IntPtr dc, int w, int h);
    [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr obj);
    [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern bool BitBlt(IntPtr target, int x, int y, int w, int h,
        IntPtr source, int sx, int sy, uint operation);
    // One coherent client frame rather than hundreds of synchronous screen
    // reads across repaints. Only keep a count; never log or persist pixels.
    public static string PaintStatus;
    public static bool Painted(uint owner, IntPtr hwnd) {
        uint pid;
        Rect size;
        GetWindowThreadProcessId(hwnd, out pid);
        PaintStatus = "missing or hidden client";
        if (pid != owner || !IsWindowVisible(hwnd) || IsIconic(hwnd) || !GetClientRect(hwnd, out size)) return false;
        int w = size.Right, h = size.Bottom;
        PaintStatus = w + "x" + h + " foreground=" + (hwnd == GetForegroundWindow());
        if (w < 100 || h < 100 || w > 8192 || h > 8192) return false;
        IntPtr dc = GetDC(hwnd);
        if (dc == IntPtr.Zero) return false;
        IntPtr sample = IntPtr.Zero, bitmap = IntPtr.Zero, old = IntPtr.Zero;
        try {
            sample = CreateCompatibleDC(dc);
            bitmap = CreateCompatibleBitmap(dc, w, h);
            if (sample == IntPtr.Zero || bitmap == IntPtr.Zero) return false;
            old = SelectObject(sample, bitmap);
            if (old == IntPtr.Zero || !BitBlt(sample, 0, 0, w, h, dc, 0, 0, 0x00CC0020)) return false;
            var colors = new System.Collections.Generic.HashSet<uint>();
            for (int y = h / 10; y < h - h / 10; y += Math.Max(1, h / 96)) {
                for (int x = w / 20; x < w - w / 20; x += Math.Max(1, w / 160)) {
                    uint pixel = GetPixel(sample, x, y);
                    if (pixel != uint.MaxValue && colors.Add(pixel) && colors.Count >= 4) return true;
                }
            }
            PaintStatus += " sampled colors=" + colors.Count;
            return false;
        } finally {
            if (old != IntPtr.Zero) SelectObject(sample, old);
            if (bitmap != IntPtr.Zero) DeleteObject(bitmap);
            if (sample != IntPtr.Zero) DeleteDC(sample);
            ReleaseDC(hwnd, dc);
        }
    }
    public static bool Send(uint owner, IntPtr hwnd, uint msg, uint key) {
        uint pid;
        UIntPtr result;
        GetWindowThreadProcessId(hwnd, out pid);
        return pid == owner && SendMessageTimeout(hwnd, msg, new UIntPtr(key), IntPtr.Zero, 2, 2000, out result) != IntPtr.Zero;
    }
    public static IntPtr Find(uint owner, string match, bool byClass) {
        IntPtr found = IntPtr.Zero;
        if (!EnumWindows((hwnd, param) => {
            uint pid;
            GetWindowThreadProcessId(hwnd, out pid);
            if (pid != owner) return true;
            var text = new StringBuilder(128);
            if (byClass) GetClassName(hwnd,text,text.Capacity);
            else GetWindowText(hwnd,text,text.Capacity);
            if (text.ToString() == match && (found == IntPtr.Zero || IsWindowVisible(hwnd))) found = hwnd;
            return true;
        },IntPtr.Zero)) throw new InvalidOperationException("Window enumeration failed");
        return found;
    }
}
'@

function Find-Window([string]$Name) {
    if ($app.HasExited) { throw "Capscr exited: $($app.ExitCode)" }
    $handle = [CapscrProbe]::Find($app.Id, $Name, $Name.EndsWith('Class'))
    if ($handle -eq [IntPtr]::Zero -and $Name -eq 'capscr' -and !$WithHistory -and !$FreeMemory) {
        $handle = [CapscrProbe]::Find($app.Id, 'capscr idle history layout', $false)
    }
    return $handle
}

function Get-State([IntPtr]$Handle) {
    if ($Handle -eq [IntPtr]::Zero) { return 'absent' }
    if (![CapscrProbe]::IsWindowVisible($Handle)) { return 'hidden' }
    if ([CapscrProbe]::IsIconic($Handle)) { return 'minimized' }
    return 'visible'
}

function Wait-Window([string]$Name, [string]$Expected) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $handle = Find-Window $Name
        $actual = Get-State $handle
        if ($actual -eq $Expected -and
            ($actual -eq 'absent' -or [CapscrProbe]::Send($app.Id, $handle, 0, 0))) { return $handle }
        Start-Sleep -Milliseconds 50
    } while ($timer.Elapsed.TotalSeconds -lt 30)
    throw "$Name failed to reach responsive $Expected state (last: $actual)"
}

$renderIssues = [Collections.Generic.List[string]]::new()
function Wait-Paint([IntPtr]$Handle, [string]$Phase) {
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ([CapscrProbe]::Painted($app.Id, $Handle)) {
            Write-Output "Nonblank $Phase after $($deadline.ElapsedMilliseconds) ms: $([CapscrProbe]::PaintStatus)"
            return
        }
        Start-Sleep -Milliseconds 100
    } while ($deadline.Elapsed.TotalSeconds -lt 10 -and !$app.HasExited)
    $issue = "No nonblank $Phase client: $([CapscrProbe]::PaintStatus)"
    Write-Warning $issue
    $renderIssues.Add($issue)
}

function Close-ToTray([IntPtr]$Handle) {
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    if (![CapscrProbe]::Send($app.Id, $Handle, 0x10, 0)) { throw 'Close failed' }
    $null = Wait-Window 'capscr' $trayState
    Write-Output "Close to tray (ms; 2000 ms fallback): $($elapsed.ElapsedMilliseconds)"
    if ($elapsed.ElapsedMilliseconds -ge 2000) { throw 'Cannot confirm hub closed before the fallback' }
}

function Measure-Phase([string]$PhaseName, [string]$Expected) {
    if ($FreeMemory) { $PhaseName = "free-$PhaseName" }
    if ($WithHistory) { $PhaseName = "history-$PhaseName" }
    $check = {
        $hwnd = Find-Window 'capscr'
        if ((Get-State $hwnd) -ne $Expected) { throw "Hub changed state in $PhaseName" }
        if ($Expected -ne 'absent' -and ![CapscrProbe]::Send($app.Id, $hwnd, 0, 0)) { throw "Hub unresponsive in $PhaseName" }
        if ((Get-State (Find-Window 'capscr recording')) -ne $idleBar) { throw "Bar changed state in $PhaseName" }
    }
    Start-Sleep -Seconds 15
    $report = Measure-IdleMemory -RootId $app.Id -Phase $PhaseName -Verify $check
    foreach ($sample in $report.samples) {
        # The pinned Ceri engine can run in-process. Count every descendant
        # without requiring a particular browser or a nonempty child list.
        if (!($sample.members | Where-Object { $_.id -eq $app.Id -and $_.name -eq 'capscr.exe' })) {
            throw 'Missing Capscr in process tree'
        }
    }
    Write-Output ("phase={0} tree private working set={1} private bytes={2}" -f $PhaseName,
        $report.summary.total.privateWorkingSet.median, $report.summary.total.privateBytes.median)
    $report | ConvertTo-Json -Depth 9 -Compress
}

function Invoke-Jump([string]$Argument) {
    $info.Arguments = $Argument
    $child = [Diagnostics.Process]::Start($info)
    try {
        if (!$child.WaitForExit(15000)) { throw "Single-instance handoff failed: $Argument" }
        if ($child.ExitCode -ne 0) { throw "Jump failed: $Argument" }
    } finally {
        if (!$child.HasExited) { $child.Kill() }
        $child.Dispose()
    }
}

function Initialize-ArmInput {
    # Share the tested SendInput path, not the paired workflow or its launch script.
    $tokens = $errors = $null
    $path = (Resolve-Path './ci/recording-control/probe.ps1').Path
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors)
    $source = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.StringConstantExpressionAst] -and
            $node.Value.Contains('public static class ArmProbe')
    }, $true)
    if ($errors.Count -or !$source) { throw 'Missing validated native drag helper' }
    Add-Type -TypeDefinition $source.Value
}

function Test-RecordingBar([string]$Pass) {
    # Use the real selector on the runner desktop. Arm only, never begin a recording.
    Invoke-Jump '--task=gif-save'
    $selector = Wait-Window 'UnifiedSelectorClass' 'visible'
    [ArmProbe]::Drag($app.Id, $selector)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $null = Wait-Window 'UnifiedSelectorClass' 'absent'
    $frame = Wait-Window 'RecordingFrameClass' 'visible'
    $bar = Wait-Window 'capscr recording' 'visible'
    if ($frame -eq $bar) { throw 'Expected distinct recording frame and control bar' }
    Write-Output "$Pass responsive recording window (ms): $($timer.ElapsedMilliseconds)"
    if (![CapscrProbe]::Send($app.Id, $frame, 0x100, 27)) { throw 'Could not cancel armed frame' }
    $null = Wait-Window 'RecordingFrameClass' 'absent'
    $null = Wait-Window 'capscr recording' 'hidden'
}

# A private NTFS fixture. Duplicate pixel data via hard links, not 220 MB of copies.
# Paths still yield distinct thumbnail keys. Use only on a fresh runner.
function New-IdleLibrary([string]$ConfigDir) {
    $project = (Resolve-Path .).Path
    $history = Join-Path $ConfigDir 'history'
    $source = Join-Path $ConfigDir 'fixture-sources'
    New-Item -ItemType Directory -Path $history, $source | Out-Null
    $images = 'shot-history.png','shot-tasks.png'
    foreach ($image in $images) {
        Copy-Item -LiteralPath (Join-Path $project $image) -Destination $source
    }
    for ($i = 0; $i -lt 1000; $i++) {
        $path = Join-Path $history ('fixture-{0:D4}.png' -f $i)
        New-Item -ItemType HardLink -Path $path -Target (Join-Path $source $images[$i % 2]) | Out-Null
    }
    if (@(Get-ChildItem -LiteralPath $history -File -Filter 'fixture-*.png').Count -ne 1000) {
        throw 'Incomplete isolated history fixture'
    }
}

function Get-ThumbnailCount {
    $count = 0
    foreach ($base in @($env:LOCALAPPDATA, $env:APPDATA) | Select-Object -Unique) {
        $path = Join-Path $base 'io.rot.capscr/thumbs'
        if (Test-Path -LiteralPath $path -PathType Container) {
            $count += @(Get-ChildItem -LiteralPath $path -File -Filter '*.jpg').Count
        }
    }
    return $count
}

function Wait-Thumbnail {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($app.HasExited) { throw 'App exited while generating history thumbnails' }
        if ((Get-ThumbnailCount) -gt $initialThumbs) { return }
        Start-Sleep -Milliseconds 40
    } while ($timer.ElapsedMilliseconds -lt 10000)
    $renderIssues.Add('No generated history thumbnail: cannot verify loaded content')
}

$profileDir = Join-Path $env:RUNNER_TEMP ("capscr-idle-" + [guid]::NewGuid().ToString('N'))
$cfg = Join-Path $profileDir 'config'
New-Item -ItemType Directory -Path $cfg | Out-Null
if ($WithHistory) {
    # Each launch gets unique paths, and only its new thumbnails count.
    $initialThumbs = Get-ThumbnailCount
    New-IdleLibrary $cfg
    Write-Output 'Profile: 1,000 saved PNG entries, two shared 1929x1401 sample images'
}
$trayState = if ($FreeMemory) { 'absent' } else { 'hidden' }
$free = $FreeMemory.IsPresent.ToString().ToLowerInvariant()
Write-Output "free_memory_when_hidden=$free; expected tray hub=$trayState"
@('[ui]', 'auto_start = false', 'check_updates_on_launch = false', "free_memory_when_hidden = $free",
  'close_behavior = "minimize-to-tray"') | Set-Content -LiteralPath (Join-Path $cfg 'config.toml') -Encoding Ascii
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Resolve-Path './target/release/capscr.exe').Path
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.EnvironmentVariables['CAPSCR_HOME'] = $profileDir
$timer = [Diagnostics.Stopwatch]::StartNew()
$app = [Diagnostics.Process]::Start($info)
try {
    if (!$FreeMemory) {
        $null = Wait-Window 'capscr' 'hidden'
        Write-Output "First responsive hidden hub (ms): $($timer.ElapsedMilliseconds)"
    }
    Start-Sleep -Seconds 5
    $idleBar = Get-State (Find-Window 'capscr recording')
    if ($idleBar -notin 'absent','hidden') { throw 'Unexpected recording window on startup' }
    Write-Output "Startup bar: $idleBar"
    Measure-Phase 'startup-tray' $trayState
    if ($WithHistory) { Write-Output "Thumbnails before show: $((Get-ThumbnailCount) - $initialThumbs)" }
    $timer.Restart()
    Invoke-Jump '--jump=hub'
    $hub = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive hub after first jump (ms): $($timer.ElapsedMilliseconds)"
    if ($WithHistory) {
        # File availability is not first paint.
        Wait-Thumbnail
        if ((Get-ThumbnailCount) -gt $initialThumbs) {
            Write-Output "Hub responsive and first thumbnail cached since jump (ms): $($timer.ElapsedMilliseconds)"
        }
    }
    Wait-Paint $hub 'first-show'
    Measure-Phase 'visible' 'visible'
    if ($WithHistory) { Write-Output "Thumbnails after show: $((Get-ThumbnailCount) - $initialThumbs)" }
    if (![CapscrProbe]::ShowWindowAsync($hub, 6)) { throw 'Minimize failed' }
    $null = Wait-Window 'capscr' 'minimized'
    Measure-Phase 'minimized' 'minimized'
    $timer.Restart()
    if (![CapscrProbe]::ShowWindowAsync($hub, 9)) { throw 'Restore failed' }
    $hub = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive after restore (ms): $($timer.ElapsedMilliseconds)"
    Wait-Paint $hub 'restore'
    Measure-Phase 'restored' 'visible'
    $priorHub = $hub
    Close-ToTray $hub
    Measure-Phase 'closed-to-tray' $trayState
    $timer.Restart()
    Invoke-Jump '--jump=hub'
    $hub = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive hub after reopen (ms): $($timer.ElapsedMilliseconds)"
    Wait-Paint $hub 'reopen'
    Measure-Phase 'reopened' 'visible'
    if (!$WithHistory) {
        if (!$FreeMemory) {
            $marker = [CapscrProbe]::Find($app.Id, 'capscr idle history layout', $false)
            if ($marker -ne [IntPtr]::Zero -and $marker -eq $hub -and $hub -eq $priorHub) {
                Write-Output 'Reopen: same hub reported two page frames and visible search + empty History layout; not proof of compositor presentation'
            } else {
                Write-Warning 'Reopen: no independent page-layout marker on the original hub; content unverified'
            }
        }
        Initialize-ArmInput
        Test-RecordingBar 'first'
        Test-RecordingBar 'repeat'
        $idleBar = 'hidden'
        Close-ToTray $hub
        if ($FreeMemory) { Write-Output 'free-post-arm-tray: warm bar during 30s grace period' }
        Measure-Phase 'post-arm-tray' $trayState
        if ($FreeMemory) {
            # Start the same 15s settle + 5 samples only after native retirement.
            $null = Wait-Window 'capscr recording' 'absent'
            $idleBar = 'absent'
            Measure-Phase 'post-expiry-tray' $trayState
            $null = Wait-Window 'capscr recording' 'absent'
            Test-RecordingBar 'post-expiry'
            Write-Output 'Verified cold rearm and Escape after idle release'
        }
    }
} finally {
    if (!$app.HasExited) { $app.Kill(); $null = $app.WaitForExit(5000) }
    $app.Dispose()
}
Write-Output ("Binary SHA256: {0}; Windows: {1}" -f (Get-FileHash $info.FileName).Hash, [Environment]::OSVersion.Version)
if ($renderIssues.Count) { throw ($renderIssues -join '; ') }
