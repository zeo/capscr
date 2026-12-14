# Hosted Windows only. Everything including the GIF stays in one ephemeral profile.
param([Parameter(Mandatory)][ValidateSet('control','candidate')][string]$Build)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Process -Name capscr -ErrorAction SilentlyContinue)) {
    throw 'Requires a fresh hosted Windows runner'
}
. "$PSScriptRoot/native.ps1"
Add-Type -TypeDefinition (Get-Content -Raw -LiteralPath "$PSScriptRoot/Synthetic.cs") `
    -ReferencedAssemblies 'System.dll','System.Drawing.dll','System.Windows.Forms.dll'

function Invoke-Task([string]$Task) {
    $info.Arguments = "--task=$Task"
    $child = [Diagnostics.Process]::Start($info)
    try {
        if (!$child.WaitForExit(10000) -or $child.ExitCode -ne 0) { throw "Handoff failed: $Task" }
    } finally {
        if (!$child.HasExited) { $child.Kill() }
        $child.Dispose()
    }
}

function Wait-Mark([string]$Event, [int]$Timeout = 5000) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path -LiteralPath (Join-Path $dir $Event))) {
        if ($app.HasExited -or (Test-Path -LiteralPath (Join-Path $dir 'unsafe-settings')) -or
            $clock.ElapsedMilliseconds -gt $Timeout) { throw "Missing native event: $Event" }
        Start-Sleep -Milliseconds 40
    }
    Write-Output "Verified $Event"
}

function Open-Region {
    $null = Wait-State 'capscr' 'absent'
    $null = Wait-State 'RecordingFrameClass' 'absent'
    [Synthetic]::CheckTarget()
    Invoke-Task 'gif-save'
    $selector = Wait-State 'UnifiedSelectorClass' 'visible'
    [ArmProbe]::Drag($app.Id,$selector)
    $null = Wait-State 'UnifiedSelectorClass' 'absent'
    $script:frame = Wait-State 'RecordingFrameClass' 'visible'
    $script:bar = Wait-State 'capscr recording' 'visible'
    if ($bar -eq $frame) { throw 'Expected distinct frame and control bar' }
    Write-Output "Armed: frame=$frame bar=$bar"
}

function Cancel-Region {
    if (![ArmProbe]::Send($app.Id,$frame,0x100,27)) { throw 'Escape failed' }
    $null = Wait-State 'RecordingFrameClass' 'absent'
    $null = Wait-State 'capscr recording' 'hidden'
}

function Check-Active {
    if ((Wait-State 'RecordingFrameClass' 'visible') -ne $frame -or
        (Wait-State 'capscr recording' 'visible') -ne $bar -or
        (Test-Path -LiteralPath (Join-Path $dir 'bar-closed')) -or
        (Test-Path -LiteralPath (Join-Path $dir 'finished'))) {
        throw 'Recording or controls lost before Stop'
    }
}

$dir = Join-Path $env:RUNNER_TEMP ("capscr-gif-" + [guid]::NewGuid().ToString('N'))
$cfg = Join-Path $dir 'config'
$output = Join-Path $dir 'output'
New-Item -ItemType Directory -Path $cfg,$output | Out-Null
@"
[output]
directory = '$output'
[capture]
show_cursor = false
gif_fps = 8
gif_max_duration_secs = 15
record_audio = false
record_mic = false
[hotkeys]
disabled_globally = true
[ui]
auto_start = false
show_notifications = false
copy_to_clipboard = false
save_clipboard_to_history = false
check_updates_on_launch = false
free_memory_when_hidden = true
close_behavior = "minimize-to-tray"
[post_capture]
action = "save-file"
open_file_after_save = false
play_sound = false
[[capture_tasks]]
id = "gif-save"
name = "Synthetic GIF"
hotkey = ""
capture_mode = "region-gif"
post_action = "save-file"
"@ | Set-Content -LiteralPath (Join-Path $cfg 'config.toml') -Encoding Ascii

$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Resolve-Path "$env:RUNNER_TEMP/$Build/capscr.exe").Path
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.EnvironmentVariables['CAPSCR_HOME'] = $dir
$app = [Diagnostics.Process]::Start($info)
try {
    Start-Sleep -Seconds 5
    [Synthetic]::Start()
    Open-Region
    $initial = $bar
    Cancel-Region
    $grace = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds 26
    Open-Region
    if ($bar -ne $initial) { throw 'Bar lost during grace period' }
    New-Item -ItemType File -Path (Join-Path $dir 'fixture-ready') | Out-Null
    $active = [Diagnostics.Stopwatch]::StartNew()
    if (![ArmProbe]::Send($app.Id,$frame,0x100,13)) { throw 'Enter-to-record failed' }
    Wait-Mark 'checked'
    Wait-Mark 'started'
    Write-Output "Started $($grace.ElapsedMilliseconds) ms after prior cancellation"
    if ($grace.ElapsedMilliseconds -ge 30000) { throw 'Missed active timer boundary' }
    Start-Sleep -Milliseconds 3700
    if ($Build -eq 'candidate') { Wait-Mark 'timer-skipped' }
    Check-Active
    Write-Output "Still recording with same controls at $($grace.ElapsedMilliseconds) ms"
    Invoke-Task '__pause_recording'
    Wait-Mark 'paused'
    $active.Stop()
    Start-Sleep -Milliseconds 400
    [Synthetic]::SetStage(2)
    Start-Sleep -Milliseconds 1800
    Check-Active
    [Synthetic]::SetStage(3)
    Start-Sleep -Milliseconds 250
    $active.Start()
    Invoke-Task '__pause_recording'
    Wait-Mark 'resumed'
    Start-Sleep -Milliseconds 1800
    Check-Active
    Invoke-Task 'gif-save'
    Wait-Mark 'user-stop'
    $active.Stop()
    Wait-Mark 'saved' 15000
    Wait-Mark 'finished'
    $null = Wait-State 'RecordingFrameClass' 'absent'
    $null = Wait-State 'capscr recording' 'hidden'
    $files = @(Get-ChildItem -LiteralPath $output -File)
    if ($files.Count -ne 1 -or $files[0].Extension -ne '.gif') { throw 'Expected one local GIF' }
    [Synthetic]::Decode($files[0].FullName, $active.ElapsedMilliseconds)
    Start-Sleep -Seconds 31
    if ($Build -eq 'candidate') {
        Wait-Mark 'bar-closed'
        $null = Wait-State 'capscr recording' 'absent'
    } elseif ((Wait-State 'capscr recording' 'hidden') -ne $initial) {
        throw 'Control bar did not stay warm'
    }
    Open-Region
    if (($bar -ne $initial) -ne ($Build -eq 'candidate')) { throw 'Unexpected rearm identity' }
    Cancel-Region
    Write-Output "Verified $Build recording lifecycle and post-save rearm"
} finally {
    [Synthetic]::SetStage(0)
    if (!$app.HasExited) { $app.Kill(); $null = $app.WaitForExit(5000) }
    $app.Dispose()
    Write-Output "Profile markers: $((Get-ChildItem -LiteralPath $dir -File).Name -join ', ')"
}
