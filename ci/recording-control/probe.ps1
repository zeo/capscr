# Native mouse input only on a fresh, disposable runner. No desktop images are saved.
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Process -Name capscr -ErrorAction SilentlyContinue)) {
    throw 'Requires a fresh hosted Windows runner'
}

Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class ArmProbe {
    delegate bool Callback(IntPtr hwnd, IntPtr param);
    [StructLayout(LayoutKind.Sequential)] struct Point { public int x, y; }
    [StructLayout(LayoutKind.Sequential)] struct Mouse {
        public int x, y;
        public uint data, flags, time;
        public UIntPtr extra;
    }
    [StructLayout(LayoutKind.Sequential)] struct Input { public uint type; public Mouse mouse; }

    [DllImport("user32.dll")] static extern bool EnumWindows(Callback callback, IntPtr param);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder title, int capacity);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(
        IntPtr hwnd, uint msg, UIntPtr w, IntPtr l, uint flags, uint timeout, out UIntPtr result);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point pt);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out Point pt);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll", SetLastError=true)] static extern uint SendInput(uint count, Input[] events, int size);

    static bool Owned(IntPtr hwnd, uint owner) {
        uint pid;
        return GetWindowThreadProcessId(hwnd, out pid) != 0 && pid == owner;
    }
    public static bool Send(uint owner, IntPtr hwnd, uint msg, uint key) {
        UIntPtr result;
        return Owned(hwnd, owner) &&
            SendMessageTimeout(hwnd, msg, new UIntPtr(key), IntPtr.Zero, 2, 1000, out result) != IntPtr.Zero;
    }
    public static IntPtr Find(uint owner, string name, bool visibleOnly) {
        IntPtr found = IntPtr.Zero;
        if (!EnumWindows((hwnd, param) => {
            if (!Owned(hwnd, owner) || (visibleOnly && !IsWindowVisible(hwnd))) return true;
            var text = new StringBuilder(128);
            if (name.EndsWith("Class")) GetClassName(hwnd,text,text.Capacity);
            else GetWindowText(hwnd,text,text.Capacity);
            if (text.ToString() == name) found = hwnd;
            return true;
        },IntPtr.Zero)) throw new InvalidOperationException("Window enumeration failed");
        return found;
    }
    static void InputEvent(uint flags, int x = 0, int y = 0) {
        Input e = new Input { mouse = new Mouse { flags = flags, x = x, y = y } };
        if (SendInput(1,new Input[]{e},Marshal.SizeOf(typeof(Input))) != 1)
            throw new InvalidOperationException("SendInput failed: " + Marshal.GetLastWin32Error());
    }
    static void Verify(uint owner, IntPtr selector, int x, int y, bool dragging) {
        Point p;
        if (!GetCursorPos(out p)) throw new InvalidOperationException("No screen cursor readback");
        bool pressed = GetAsyncKeyState(1) < 0;
        bool hit = WindowFromPoint(p) == selector && Owned(selector, owner);
        Console.WriteLine("cursor {0},{1}; expected {2},{3}; selector hit={4}; pressed={5}",p.x,p.y,x,y,hit,pressed);
        if (!hit || p.x != x || p.y != y || pressed != dragging)
            throw new InvalidOperationException("Selector does not own the intended drag");
    }
    public static void Drag(uint owner, IntPtr selector) {
        IntPtr old = SetThreadDpiAwarenessContext(new IntPtr(-4));
        if (old == IntPtr.Zero) throw new InvalidOperationException("Cannot verify physical pixels");
        bool down = false;
        try {
            int w = GetSystemMetrics(0), h = GetSystemMetrics(1);
            if (w <= 440 || h <= 320 || GetSystemMetrics(23) != 0 ||
                GetAsyncKeyState(16) < 0 || GetAsyncKeyState(17) < 0 || GetAsyncKeyState(18) < 0)
                throw new InvalidOperationException("Unexpected screen, swapped buttons or modifiers");
            for (int i=0; i<=3; i++) {
                int x = 80 + 120*i, y = 80 + 80*i;
                InputEvent(0x8001, (x*65536 + 32768)/w, (y*65536 + 32768)/h);
                Thread.Sleep(125);
                Verify(owner,selector,x,y,down);
                if (i==0) {
                    InputEvent(2);
                    down = true;
                    Thread.Sleep(200);
                    Verify(owner,selector,x,y,true);
                }
            }
        } finally {
            try { if (down) InputEvent(4); }
            finally { SetThreadDpiAwarenessContext(old); }
        }
    }
}
'@

function Wait-State([string]$Name, [string]$State) {
    $time = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($app.HasExited) { throw "Capscr exited: $($app.ExitCode)" }
        $handle = [ArmProbe]::Find($app.Id, $Name, $false)
        $visible = [ArmProbe]::Find($app.Id, $Name, $true)
        if ($State -eq 'absent' -and $handle -eq [IntPtr]::Zero -and $visible -eq [IntPtr]::Zero) { return [IntPtr]::Zero }
        if ($State -eq 'visible' -and $visible -ne [IntPtr]::Zero -and [ArmProbe]::Send($app.Id,$visible,0,0)) { return $visible }
        if ($State -eq 'hidden' -and $visible -eq [IntPtr]::Zero -and $handle -ne [IntPtr]::Zero -and [ArmProbe]::Send($app.Id,$handle,0,0)) { return $handle }
        Start-Sleep -Milliseconds 50
    } while ($time.Elapsed.TotalSeconds -lt 12)
    throw "$Name failed to reach $State (any=$handle visible=$visible)"
}

function Test-Arm([int]$Pass) {
    $null = Wait-State 'capscr' 'absent'
    $null = Wait-State 'UnifiedSelectorClass' 'absent'
    $null = Wait-State 'RecordingFrameClass' 'absent'
    $child = [Diagnostics.Process]::Start($info)
    try {
        if (!$child.WaitForExit(15000) -or $child.ExitCode -ne 0) { throw 'Task handoff failed' }
    } finally {
        if (!$child.HasExited) { $child.Kill() }
        $child.Dispose()
    }
    $selector = Wait-State 'UnifiedSelectorClass' 'visible'
    Write-Output "Pass $Pass selector HWND=$selector"
    [ArmProbe]::Drag($app.Id, $selector)
    $null = Wait-State 'UnifiedSelectorClass' 'absent'
    Write-Output 'Selector destroyed'
    $frame = Wait-State 'RecordingFrameClass' 'visible'
    Write-Output "Frame HWND=$frame"
    $bar = Wait-State 'capscr recording' 'visible'
    Write-Output "Control bar HWND=$bar"
    if ($bar -eq $frame -or ![ArmProbe]::Send($app.Id,$frame,0x100,27)) { throw 'Cannot cancel frame' }
    $null = Wait-State 'RecordingFrameClass' 'absent'
    $null = Wait-State 'capscr recording' 'hidden'
    Start-Sleep -Milliseconds 300
    $lines = Get-Content -LiteralPath $trace
    foreach ($pattern in 'down 80 80','up 440 320','region 80 80 360 240; prior running=*',
                         "created frame $frame",'frame cleared','arm returned') {
        if (!($lines -like $pattern)) { throw "Missing native result: $pattern" }
    }
    if ($lines -contains 'unexpected start') { throw 'Unexpected recording attempt' }
    Write-Output "Pass $Pass verified and cancelled"
}

$profileDir = Join-Path $env:RUNNER_TEMP ("capscr-control-" + [guid]::NewGuid().ToString('N'))
$cfg = Join-Path $profileDir 'config'
$trace = Join-Path $profileDir 'arm.trace'
New-Item -ItemType Directory -Path $cfg | Out-Null
@('[ui]', 'auto_start = false', 'check_updates_on_launch = false', 'free_memory_when_hidden = true',
  'close_behavior = "minimize-to-tray"') | Set-Content -LiteralPath (Join-Path $cfg 'config.toml') -Encoding Ascii
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Resolve-Path './target/release/capscr.exe').Path
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.EnvironmentVariables['CAPSCR_HOME'] = $profileDir
$app = [Diagnostics.Process]::Start($info)
try {
    Start-Sleep -Seconds 5
    $info.Arguments = '--task=gif-save'
    Test-Arm 1
    Write-Output 'Waiting 30 seconds in the tray'
    Start-Sleep -Seconds 30
    $null = Wait-State 'capscr recording' 'hidden'
    Get-Content -LiteralPath $trace
    Move-Item -LiteralPath $trace -Destination (Join-Path $profileDir 'first.trace')
    Test-Arm 2
} finally {
    if (!$app.HasExited) {
        try {
            foreach ($name in 'UnifiedSelectorClass','RecordingFrameClass','capscr recording') {
                Write-Output "$name last visible HWND=$([ArmProbe]::Find($app.Id,$name,$true))"
            }
        } finally {
            $app.Kill()
            $null = $app.WaitForExit(5000)
        }
    }
    $app.Dispose()
    if (Test-Path -LiteralPath $trace) { Get-Content -LiteralPath $trace }
}
