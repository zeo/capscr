# Disposable Windows runner only. Never drive an existing Capscr instance.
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
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(
        IntPtr hwnd, uint msg, UIntPtr w, IntPtr l, uint flags, uint timeout, out UIntPtr result);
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
    [CapscrProbe]::Find($app.Id, $Name, $Name.EndsWith('Class'))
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

function Measure-Phase([string]$PhaseName, [string]$Expected) {
    $check = {
        $hwnd = Find-Window 'capscr'
        if ((Get-State $hwnd) -ne $Expected) { throw "Hub changed state in $PhaseName" }
        if (![CapscrProbe]::Send($app.Id, $hwnd, 0, 0)) { throw "Hub unresponsive in $PhaseName" }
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

function Test-RecordingBar([string]$Pass) {
    # Use the real selector on the runner desktop. Arm only, never begin a recording.
    Invoke-Jump '--task=gif-save'
    $selector = Wait-Window 'UnifiedSelectorClass' 'visible'
    if (![CapscrProbe]::SetCursorPos(80, 80) -or ![CapscrProbe]::Send($app.Id, $selector, 0x201, 0)) {
        throw 'Could not begin region selection'
    }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    if (![CapscrProbe]::SetCursorPos(440, 320) -or ![CapscrProbe]::Send($app.Id, $selector, 0x202, 0)) {
        throw 'Could not finish region selection'
    }
    $frame = Wait-Window 'RecordingFrameClass' 'visible'
    $null = Wait-Window 'capscr recording' 'visible'
    Write-Output "$Pass responsive recording window (ms): $($timer.ElapsedMilliseconds)"
    if (![CapscrProbe]::Send($app.Id, $frame, 0x100, 27)) { throw 'Could not cancel armed frame' }
    $null = Wait-Window 'RecordingFrameClass' 'absent'
    $null = Wait-Window 'capscr recording' 'hidden'
}

$profileDir = Join-Path $env:RUNNER_TEMP ("capscr-idle-" + [guid]::NewGuid().ToString('N'))
$cfg = Join-Path $profileDir 'config'
New-Item -ItemType Directory -Path $cfg | Out-Null
@('[ui]', 'auto_start = false', 'check_updates_on_launch = false', 'free_memory_when_hidden = false',
  'close_behavior = "minimize-to-tray"') | Set-Content -LiteralPath (Join-Path $cfg 'config.toml') -Encoding Ascii
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Resolve-Path './target/release/capscr.exe').Path
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.EnvironmentVariables['CAPSCR_HOME'] = $profileDir
$timer = [Diagnostics.Stopwatch]::StartNew()
$app = [Diagnostics.Process]::Start($info)
try {
    $null = Wait-Window 'capscr' 'hidden'
    Write-Output "First responsive hidden hub (ms): $($timer.ElapsedMilliseconds)"
    Start-Sleep -Seconds 5
    $idleBar = Get-State (Find-Window 'capscr recording')
    if ($idleBar -notin 'absent','hidden') { throw 'Unexpected recording window on startup' }
    Write-Output "Startup bar: $idleBar"
    Measure-Phase 'startup-tray' 'hidden'
    $timer.Restart()
    Invoke-Jump '--jump=hub'
    $hub = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive hub after first jump (ms): $($timer.ElapsedMilliseconds)"
    Measure-Phase 'visible' 'visible'
    if (![CapscrProbe]::ShowWindowAsync($hub, 6)) { throw 'Minimize failed' }
    $null = Wait-Window 'capscr' 'minimized'
    Measure-Phase 'minimized' 'minimized'
    $timer.Restart()
    if (![CapscrProbe]::ShowWindowAsync($hub, 9)) { throw 'Restore failed' }
    $hub = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive after restore (ms): $($timer.ElapsedMilliseconds)"
    Measure-Phase 'restored' 'visible'
    $timer.Restart()
    if (![CapscrProbe]::Send($app.Id, $hub, 0x10, 0)) { throw 'Close failed' }
    $null = Wait-Window 'capscr' 'hidden'
    $closeMs = $timer.ElapsedMilliseconds
    Write-Output "Close to tray (ms; 2000 ms fallback): $closeMs"
    Measure-Phase 'closed-to-tray' 'hidden'
    $timer.Restart()
    Invoke-Jump '--jump=hub'
    $null = Wait-Window 'capscr' 'visible'
    Write-Output "Responsive hub after reopen (ms): $($timer.ElapsedMilliseconds)"
    Measure-Phase 'reopened' 'visible'
    Test-RecordingBar 'first'
    Test-RecordingBar 'repeat'
    if ($closeMs -ge 2000) { throw 'Cannot confirm hub closed before the fallback' }
} finally {
    if (!$app.HasExited) { $app.Kill(); $null = $app.WaitForExit(5000) }
    $app.Dispose()
}
Write-Output ("Binary SHA256: {0}; Windows: {1}" -f (Get-FileHash $info.FileName).Hash, [Environment]::OSVersion.Version)
