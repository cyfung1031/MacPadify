# Runs the release executable on Windows without a touchpad:
# 1. the mock agent replays gestures for -Minutes; its memory and handles must stay flat;
# 2. the first start asks and changes nothing, and closing the window picks the three-finger drag;
#    then the settings window opens in every language, is photographed and closes;
# 3. the real agent starts, and --uninstall stops it, puts everything back and leaves nothing behind.
# It cannot show that gestures work: that needs a touchpad.
param([Parameter(Mandatory)][string]$Exe, [double]$Minutes = 3, [string]$Pictures = 'smoke')
$ErrorActionPreference = 'Stop'

$dir = Join-Path ([IO.Path]::GetTempPath()) "macpadify-smoke-$([guid]::NewGuid())"
$data = Join-Path $dir 'MacPadifyData'
New-Item -ItemType Directory $data, $Pictures -Force | Out-Null
Copy-Item $Exe (Join-Path $dir 'macpadify.exe')
$app = Join-Path $dir 'macpadify.exe'
$recording = (Resolve-Path (Join-Path $PSScriptRoot 'smoke.mprec')).Path
$roaming = Join-Path $env:APPDATA 'MacPadify'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$started = @()

function Start-App([string[]]$Arguments) {
    $p = Start-Process $app -ArgumentList $Arguments -PassThru
    $null = $p.Handle # keeps the exit code readable
    $script:started += $p
    $p
}
function Assert-Running($Process, [string]$What) {
    if ($Process.HasExited) { throw "$What ended with exit code $($Process.ExitCode)" }
}
function Measure-App($Process) {
    $Process.Refresh()
    [pscustomobject]@{ MB = [math]::Round($Process.PrivateMemorySize64 / 1MB, 1); Handles = $Process.HandleCount }
}
# A command that fails shows a message box, so it is given a time limit.
function Invoke-App([string[]]$Arguments) {
    $p = Start-App $Arguments
    if (-not $p.WaitForExit(60000)) { throw "$Arguments did not end" }
    if ($p.ExitCode -ne 0) { throw "$Arguments ended with exit code $($p.ExitCode)" }
}
function Set-Language([string]$Tag) {
    "version = 1`n[general]`nlanguage = `"$Tag`"`n" | Set-Content -NoNewline (Join-Path $data 'settings.toml')
}

function Assert-Untouched([string]$When) {
    if (Test-Path (Join-Path $data 'settings.toml')) { throw "$When, settings were saved" }
    if (Test-Path (Join-Path $data 'windows-originals.toml')) { throw "$When, Windows settings were changed" }
    if (Get-SignInEntry) { throw "$When, MacPadify registered itself for sign-in" }
}
function Get-SignInEntry {
    (Get-ItemProperty $runKey).PSObject.Properties | Where-Object { "$($_.Value)" -like "*$dir*" }
}

# Process.MainWindowHandle does not do: the toolkit has an untitled helper window that is found first.
Add-Type -Namespace Native -Name Window -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
[DllImport("user32.dll")]
public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll")]
public static extern bool PostMessageW(IntPtr window, uint message, IntPtr w, IntPtr l);
'@
function Find-Window($Process) {
    $handle = [IntPtr]::Zero
    do {
        $handle = [Native.Window]::FindWindowExW([IntPtr]::Zero, $handle, [NullString]::Value, 'MacPadify')
        [uint32]$owner = 0
        $null = [Native.Window]::GetWindowThreadProcessId($handle, [ref]$owner)
    } until ($handle -eq [IntPtr]::Zero -or $owner -eq $Process.Id)
    $handle
}

Add-Type -AssemblyName System.Drawing, System.Windows.Forms
function Save-Screen([string]$Name) {
    $b = [Windows.Forms.SystemInformation]::VirtualScreen
    $picture = [Drawing.Bitmap]::new($b.Width, $b.Height)
    $graphics = [Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($b.Left, $b.Top, 0, 0, $b.Size)
    $picture.Save((Join-Path (Resolve-Path $Pictures) "$Name.png"))
    $graphics.Dispose(); $picture.Dispose()
}

# Opens the settings window of the running agent, photographs it and closes it.
function Test-Window([string]$Name) {
    $window = Start-App '--settings'
    $handle = [IntPtr]::Zero
    for ($i = 0; $i -lt 40 -and $handle -eq [IntPtr]::Zero; $i++) {
        Start-Sleep -Milliseconds 500
        Assert-Running $window "the settings window ($Name)"
        $handle = Find-Window $window
    }
    if ($handle -eq [IntPtr]::Zero) { throw "the window did not open ($Name)" }
    Start-Sleep 3
    Assert-Running $window "the settings window ($Name)"
    Save-Screen "settings-$Name"
    $m = Measure-App $window
    Write-Host "Settings window ($Name): $($m.MB) MB, $($m.Handles) handles"
    $null = [Native.Window]::PostMessageW($handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) # WM_CLOSE
    if (-not $window.WaitForExit(15000)) { throw "the window did not close ($Name)" }
    if ($window.ExitCode -ne 0) { throw "the window ended with exit code $($window.ExitCode) ($Name)" }
}

try {
    # 1. Soak.
    Set-Language 'system'
    $agent = Start-App '--background', '--mock', '--script', "`"$recording`"", '--loop'
    Start-Sleep 30
    Assert-Running $agent 'the mock agent'
    $before = Measure-App $agent
    Start-Sleep ([int]($Minutes * 60))
    Assert-Running $agent 'the mock agent'
    $after = Measure-App $agent
    $line = "Mock agent: $($before.MB) MB, $($before.Handles) handles; $Minutes min of gestures later $($after.MB) MB, $($after.Handles) handles"
    Write-Host $line
    if ($env:GITHUB_STEP_SUMMARY) { "- $line" | Out-File -Append $env:GITHUB_STEP_SUMMARY }
    if ($after.MB - $before.MB -gt 2) { throw 'the memory of the agent grows' }
    if ($after.Handles - $before.Handles -gt 20) { throw 'the agent leaks handles' }
    Stop-Process $agent; $agent.WaitForExit()

    # 2. The window.
    $env:MACPADIFY_MOCK = '1'
    $settings = Join-Path $data 'settings.toml'
    Remove-Item $settings
    $agent = Start-App '--background', '--mock'
    Start-Sleep 2
    Assert-Running $agent 'the mock agent'
    Assert-Untouched 'before the choice'
    Test-Window 'first-start'
    for ($i = 0; $i -lt 20 -and -not (Test-Path $settings); $i++) { Start-Sleep -Milliseconds 500 }
    $on = @(Select-String -Path $settings -Pattern '^\[(\w+)\]|^enabled = (\w+)' | ForEach-Object {
        if ($_.Matches[0].Groups[1].Success) { $group = $_.Matches[0].Groups[1].Value }
        elseif ($_.Matches[0].Groups[2].Value -eq 'true') { $group }
    })
    if ("$($on | Sort-Object)" -ne 'dragging general') { throw "closing the first window switched on: $on" }
    Stop-Process $agent; $agent.WaitForExit()
    foreach ($tag in 'en-US', 'fr-FR', 'ja-JP', 'zh-CN', 'zh-TW') {
        Set-Language $tag
        $agent = Start-App '--background', '--mock'
        Start-Sleep 2
        Assert-Running $agent 'the mock agent'
        Test-Window $tag
        Assert-Running $agent 'the mock agent, after its window closed,'
        Stop-Process $agent; $agent.WaitForExit()
    }
    Remove-Item Env:MACPADIFY_MOCK

    # 3. The real platform.
    Remove-Item $settings
    $agent = Start-App '--background'
    Start-Sleep 5
    Assert-Running $agent 'the agent'
    Assert-Untouched 'before the choice'
    Stop-Process $agent; $agent.WaitForExit()
    Set-Language 'system'
    $agent = Start-App '--background'
    Start-Sleep 10
    Assert-Running $agent 'the agent'
    $m = Measure-App $agent
    Write-Host "Agent: $($m.MB) MB, $($m.Handles) handles"
    $entry = Get-SignInEntry
    if (-not $entry) { throw 'the agent did not register itself for sign-in' }
    $again = Start-App '--background'
    if (-not $again.WaitForExit(15000)) { throw 'a second agent keeps running' }
    Assert-Running $agent 'the agent, after a second start,'
    # Killed, it must not leave Windows without the gestures it had taken.
    $originals = Join-Path $data 'windows-originals.toml'
    if (-not (Test-Path $originals)) { Write-Host 'No Windows setting was changed (no touchpad), so the guard has nothing to undo.' }
    Stop-Process $agent; $agent.WaitForExit()
    $guards = { @(Get-CimInstance Win32_Process -Filter "Name = 'macpadify.exe'" | Where-Object CommandLine -like "*--guard=*") }
    for ($i = 0; $i -lt 40 -and (& $guards).Count; $i++) { Start-Sleep -Milliseconds 500 }
    if ((& $guards).Count) { throw 'the guard keeps running after its agent was killed' }
    if (Test-Path $originals) { throw 'the guard did not put the Windows settings back' }
    $agent = Start-App '--background'
    Start-Sleep 5
    Assert-Running $agent 'the agent, after one was killed,'
    Invoke-App '--uninstall'
    if (-not $agent.WaitForExit(15000)) { throw '--uninstall left the agent running' }
    if ($agent.ExitCode -ne 0) { throw "the agent ended with exit code $($agent.ExitCode)" }
    $entry = Get-SignInEntry
    if ($entry) { throw "--uninstall left the sign-in entry $($entry.Name)" }
    if (Test-Path $roaming) { throw "a portable run wrote to $roaming" }
    if (Test-Path (Join-Path $data 'windows-originals.toml')) { throw '--uninstall left saved Windows settings behind' }
    Write-Host 'The smoke test passed.'
} catch {
    try { Save-Screen 'failure' } catch { Write-Host "no picture: $_" }
    throw
} finally {
    $started | Where-Object { -not $_.HasExited } | Stop-Process -ErrorAction SilentlyContinue
    Get-ChildItem $dir -Recurse -Include *.log, *.log.* -File | ForEach-Object {
        Write-Host "::group::$($_.FullName)"
        Get-Content $_ | Where-Object { $_ -notlike '*[[]mock output]*' } | Select-Object -Last 200
        Write-Host '::endgroup::'
    }
}
