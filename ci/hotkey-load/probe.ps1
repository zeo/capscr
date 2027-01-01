# presses bound hotkeys on a fresh hosted runner while every core is busy and counts the
# presses that never open the selector, or only after a second
param([switch]$ReportOnly)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Process -Name capscr -ErrorAction SilentlyContinue)) {
    throw 'Requires a fresh hosted Windows runner'
}

Add-Type @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class HotkeyProbe {
    delegate bool Callback(IntPtr hwnd, IntPtr param);
    [StructLayout(LayoutKind.Sequential)] struct Key {
        public ushort vk, scan;
        public uint flags, time;
        public UIntPtr extra;
        public uint pad1, pad2;
    }
    [StructLayout(LayoutKind.Sequential)] struct Input { public uint type; public Key key; }
    [DllImport("user32.dll", SetLastError=true)] static extern uint SendInput(uint count, Input[] events, int size);
    [DllImport("user32.dll")] static extern bool EnumWindows(Callback callback, IntPtr param);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint msg, UIntPtr w, IntPtr l);
    [DllImport("kernel32.dll")] static extern IntPtr GetCurrentThread();
    [DllImport("kernel32.dll")] static extern bool SetThreadPriority(IntPtr thread, int priority);

    static volatile bool busy;
    static readonly List<Thread> load = new List<Thread>();
    public static void StartLoad(int perCore, ThreadPriority priority) {
        busy = true;
        for (int i = 0; i < Environment.ProcessorCount * perCore; i++) {
            var thread = new Thread(() => { double x = 1; while (busy) x = Math.Sqrt(x + 1); });
            thread.IsBackground = true;
            thread.Priority = priority;
            thread.Start();
            load.Add(thread);
        }
    }
    public static void StopLoad() {
        busy = false;
        foreach (var thread in load) thread.Join();
        load.Clear();
    }

    static void Send(ushort vk, bool up) {
        var e = new Input { type = 1, key = new Key { vk = vk, flags = up ? 2u : 0u } };
        if (SendInput(1, new[] { e }, Marshal.SizeOf(typeof(Input))) != 1)
            throw new InvalidOperationException("SendInput failed: " + Marshal.GetLastWin32Error());
    }
    static IntPtr Selector(uint owner) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((hwnd, param) => {
            uint pid;
            GetWindowThreadProcessId(hwnd, out pid);
            if (pid != owner || !IsWindowVisible(hwnd)) return true;
            var name = new StringBuilder(64);
            GetClassName(hwnd, name, name.Capacity);
            if (name.ToString() == "UnifiedSelectorClass") found = hwnd;
            return true;
        }, IntPtr.Zero);
        return found;
    }
    // milliseconds until the selector shows, or -1 if it never does
    public static int Press(uint owner, ushort[] chord, int timeout) {
        SetThreadPriority(GetCurrentThread(), 15);
        foreach (ushort vk in chord) { Send(vk, false); Thread.Sleep(15); }
        var timer = Stopwatch.StartNew();
        Thread.Sleep(45);
        for (int i = chord.Length - 1; i >= 0; i--) Send(chord[i], true);
        IntPtr selector = IntPtr.Zero;
        while (timer.ElapsedMilliseconds < timeout && (selector = Selector(owner)) == IntPtr.Zero) Thread.Sleep(10);
        int shown = selector == IntPtr.Zero ? -1 : (int)timer.ElapsedMilliseconds;
        timer.Restart();
        while ((selector = Selector(owner)) != IntPtr.Zero) {
            if (timer.ElapsedMilliseconds > 30000) throw new InvalidOperationException("The selector never closed");
            PostMessage(selector, 0x100, new UIntPtr(27), IntPtr.Zero);
            Thread.Sleep(50);
        }
        Thread.Sleep(1500);
        return shown;
    }
}
'@

# runners are servers with long time slices; use the short ones of a desktop
Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\PriorityControl' Win32PrioritySeparation 0x26
Write-Output "Cores: $([Environment]::ProcessorCount); hook timeout: $((Get-ItemProperty 'HKCU:\Control Panel\Desktop').LowLevelHooksTimeout)"

$profileDir = Join-Path $env:RUNNER_TEMP ("capscr-hotkey-" + [guid]::NewGuid().ToString('N'))
$cfg = Join-Path $profileDir 'config'
New-Item -ItemType Directory -Path $cfg | Out-Null
@'
[ui]
auto_start = false
check_updates_on_launch = false
show_notifications = false

[[capture_tasks]]
id = "plain"
name = "Plain key"
hotkey = "F22"
capture_mode = "region"
post_action = "do-nothing"

[[capture_tasks]]
id = "chord"
name = "Chord"
hotkey = "Ctrl+Shift+F21"
capture_mode = "region"
post_action = "do-nothing"
'@ | Set-Content -LiteralPath (Join-Path $cfg 'config.toml') -Encoding Ascii

$env:CAPSCR_HOME = $profileDir
$log = Join-Path $profileDir 'capscr.log'
$app = Start-Process (Resolve-Path './target/release/capscr.exe').Path -PassThru -RedirectStandardOutput $log
# a press that reached capscr freezes the screen or is turned away by an earlier capture
function Get-Reached { @(Select-String -LiteralPath $log -Pattern 'freeze-frame|dropping new trigger').Count }

$missed = $slow = 0
function Test-Presses([string]$Phase, [int]$Count) {
    $before = Get-Reached
    $pressed = [Collections.Generic.List[string]]::new()
    $times = foreach ($i in 1..$Count) {
        if ($app.HasExited) { throw "Capscr exited: $($app.ExitCode)" }
        $pressed.Add([DateTime]::UtcNow.ToString('mm:ss.fff'))
        $chord = if ($i % 2) { [uint16[]]@(0x85) } else { [uint16[]]@(0xA2, 0xA0, 0x84) }
        [HotkeyProbe]::Press($app.Id, $chord, 10000)
    }
    $shown = @($times | Where-Object { $_ -ge 0 } | Sort-Object)
    $script:missed += $Count - $shown.Count
    $script:slow += @($shown | Where-Object { $_ -gt 1000 }).Count
    $middle = if ($shown.Count) { $shown[[int][Math]::Floor($shown.Count / 2)] } else { 'none' }
    Write-Output "${Phase}: $($shown.Count) of $Count presses opened the selector, $((Get-Reached) - $before) reached capscr; median $middle ms; each: $($times -join ' ')"
    if ($ReportOnly) { Write-Output "pressed at $($pressed -join ' ')" }
}

try {
    Start-Sleep -Seconds 8
    Test-Presses 'idle' 6
    foreach ($run in @(4, 'Normal'), @(1, 'Highest')) {
        [HotkeyProbe]::StartLoad($run[0], $run[1])
        try { Test-Presses "$($run[0]) $($run[1]) threads per core" 20 } finally { [HotkeyProbe]::StopLoad() }
        Start-Sleep -Seconds 2
        Test-Presses 'idle again' 6
    }
} finally {
    if (!$app.HasExited) {
        $app.Kill()
        $null = $app.WaitForExit(5000)
    }
    $app.Dispose()
}
if ($missed -or $slow -or $ReportOnly) { Get-Content -LiteralPath $log }
if (($missed -or $slow) -and !$ReportOnly) { throw "$missed presses did nothing, $slow took over a second" }
