<#
.SYNOPSIS
  Real Administrator / SYSTEM bidirectional run-lock tests and real Task Scheduler trigger tests for cdn-ip-pref.

.DESCRIPTION
  Must run elevated (the script self-elevates via UAC unless -NoSelfElevate is given).

  What is tested with real processes and real Task Scheduler tasks:
    1. Medium-integrity normal user holds lock -> elevated admin probe/headless rejected,
       elevated user Task Scheduler job skipped (exit 2 + SKIPPED log),
       SYSTEM Task Scheduler job skipped (exit 2 + SKIPPED log).
    2. Elevated Administrator holds lock -> medium user probe/headless rejected (exit 2 + SKIPPED),
       medium GUI launched via a limited Task Scheduler task shows background-running state.
    3. SYSTEM holds lock (real SYSTEM Task Scheduler task) -> medium user probe/headless rejected,
       medium GUI shows background-running state.
    4. Medium GUI holds lock (real click on DryRun) -> real elevated user Task Scheduler job skipped,
       GUI finishes normally, hosts hash unchanged; then (unless -SkipApplyRun) the same real
       Task Scheduler job runs standalone and should acquire the lock and exit 0.

  The existing production task "CDN IP Pref Scheduled Apply" is audited and left untouched.
  Test tasks are named "CDN IP Pref Locktest ..." and are removed in cleanup unless -KeepTasks.

  Output: transcript.txt, results.json, state json files and GUI screenshots under the evidence dir.
#>
[CmdletBinding()]
param(
    [string]$ConfigDir = (Join-Path $env:APPDATA 'cdn-ip-pref-locktest'),
    [string]$Exe = '',
    [int]$HoldSeconds = 30,
    [int]$ApplyTimeoutSeconds = 360,
    [int]$GuiRunTimeoutSeconds = 180,
    [string]$WorkDir = (Join-Path $env:ProgramData 'cdn-ip-pref-locktest'),
    [string]$EvidenceDir = '',
    [switch]$SkipApplyRun,
    [switch]$KeepTasks,
    [switch]$CleanupOnly,
    [switch]$NoSelfElevate
)

$ErrorActionPreference = 'Stop'
$script:ScriptDir = $PSScriptRoot
$script:ModuleRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if ([string]::IsNullOrWhiteSpace($Exe)) { $Exe = Join-Path $script:ModuleRoot 'bin\cdn-ip-pref.exe' }
if (-not [IO.Path]::IsPathRooted($Exe)) { $Exe = (Resolve-Path $Exe).Path }
if ([string]::IsNullOrWhiteSpace($EvidenceDir)) { $EvidenceDir = Join-Path $ConfigDir 'evidence\elevation_task_run' }
$script:ConfigDir = [IO.Path]::GetFullPath($ConfigDir)
$script:ExeSource = $Exe
$script:EvidenceDir = [IO.Path]::GetFullPath($EvidenceDir)
$script:WorkDir = [IO.Path]::GetFullPath($WorkDir)
$script:ConfigPath = Join-Path $script:ConfigDir 'config.json'
$script:AppLogPath = Join-Path $script:ConfigDir 'cdn-ip-pref.log'

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = New-Object Security.Principal.WindowsPrincipal($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# ---------------------------------------------------------------------------
# Self-elevation (non-elevated parent re-launches this script with UAC)
# ---------------------------------------------------------------------------
if (-not (Test-IsAdmin)) {
    if ($NoSelfElevate) {
        Write-Error 'This script must be run from an elevated (Administrator) PowerShell. Use Run as Administrator.'
        exit 1
    }
    $argList = @(
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $PSCommandPath + '"'),
        '-ConfigDir', ('"' + $script:ConfigDir + '"'),
        '-Exe', ('"' + $script:ExeSource + '"'),
        '-HoldSeconds', [string]$HoldSeconds,
        '-ApplyTimeoutSeconds', [string]$ApplyTimeoutSeconds,
        '-GuiRunTimeoutSeconds', [string]$GuiRunTimeoutSeconds,
        '-WorkDir', ('"' + $script:WorkDir + '"'),
        '-EvidenceDir', ('"' + $script:EvidenceDir + '"')
    )
    if ($SkipApplyRun) { $argList += '-SkipApplyRun' }
    if ($KeepTasks) { $argList += '-KeepTasks' }
    if ($CleanupOnly) { $argList += '-CleanupOnly' }
    Write-Host 'Requesting elevation via UAC...'
    try {
        $p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -ArgumentList ($argList -join ' ') -Wait -PassThru
    } catch {
        Write-Host ('Elevation failed or was cancelled: ' + $_.Exception.Message)
        exit 1
    }
    $resPath = Join-Path $script:EvidenceDir 'results.json'
    if (Test-Path -LiteralPath $resPath) {
        $summary = Get-Content -LiteralPath $resPath -Raw -Encoding UTF8 | ConvertFrom-Json
        Write-Host ''
        Write-Host 'Elevated run finished. Summary:'
        foreach ($r in $summary.results) {
            Write-Host ('  [' + $r.status + '] ' + $r.id + ' - ' + $r.detail)
        }
        Write-Host ('Evidence: ' + $script:EvidenceDir)
        Write-Host ('PASS=' + $summary.pass + ' FAIL=' + $summary.fail)
    } else {
        Write-Host 'No results.json was produced by the elevated run.'
    }
    exit $p.ExitCode
}

# ---------------------------------------------------------------------------
# Elevated part
# ---------------------------------------------------------------------------
$script:UserName = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$script:HelperExe = Join-Path $script:WorkDir 'bin\lockhelper.exe'
$script:AppExe = Join-Path $script:WorkDir 'bin\cdn-ip-pref.exe'
$script:TaskUserApply = 'CDN IP Pref Locktest UserApply'
$script:TaskSystemApply = 'CDN IP Pref Locktest SystemApply'
$script:TaskSystemHold = 'CDN IP Pref Locktest SystemHold'
$script:TaskLimited = 'CDN IP Pref Locktest Limited'
$script:LogPath = Join-Path $script:EvidenceDir 'transcript.txt'
$script:Results = New-Object System.Collections.ArrayList
$script:DirectHolderProc = $null
$script:ActiveGuiPid = 0
$script:ReleaseFiles = New-Object System.Collections.ArrayList
$script:ExitCode = 1

if ($CleanupOnly) {
    $stale = @(Get-ScheduledTask -ErrorAction SilentlyContinue | Where-Object { $_.TaskName -like 'CDN IP Pref Locktest*' })
    foreach ($t in $stale) {
        try { Stop-ScheduledTask -TaskName $t.TaskName -ErrorAction SilentlyContinue } catch { }
        try { Unregister-ScheduledTask -TaskName $t.TaskName -Confirm:$false -ErrorAction SilentlyContinue } catch { }
    }
    Write-Host ('Cleaned up test tasks: ' + $(if ($stale.Count -gt 0) { ($stale.TaskName -join ', ') } else { '(none)' }))
    exit 0
}

if (Test-Path -LiteralPath $script:EvidenceDir) { Remove-Item -LiteralPath $script:EvidenceDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $script:EvidenceDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $script:EvidenceDir 'state') | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $script:EvidenceDir 'gui') | Out-Null

function Write-Log([string]$Message) {
    $line = '[' + (Get-Date -Format 'HH:mm:ss') + '] ' + $Message
    Write-Host $line
    Add-Content -LiteralPath $script:LogPath -Value $line -Encoding UTF8
}

function Add-Result([string]$Id, [string]$Status, [string]$Detail) {
    $o = [pscustomobject]@{ id = $Id; status = $Status; detail = $Detail; time = (Get-Date -Format o) }
    [void]$script:Results.Add($o)
    Write-Log ('[' + $Status + '] ' + $Id + ' - ' + $Detail)
    # Keep a partial result file so results survive if the console window is closed early.
    try {
        [pscustomobject]@{
            partial = $true
            runAt = (Get-Date -Format o)
            pass = @($script:Results | Where-Object { $_.status -eq 'PASS' }).Count
            fail = @($script:Results | Where-Object { $_.status -eq 'FAIL' }).Count
            skip = @($script:Results | Where-Object { $_.status -eq 'SKIP' }).Count
            warn = @($script:Results | Where-Object { $_.status -eq 'WARN' }).Count
            results = @($script:Results)
        } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $script:EvidenceDir 'results.partial.json') -Encoding UTF8
    } catch { }
}

function Q([string]$s) { return '"' + $s + '"' }

function Get-AppLogText {
    if (Test-Path -LiteralPath $script:AppLogPath) {
        return [IO.File]::ReadAllText($script:AppLogPath, [Text.Encoding]::UTF8)
    }
    return ''
}

function Get-LogMatchCount([string]$Pattern) {
    $t = Get-AppLogText
    return ([regex]::Matches($t, $Pattern)).Count
}

function Wait-File([string]$Path, [int]$TimeoutSec) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
        if (Test-Path -LiteralPath $Path) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

function Wait-TaskReady([string]$Name, [int]$TimeoutSec) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
        $t = Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
        if ($t -and $t.State -eq 'Ready') { return $true }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

function Read-JsonFile([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    return (Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json)
}

function New-TestPrincipal([string]$Kind) {
    switch ($Kind) {
        'UserHighest' { return New-ScheduledTaskPrincipal -UserId $script:UserName -LogonType Interactive -RunLevel Highest }
        'UserLimited' { return New-ScheduledTaskPrincipal -UserId $script:UserName -LogonType Interactive -RunLevel Limited }
        'System' { return New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\SYSTEM' -LogonType ServiceAccount -RunLevel Highest }
    }
    throw ('unknown principal kind: ' + $Kind)
}

function Register-TestTask([string]$Name, [string]$Execute, [string]$Arguments, [string]$Kind) {
    $action = New-ScheduledTaskAction -Execute $Execute -Argument $Arguments
    $principal = New-TestPrincipal $Kind
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 15)
    Register-ScheduledTask -TaskName $Name -Action $action -Principal $principal -Settings $settings -Force | Out-Null
}

function Remove-TestTask([string]$Name) {
    try { Stop-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue } catch { }
    try { Unregister-ScheduledTask -TaskName $Name -Confirm:$false -ErrorAction SilentlyContinue } catch { }
}

function New-ReleaseFlag([string]$Path) {
    [void]$script:ReleaseFiles.Add($Path)
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    return $Path
}

function Invoke-DirectHelperProbe([string]$OutFile) {
    if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
    & $script:HelperExe @('probe', $script:ConfigDir, '--out', $OutFile) | Out-Null
    $code = $LASTEXITCODE
    return [pscustomobject]@{ ExitCode = $code; Json = (Read-JsonFile $OutFile) }
}

function Invoke-LimitedHelper([string]$HelperArgs, [string]$OutFile, [int]$TimeoutSec) {
    if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
    Register-TestTask -Name $script:TaskLimited -Execute $script:HelperExe -Arguments $HelperArgs -Kind 'UserLimited'
    Start-ScheduledTask -TaskName $script:TaskLimited
    $ok = Wait-File $OutFile $TimeoutSec
    if ($ok) { [void](Wait-TaskReady $script:TaskLimited 15) }
    $info = Get-ScheduledTaskInfo -TaskName $script:TaskLimited -ErrorAction SilentlyContinue
    return [pscustomobject]@{
        TimedOut = (-not $ok)
        LastTaskResult = if ($info) { $info.LastTaskResult } else { $null }
        Json = (Read-JsonFile $OutFile)
    }
}

function Start-LimitedHolder([string]$ReadyFile, [string]$ReleaseFile, [string]$OutFile) {
    $args = 'hold ' + (Q $script:ConfigDir) + ' --seconds ' + $HoldSeconds + ' --ready ' + (Q $ReadyFile) + ' --release ' + (Q $ReleaseFile) + ' --out ' + (Q $OutFile)
    Register-TestTask -Name $script:TaskLimited -Execute $script:HelperExe -Arguments $args -Kind 'UserLimited'
    Start-ScheduledTask -TaskName $script:TaskLimited
    if (-not (Wait-File $ReadyFile 15)) { throw 'medium holder did not become ready' }
    return (Read-JsonFile $ReadyFile)
}

function Start-SystemHolder([string]$ReadyFile, [string]$ReleaseFile, [string]$OutFile) {
    $args = 'hold ' + (Q $script:ConfigDir) + ' --seconds ' + $HoldSeconds + ' --ready ' + (Q $ReadyFile) + ' --release ' + (Q $ReleaseFile) + ' --out ' + (Q $OutFile)
    Register-TestTask -Name $script:TaskSystemHold -Execute $script:HelperExe -Arguments $args -Kind 'System'
    Start-ScheduledTask -TaskName $script:TaskSystemHold
    if (-not (Wait-File $ReadyFile 15)) { throw 'SYSTEM holder did not become ready' }
    return (Read-JsonFile $ReadyFile)
}

function Trigger-TaskExpectSkip([string]$TaskName, [string]$TestId, [string]$Label) {
    $before = Get-LogMatchCount 'SKIPPED: another run is already in progress'
    Start-ScheduledTask -TaskName $TaskName
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $gotSkip = $false
    while ($sw.Elapsed.TotalSeconds -lt 15) {
        if ((Get-LogMatchCount 'SKIPPED: another run is already in progress') -gt $before) { $gotSkip = $true; break }
        Start-Sleep -Milliseconds 150
    }
    [void](Wait-TaskReady $TaskName 15)
    Start-Sleep -Milliseconds 250
    $info = Get-ScheduledTaskInfo -TaskName $TaskName -ErrorAction SilentlyContinue
    $after = Get-LogMatchCount 'SKIPPED: another run is already in progress'
    $res = if ($info) { $info.LastTaskResult } else { $null }
    if ($gotSkip -and ($after -gt $before)) {
        Add-Result $TestId 'PASS' ($Label + ': scheduled task skipped, new SKIPPED log entries=' + ($after - $before) + ', LastTaskResult=' + $res)
    } else {
        Add-Result $TestId 'FAIL' ($Label + ': expected new SKIPPED log entry, got skip=' + $gotSkip + ' count delta=' + ($after - $before) + ', LastTaskResult=' + $res)
    }
    return $res
}

# ---------------------------------------------------------------------------
# GUI helpers (Win32 via Add-Type)
# ---------------------------------------------------------------------------
try {
    Add-Type -AssemblyName System.Drawing
    if (-not ('LockTestUi' -as [type])) {
        Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class LockTestUi {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hWnd, IntPtr hWndInsertAfter, int X, int Y, int cx, int cy, uint uFlags);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
}
'@
    }
    [void][LockTestUi]::SetProcessDPIAware()
    $script:UiAvailable = $true
} catch {
    $script:UiAvailable = $false
    Write-Log ('WARN: Win32 UI helper unavailable: ' + $_.Exception.Message)
}

function Get-GuiWindow([int]$ProcessId, [int]$TimeoutSec = 12) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
        $p = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
        if ($p -and $p.MainWindowHandle -ne 0) { return [int]$p.MainWindowHandle }
        Start-Sleep -Milliseconds 200
    }
    return 0
}

function Save-WindowShot([int]$WindowHandle, [string]$Path) {
    if (-not $script:UiAvailable -or $WindowHandle -eq 0) { return $false }
    try {
        $r = New-Object LockTestUi+RECT
        [void][LockTestUi]::GetWindowRect([IntPtr]$WindowHandle, [ref]$r)
        $w = $r.Right - $r.Left
        $h = $r.Bottom - $r.Top
        if ($w -le 0 -or $h -le 0) { return $false }
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $hdc = $g.GetHdc()
        [void][LockTestUi]::PrintWindow([IntPtr]$WindowHandle, $hdc, 2)
        $g.ReleaseHdc($hdc)
        $g.Dispose()
        $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        return $true
    } catch {
        Write-Log ('WARN: screenshot failed: ' + $_.Exception.Message)
        return $false
    }
}

function Send-RelClick([int]$WindowHandle, [int]$RelX, [int]$RelY) {
    if (-not $script:UiAvailable -or $WindowHandle -eq 0) { return $false }
    try {
        $r = New-Object LockTestUi+RECT
        [void][LockTestUi]::GetWindowRect([IntPtr]$WindowHandle, [ref]$r)
        $x = $r.Left + $RelX
        $y = $r.Top + $RelY
        [void][LockTestUi]::ShowWindow([IntPtr]$WindowHandle, 9)
        [void][LockTestUi]::SetWindowPos([IntPtr]$WindowHandle, [IntPtr](-1), 0, 0, 0, 0, 0x0043)
        [void][LockTestUi]::SetForegroundWindow([IntPtr]$WindowHandle)
        Start-Sleep -Milliseconds 250
        [void][LockTestUi]::SetCursorPos($x, $y)
        Start-Sleep -Milliseconds 120
        [LockTestUi]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 60
        [LockTestUi]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        return $true
    } catch {
        Write-Log ('WARN: click failed: ' + $_.Exception.Message)
        return $false
    }
}

function Start-MediumGui([string]$PidFile) {
    if (Test-Path -LiteralPath $PidFile) { Remove-Item -LiteralPath $PidFile -Force }
    $args = 'launch --keep-alive --pidfile ' + (Q $PidFile) + ' --env ' + (Q ('CDN_IP_PREF_CONFIG=' + $script:ConfigPath)) + ' -- ' + (Q $script:AppExe)
    Register-TestTask -Name $script:TaskLimited -Execute $script:HelperExe -Arguments $args -Kind 'UserLimited'
    Start-ScheduledTask -TaskName $script:TaskLimited
    if (-not (Wait-File $PidFile 15)) { throw 'GUI launcher did not write pid file' }
    $l = Read-JsonFile $PidFile
    if (-not $l -or $l.status -ne 'STARTED' -or [int]$l.pid -le 0) { throw ('GUI launch failed: ' + (Get-Content -LiteralPath $PidFile -Raw -ErrorAction SilentlyContinue)) }
    $script:ActiveGuiPid = [int]$l.pid
    $hwnd = Get-GuiWindow $script:ActiveGuiPid 12
    return [pscustomobject]@{ Launch = $l; HWnd = $hwnd; PID = $script:ActiveGuiPid }
}

function Stop-MediumGui([int]$ProcessId) {
    if ($ProcessId -gt 0) {
        try { & taskkill.exe /F /T /PID $ProcessId 2>&1 | Out-Null } catch { }
        Start-Sleep -Milliseconds 600
    }
    # The keep-alive launcher helper exits once the GUI process is gone.
    [void](Wait-TaskReady $script:TaskLimited 10)
    if ($script:ActiveGuiPid -eq $ProcessId) { $script:ActiveGuiPid = 0 }
}

function Test-GuiDisabledUnderHolder([string]$ShotName, [string]$TestId, [string]$Label) {
    # Starts a medium-integrity GUI while a holder lock is active, screenshots it,
    # clicks the (expected disabled) DryRun button and confirms no log line was added.
    try {
        $pidFile = Join-Path $script:EvidenceDir ('state\' + $ShotName + '_pid.json')
        $logBefore = Get-AppLogText
        $gui = Start-MediumGui $pidFile
        if ($gui.HWnd -eq 0) { throw 'GUI window did not appear' }
        Start-Sleep -Milliseconds 3200
        $shotPath = Join-Path $script:EvidenceDir ('gui\' + $ShotName + '.png')
        $shotOk = Save-WindowShot $gui.HWnd $shotPath
        $clicked = Send-RelClick $gui.HWnd 164 617
        Start-Sleep -Milliseconds 1200
        $logAfter = Get-AppLogText
        $logUnchanged = ($logAfter -eq $logBefore)
        $probe = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir ('state\' + $ShotName + '_probe_after_click.json'))
        $stillBusy = ($probe.ExitCode -eq 2 -and $probe.Json -and $probe.Json.status -eq 'BUSY')
        Stop-MediumGui $gui.PID
        if ($shotOk -and $logUnchanged -and $stillBusy) {
            Add-Result $TestId 'PASS' ($Label + ': GUI screenshot=' + $shotPath + ', disabled click added no log, lock still BUSY')
        } else {
            Add-Result $TestId 'FAIL' ($Label + ': screenshot=' + $shotOk + ', click=' + $clicked + ', logUnchanged=' + $logUnchanged + ', stillBusy=' + $stillBusy)
        }
    } catch {
        Add-Result $TestId 'FAIL' ($Label + ': ' + $_.Exception.Message)
        if ($script:ActiveGuiPid -gt 0) { Stop-MediumGui $script:ActiveGuiPid }
    }
}

function Invoke-ElevatedAdminHeadless([string]$Tag) {
    $out = Join-Path $script:EvidenceDir ('state\' + $Tag + '_elevated_headless.json')
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Force }
    $skipBefore = Get-LogMatchCount 'SKIPPED: another run is already in progress'
    & $script:HelperExe @('run', '--out', $out, '--timeout', [string]$ApplyTimeoutSeconds, '--', $script:AppExe, '--scheduled-apply', '--config', $script:ConfigPath) | Out-Null
    $code = $LASTEXITCODE
    $j = Read-JsonFile $out
    Start-Sleep -Milliseconds 200
    $skipAfter = Get-LogMatchCount 'SKIPPED: another run is already in progress'
    return [pscustomobject]@{ HelperExit = $code; Json = $j; SkipAdded = ($skipAfter - $skipBefore) }
}

function Invoke-MediumHeadless([string]$Tag) {
    $out = Join-Path $script:EvidenceDir ('state\' + $Tag + '_medium_headless.json')
    $helperArgs = 'run --out ' + (Q $out) + ' --timeout ' + $ApplyTimeoutSeconds + ' -- ' + (Q $script:AppExe) + ' --scheduled-apply --config ' + (Q $script:ConfigPath)
    $r = Invoke-LimitedHelper -HelperArgs $helperArgs -OutFile $out -TimeoutSec ($ApplyTimeoutSeconds + 20)
    Start-Sleep -Milliseconds 200
    return $r
}

# ===========================================================================
# Setup
# ===========================================================================
$taskNames = @($script:TaskUserApply, $script:TaskSystemApply, $script:TaskSystemHold, $script:TaskLimited)

try {
    Write-Log ('Elevated user: ' + $script:UserName)
    Write-Log ('ConfigDir: ' + $script:ConfigDir)
    Write-Log ('Source exe: ' + $script:ExeSource)
    Write-Log ('WorkDir: ' + $script:WorkDir)
    Write-Log ('EvidenceDir: ' + $script:EvidenceDir)

    if (-not (Test-Path -LiteralPath $script:ConfigPath)) { throw ('missing config: ' + $script:ConfigPath + ' (copy cost config first)') }
    if (-not (Test-Path -LiteralPath $script:ExeSource)) { throw ('missing exe: ' + $script:ExeSource) }

    # Clean stale test tasks (never touches "CDN IP Pref Scheduled Apply")
    Get-ScheduledTask -ErrorAction SilentlyContinue | Where-Object { $_.TaskName -like 'CDN IP Pref Locktest*' } | ForEach-Object { Remove-TestTask $_.TaskName }

    New-Item -ItemType Directory -Force -Path (Join-Path $script:WorkDir 'bin') | Out-Null
    & icacls.exe $script:WorkDir /grant '*S-1-5-32-545:(OI)(CI)(RX)' '*S-1-5-11:(OI)(CI)(RX)' '*S-1-5-18:(OI)(CI)(F)' '*S-1-5-32-544:(OI)(CI)(F)' 2>&1 | Out-Null

    # Build helper from source
    $goExe = $null
    $goCmd = Get-Command go -ErrorAction SilentlyContinue
    if ($goCmd) { $goExe = $goCmd.Source }
    if (-not $goExe) {
        foreach ($cand in @((Join-Path $env:USERPROFILE 'scoop\shims\go.exe'), 'C:\Program Files\Go\bin\go.exe')) {
            if (Test-Path -LiteralPath $cand) { $goExe = $cand; break }
        }
    }
    if (-not $goExe) { throw 'go executable not found; cannot build lockhelper' }
    Push-Location $script:ModuleRoot
    try {
        $buildOut = & $goExe build -o $script:HelperExe ./test/windows_elevation/lockhelper 2>&1
        $buildCode = $LASTEXITCODE
    } finally { Pop-Location }
    if ($buildCode -ne 0 -or -not (Test-Path -LiteralPath $script:HelperExe)) {
        Add-Result 'setup.build_helper' 'FAIL' ('go build failed: ' + ($buildOut -join ' '))
        throw 'lockhelper build failed'
    }
    Add-Result 'setup.build_helper' 'PASS' ('built ' + $script:HelperExe)

    # Copy app exe to neutral medium-integrity location
    if ([IO.Path]::GetFullPath($script:ExeSource) -ne [IO.Path]::GetFullPath($script:AppExe)) {
        Copy-Item -LiteralPath $script:ExeSource -Destination $script:AppExe -Force
    }
    $srcHash = (Get-FileHash -LiteralPath $script:ExeSource -Algorithm SHA256).Hash
    $dstHash = (Get-FileHash -LiteralPath $script:AppExe -Algorithm SHA256).Hash
    if ($srcHash -ne $dstHash) { Add-Result 'setup.copy_exe' 'FAIL' ('hash mismatch src=' + $srcHash + ' dst=' + $dstHash); throw 'copied exe hash mismatch' }
    Add-Result 'setup.copy_exe' 'PASS' ('exe copied to ' + $script:AppExe + ' sha256=' + $dstHash)

    $script:HostsBeforeAll = (Get-FileHash -LiteralPath 'C:\Windows\System32\drivers\etc\hosts' -Algorithm SHA256).Hash
    Write-Log ('hosts sha256 before tests: ' + $script:HostsBeforeAll)

    # Audit existing production task
    $existing = Get-ScheduledTask -TaskName 'CDN IP Pref Scheduled Apply' -ErrorAction SilentlyContinue
    if ($existing) {
        try { Export-ScheduledTask -TaskName 'CDN IP Pref Scheduled Apply' | Set-Content -LiteralPath (Join-Path $script:EvidenceDir 'existing_production_task.xml') -Encoding UTF8 } catch { }
        $ea = $existing.Actions | Select-Object -First 1
        $ed = 'Execute=' + $ea.Execute + ' Arguments=' + $ea.Arguments
        if ($ea.Execute -ne $script:AppExe -or $ea.Arguments -notmatch [regex]::Escape($script:ConfigPath)) {
            Add-Result 'setup.existing_task_audit' 'WARN' ('Production task untouched and NOT used by this test (points elsewhere): ' + $ed)
        } else {
            Add-Result 'setup.existing_task_audit' 'INFO' ('Production task matches test exe/config: ' + $ed)
        }
    } else {
        Add-Result 'setup.existing_task_audit' 'INFO' 'No production CDN IP Pref Scheduled Apply task installed.'
    }

    # Register the real scheduled tasks used by trigger tests
    $applyArgs = '--scheduled-apply --config ' + (Q $script:ConfigPath)
    Register-TestTask -Name $script:TaskUserApply -Execute $script:AppExe -Arguments $applyArgs -Kind 'UserHighest'
    Register-TestTask -Name $script:TaskSystemApply -Execute $script:AppExe -Arguments $applyArgs -Kind 'System'
    Write-Log ('Registered scheduled tasks: ' + ($taskNames -join ', '))

    # =======================================================================
    # TEST 1: Medium (normal user) holds lock -> elevated admin + SYSTEM rejected
    # =======================================================================
    Write-Log '--- TEST 1: medium holder vs elevated admin / SYSTEM ---'
    $ready1 = Join-Path $script:EvidenceDir 'state\t1_medium_ready.json'
    $release1 = New-ReleaseFlag (Join-Path $script:EvidenceDir 'state\t1_medium_release.flag')
    $out1 = Join-Path $script:EvidenceDir 'state\t1_medium_hold_out.json'
    $hold1 = Start-LimitedHolder $ready1 $release1 $out1
    if ($hold1 -and $hold1.status -eq 'LOCKED') {
        $id1 = $hold1.identity
        $okId = ($id1.integrity -eq 'Medium' -and -not $id1.elevated)
        Add-Result 't1.medium_hold_identity' $(if ($okId) { 'PASS' } else { 'FAIL' }) ('holder identity user=' + $id1.user + ' integrity=' + $id1.integrity + ' elevated=' + $id1.elevated + ' openMode=' + $hold1.openMode)
    } else {
        Add-Result 't1.medium_hold_identity' 'FAIL' ('medium holder failed: ' + ($hold1 | ConvertTo-Json -Compress))
        throw 'cannot continue TEST 1 without medium holder'
    }
    try {
        # elevated admin probe
        $pp = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t1_admin_probe.json')
        $pid1 = $pp.Json.identity
        $passProbe = ($pp.ExitCode -eq 2 -and $pp.Json.status -eq 'BUSY' -and $pid1.integrity -eq 'High' -and $pid1.elevated)
        Add-Result 't1.admin_probe_rejected' $(if ($passProbe) { 'PASS' } else { 'FAIL' }) ('elevated probe exit=' + $pp.ExitCode + ' status=' + $pp.Json.status + ' holder/elevated=' + $pid1.integrity + '/' + $pid1.elevated)

        # elevated admin real headless
        $eh = Invoke-ElevatedAdminHeadless 't1'
        $ehExit = if ($eh.Json) { $eh.Json.exitCode } else { $null }
        $ehErr = if ($eh.Json) { $eh.Json.stderr.Trim() } else { '' }
        $passEh = ($ehExit -eq 2 -and $eh.SkipAdded -ge 1 -and $ehErr -match 'another run is already in progress')
        Add-Result 't1.admin_headless_rejected' $(if ($passEh) { 'PASS' } else { 'FAIL' }) ('elevated headless exit=' + $ehExit + ' skippedAdded=' + $eh.SkipAdded + ' stderr=' + $ehErr + ' identity=' + $(if ($eh.Json) { $eh.Json.identity.integrity + '/' + $eh.Json.identity.elevated } else { '' }))

        # real elevated user Task Scheduler job while medium holds lock
        [void](Trigger-TaskExpectSkip $script:TaskUserApply 't1.task_userapply_skipped' 'UserApply (HighestAvailable)')
        # real SYSTEM Task Scheduler job while medium holds lock
        [void](Trigger-TaskExpectSkip $script:TaskSystemApply 't1.task_systemapply_skipped' 'SystemApply (SYSTEM)')
    } finally {
        Set-Content -LiteralPath $release1 -Value 'release' -Encoding ASCII
        [void](Wait-TaskReady $script:TaskLimited 15)
        $released1 = Read-JsonFile $out1
        $free1 = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t1_after_release_probe.json')
        Add-Result 't1.lock_released' $(if ($free1.ExitCode -eq 0 -and $free1.Json.status -eq 'FREE') { 'PASS' } else { 'FAIL' }) ('after release: exit=' + $free1.ExitCode + ' status=' + $free1.Json.status + ' holderOut=' + $(if ($released1) { $released1.status } else { 'missing' }))
    }

    # =======================================================================
    # TEST 2: Elevated Administrator holds lock -> medium user rejected + GUI banner
    # =======================================================================
    Write-Log '--- TEST 2: elevated administrator holder vs medium user ---'
    $ready2 = Join-Path $script:EvidenceDir 'state\t2_admin_ready.json'
    $release2 = New-ReleaseFlag (Join-Path $script:EvidenceDir 'state\t2_admin_release.flag')
    $out2 = Join-Path $script:EvidenceDir 'state\t2_admin_hold_out.json'
    $holdArgs2 = 'hold ' + (Q $script:ConfigDir) + ' --seconds ' + $HoldSeconds + ' --ready ' + (Q $ready2) + ' --release ' + (Q $release2) + ' --out ' + (Q $out2)
    $script:DirectHolderProc = Start-Process -FilePath $script:HelperExe -ArgumentList $holdArgs2 -PassThru -WindowStyle Hidden
    if (-not (Wait-File $ready2 15)) { Add-Result 't2.admin_hold_identity' 'FAIL' 'elevated admin holder did not become ready'; throw 'admin holder failed' }
    $hold2 = Read-JsonFile $ready2
    try {
        if ($hold2 -and $hold2.status -eq 'LOCKED') {
            $id2 = $hold2.identity
            $passId2 = ($id2.integrity -eq 'High' -and $id2.elevated)
            Add-Result 't2.admin_hold_identity' $(if ($passId2) { 'PASS' } else { 'FAIL' }) ('holder identity user=' + $id2.user + ' integrity=' + $id2.integrity + ' elevated=' + $id2.elevated + ' openMode=' + $hold2.openMode)
        } else {
            Add-Result 't2.admin_hold_identity' 'FAIL' ('elevated admin holder not locked: ' + ($hold2 | ConvertTo-Json -Compress))
            throw 'admin holder not locked'
        }

        # medium probe via limited Task Scheduler task
        $mpOut = Join-Path $script:EvidenceDir 'state\t2_medium_probe.json'
        $mp = Invoke-LimitedHelper -HelperArgs ('probe ' + (Q $script:ConfigDir) + ' --out ' + (Q $mpOut)) -OutFile $mpOut -TimeoutSec 15
        $mpj = $mp.Json
        $passMp = ($mpj -and $mpj.status -eq 'BUSY' -and $mpj.identity.integrity -eq 'Medium' -and -not $mpj.identity.elevated)
        Add-Result 't2.medium_probe_rejected' $(if ($passMp) { 'PASS' } else { 'FAIL' }) ('medium probe status=' + $(if ($mpj) { $mpj.status } else { 'null' }) + ' identity=' + $(if ($mpj) { $mpj.identity.integrity + '/' + $mpj.identity.elevated } else { '' }) + ' lastTaskResult=' + $mp.LastTaskResult)

        # medium headless via limited task
        $skipBefore2 = Get-LogMatchCount 'SKIPPED: another run is already in progress'
        $mh = Invoke-MediumHeadless 't2'
        $mhExit = if ($mh.Json) { $mh.Json.exitCode } else { $null }
        $mhErr = if ($mh.Json) { $mh.Json.stderr.Trim() } else { '' }
        $skipDelta2 = (Get-LogMatchCount 'SKIPPED: another run is already in progress') - $skipBefore2
        $passMh = ($mhExit -eq 2 -and $skipDelta2 -ge 1 -and $mhErr -match 'another run is already in progress' -and $mh.Json -and $mh.Json.identity.integrity -eq 'Medium' -and -not $mh.Json.identity.elevated)
        Add-Result 't2.medium_headless_rejected' $(if ($passMh) { 'PASS' } else { 'FAIL' }) ('medium headless exit=' + $mhExit + ' skippedAdded=' + $skipDelta2 + ' stderr=' + $mhErr + ' identity=' + $(if ($mh.Json) { $mh.Json.identity.integrity + '/' + $mh.Json.identity.elevated } else { '' }) + ' lastTaskResult=' + $mh.LastTaskResult)

        # elevated task skipped while elevated admin holds lock too
        [void](Trigger-TaskExpectSkip $script:TaskUserApply 't2.task_userapply_skipped' 'UserApply (HighestAvailable) under admin holder')

        # medium GUI under admin lock
        Test-GuiDisabledUnderHolder 'gui_under_admin_lock' 't2.gui_under_admin_lock' 'medium GUI under admin holder'
    } finally {
        Set-Content -LiteralPath $release2 -Value 'release' -Encoding ASCII
        if ($script:DirectHolderProc -and -not $script:DirectHolderProc.HasExited) { [void]$script:DirectHolderProc.WaitForExit(10000) }
        $script:DirectHolderProc = $null
        $free2 = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t2_after_release_probe.json')
        Add-Result 't2.lock_released' $(if ($free2.ExitCode -eq 0 -and $free2.Json.status -eq 'FREE') { 'PASS' } else { 'FAIL' }) ('after admin release: exit=' + $free2.ExitCode + ' status=' + $free2.Json.status)
    }

    # =======================================================================
    # TEST 3: SYSTEM holds lock -> medium user rejected + GUI banner
    # =======================================================================
    Write-Log '--- TEST 3: SYSTEM holder vs medium user ---'
    $ready3 = Join-Path $script:EvidenceDir 'state\t3_system_ready.json'
    $release3 = New-ReleaseFlag (Join-Path $script:EvidenceDir 'state\t3_system_release.flag')
    $out3 = Join-Path $script:EvidenceDir 'state\t3_system_hold_out.json'
    $hold3 = Start-SystemHolder $ready3 $release3 $out3
    if ($hold3 -and $hold3.status -eq 'LOCKED') {
        $id3 = $hold3.identity
        $passId3 = ($id3.integrity -eq 'System' -and $id3.elevated)
        Add-Result 't3.system_hold_identity' $(if ($passId3) { 'PASS' } else { 'FAIL' }) ('holder identity user=' + $id3.user + ' integrity=' + $id3.integrity + ' elevated=' + $id3.elevated + ' openMode=' + $hold3.openMode)
    } else {
        Add-Result 't3.system_hold_identity' 'FAIL' ('SYSTEM holder failed: ' + ($hold3 | ConvertTo-Json -Compress))
        throw 'SYSTEM holder failed'
    }
    try {
        $mp3Out = Join-Path $script:EvidenceDir 'state\t3_medium_probe.json'
        $mp3 = Invoke-LimitedHelper -HelperArgs ('probe ' + (Q $script:ConfigDir) + ' --out ' + (Q $mp3Out)) -OutFile $mp3Out -TimeoutSec 15
        $mp3j = $mp3.Json
        $passMp3 = ($mp3j -and $mp3j.status -eq 'BUSY' -and $mp3j.identity.integrity -eq 'Medium' -and -not $mp3j.identity.elevated)
        Add-Result 't3.medium_probe_rejected' $(if ($passMp3) { 'PASS' } else { 'FAIL' }) ('medium probe status=' + $(if ($mp3j) { $mp3j.status } else { 'null' }) + ' identity=' + $(if ($mp3j) { $mp3j.identity.integrity + '/' + $mp3j.identity.elevated } else { '' }) + ' lastTaskResult=' + $mp3.LastTaskResult)

        $skipBefore3 = Get-LogMatchCount 'SKIPPED: another run is already in progress'
        $mh3 = Invoke-MediumHeadless 't3'
        $mh3Exit = if ($mh3.Json) { $mh3.Json.exitCode } else { $null }
        $mh3Err = if ($mh3.Json) { $mh3.Json.stderr.Trim() } else { '' }
        $skipDelta3 = (Get-LogMatchCount 'SKIPPED: another run is already in progress') - $skipBefore3
        $passMh3 = ($mh3Exit -eq 2 -and $skipDelta3 -ge 1 -and $mh3Err -match 'another run is already in progress' -and $mh3.Json -and $mh3.Json.identity.integrity -eq 'Medium' -and -not $mh3.Json.identity.elevated)
        Add-Result 't3.medium_headless_rejected' $(if ($passMh3) { 'PASS' } else { 'FAIL' }) ('medium headless exit=' + $mh3Exit + ' skippedAdded=' + $skipDelta3 + ' stderr=' + $mh3Err + ' identity=' + $(if ($mh3.Json) { $mh3.Json.identity.integrity + '/' + $mh3.Json.identity.elevated } else { '' }) + ' lastTaskResult=' + $mh3.LastTaskResult)

        Test-GuiDisabledUnderHolder 'gui_under_system_lock' 't3.gui_under_system_lock' 'medium GUI under SYSTEM holder'
    } finally {
        Set-Content -LiteralPath $release3 -Value 'release' -Encoding ASCII
        [void](Wait-TaskReady $script:TaskSystemHold 20)
        $info3 = Get-ScheduledTaskInfo -TaskName $script:TaskSystemHold -ErrorAction SilentlyContinue
        $released3 = Read-JsonFile $out3
        $free3 = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t3_after_release_probe.json')
        Add-Result 't3.lock_released' $(if ($free3.ExitCode -eq 0 -and $free3.Json.status -eq 'FREE') { 'PASS' } else { 'FAIL' }) ('after SYSTEM release: exit=' + $free3.ExitCode + ' status=' + $free3.Json.status + ' taskResult=' + $(if ($info3) { $info3.LastTaskResult } else { $null }) + ' holderOut=' + $(if ($released3) { $released3.status } else { 'missing' }))
    }

    # =======================================================================
    # TEST 4: Medium GUI holds lock -> real scheduled apply task skipped; GUI completes
    # =======================================================================
    Write-Log '--- TEST 4: medium GUI holds lock, real scheduled task skip + standalone apply ---'
    $hostsBeforeGui = (Get-FileHash -LiteralPath 'C:\Windows\System32\drivers\etc\hosts' -Algorithm SHA256).Hash
    try {
        $guiPidFile = Join-Path $script:EvidenceDir 'state\t4_gui_pid.json'
        $gui = Start-MediumGui $guiPidFile
        if ($gui.HWnd -eq 0) { throw 'medium GUI window did not appear' }
        Start-Sleep -Milliseconds 2800
        $guiLaunchProbe = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t4_gui_idle_probe.json')
        $guiId = (Read-JsonFile $guiPidFile).identity
        $passGuiId = ($guiId -and $guiId.integrity -eq 'Medium' -and -not $guiId.elevated)
        Add-Result 't4.gui_identity' $(if ($passGuiId) { 'PASS' } else { 'FAIL' }) ('GUI launched via limited task identity=' + $(if ($guiId) { $guiId.integrity + '/' + $guiId.elevated } else { 'missing' }) + ' idleLock=' + $(if ($guiLaunchProbe.Json) { $guiLaunchProbe.Json.status } else { 'null' }))

        $guiBusy = $false
        $clickAttempts = 0
        for ($attempt = 1; $attempt -le 3 -and -not $guiBusy; $attempt++) {
            $clickAttempts = $attempt
            [void](Send-RelClick $gui.HWnd 164 617)
            $sw = [Diagnostics.Stopwatch]::StartNew()
            while ($sw.Elapsed.TotalSeconds -lt 3) {
                $gp = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t4_gui_busy_probe_tmp.json')
                if ($gp.ExitCode -eq 2) { $guiBusy = $true; break }
                Start-Sleep -Milliseconds 150
            }
        }
        Write-Log ('GUI DryRun click attempts=' + $clickAttempts + ' busy=' + $guiBusy)
        if ($guiBusy) {
            [void](Save-WindowShot $gui.HWnd (Join-Path $script:EvidenceDir 'gui\gui_holding_lock.png'))
            Write-Log 'Medium GUI acquired lock; triggering elevated UserApply scheduled task'
            [void](Trigger-TaskExpectSkip $script:TaskUserApply 't4.gui_hold_task_skipped' 'UserApply under GUI lock')

            # GUI must still be alive and still holding lock right after skipped task
            $stillAlive = [bool](Get-Process -Id $gui.PID -ErrorAction SilentlyContinue)
            $stillBusyProbe = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t4_gui_after_task_probe.json')
            $stillBusy = ($stillBusyProbe.ExitCode -eq 2)
            Add-Result 't4.gui_not_disturbed' $(if ($stillAlive -and $stillBusy) { 'PASS' } else { 'FAIL' }) ('GUI alive=' + $stillAlive + ' lockBusy=' + $stillBusy)

            $dryBefore = Get-LogMatchCount 'cdn-ip-pref dry-run:'
            $w = [Diagnostics.Stopwatch]::StartNew()
            while ($w.Elapsed.TotalSeconds -lt $GuiRunTimeoutSeconds) {
                $p = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t4_gui_wait_probe_tmp.json')
                if ($p.ExitCode -eq 0) { break }
                Start-Sleep -Milliseconds 500
            }
            $guiFinished = ($p.ExitCode -eq 0)
            Start-Sleep -Milliseconds 1200
            [void](Save-WindowShot $gui.HWnd (Join-Path $script:EvidenceDir 'gui\gui_holding_lock_done.png'))
            $dryAfter = Get-LogMatchCount 'cdn-ip-pref dry-run:'
            $hostsAfterGui = (Get-FileHash -LiteralPath 'C:\Windows\System32\drivers\etc\hosts' -Algorithm SHA256).Hash
            Add-Result 't4.gui_dryrun_completed' $(if ($guiFinished -and ($dryAfter -gt $dryBefore) -and $hostsAfterGui -eq $hostsBeforeGui) { 'PASS' } else { 'FAIL' }) ('finished=' + $guiFinished + ' dryRunLogDelta=' + ($dryAfter - $dryBefore) + ' hostsUnchanged=' + ($hostsAfterGui -eq $hostsBeforeGui) + ' elapsedSec=' + [math]::Round($w.Elapsed.TotalSeconds, 1))
        } else {
            Add-Result 't4.gui_hold_task_skipped' 'FAIL' ('GUI did not acquire lock after ' + $clickAttempts + ' click(s), probe=' + $(if ($guiLaunchProbe.Json) { $guiLaunchProbe.Json.status } else { 'null' }))
            Add-Result 't4.gui_not_disturbed' 'FAIL' 'skipped because GUI lock was not acquired'
            Add-Result 't4.gui_dryrun_completed' 'FAIL' 'skipped because GUI lock was not acquired'
        }
        Stop-MediumGui $gui.PID
        Start-Sleep -Milliseconds 600
    } catch {
        Add-Result 't4.gui_phase' 'FAIL' $_.Exception.Message
        if ($script:ActiveGuiPid -gt 0) { Stop-MediumGui $script:ActiveGuiPid }
    }

    # Standalone real scheduled task apply run (elevated UserApply, no holder)
    if ($SkipApplyRun) {
        Add-Result 't4.standalone_userapply_apply' 'SKIP' 'SkipApplyRun specified'
    } else {
        $freeBefore = Invoke-DirectHelperProbe (Join-Path $script:EvidenceDir 'state\t4_before_standalone_probe.json')
        if ($freeBefore.ExitCode -ne 0) {
            Add-Result 't4.standalone_userapply_apply' 'FAIL' 'lock is not free before standalone task: ' + $freeBefore.Json.status
        } else {
            $logBefore = Get-AppLogText
            $hostsBeforeApply = (Get-FileHash -LiteralPath 'C:\Windows\System32\drivers\etc\hosts' -Algorithm SHA256).Hash
            Write-Log ('Starting standalone real scheduled task "' + $script:TaskUserApply + '"; waiting up to ' + $ApplyTimeoutSeconds + 's (do NOT close this window)...')
            Start-ScheduledTask -TaskName $script:TaskUserApply
            $sw = [Diagnostics.Stopwatch]::StartNew()
            $newLog = ''
            $nextProgress = 10
            while ($sw.Elapsed.TotalSeconds -lt $ApplyTimeoutSeconds) {
                Start-Sleep -Milliseconds 500
                $elapsed = $sw.Elapsed.TotalSeconds
                if ($elapsed -ge $nextProgress) {
                    Write-Log ('  standalone task still running... elapsed=' + [math]::Round($elapsed) + 's')
                    $nextProgress += 10
                }
                $nowLog = Get-AppLogText
                if ($nowLog.Length -gt $logBefore.Length) {
                    $newLog = $nowLog.Substring($logBefore.Length)
                    if ($newLog -match 'cdn-ip-pref applied:|FAILED:') { break }
                }
            }
            Write-Log ('Standalone task finished waiting after ' + [math]::Round($sw.Elapsed.TotalSeconds, 1) + 's')
            [void](Wait-TaskReady $script:TaskUserApply 15)
            Start-Sleep -Milliseconds 300
            $info = Get-ScheduledTaskInfo -TaskName $script:TaskUserApply -ErrorAction SilentlyContinue
            $res = if ($info) { $info.LastTaskResult } else { $null }
            $newLog = ''
            $nowLog = Get-AppLogText
            if ($nowLog.Length -gt $logBefore.Length) { $newLog = $nowLog.Substring($logBefore.Length) }
            $hostsAfterApply = (Get-FileHash -LiteralPath 'C:\Windows\System32\drivers\etc\hosts' -Algorithm SHA256).Hash
            $backupPath = Join-Path $script:ConfigDir 'hosts.backup'
            $passApply = ($res -eq 0 -and $newLog -match 'cdn-ip-pref applied:')
            $detail = 'LastTaskResult=' + $res + ' elapsedSec=' + [math]::Round($sw.Elapsed.TotalSeconds, 1) + ' applied=' + [bool]($newLog -match 'cdn-ip-pref applied:') + ' failed=' + [bool]($newLog -match 'FAILED:') + ' hostsChanged=' + ($hostsAfterApply -ne $hostsBeforeApply) + ' backupExists=' + (Test-Path -LiteralPath $backupPath)
            if ($newLog -match 'FAILED:') { $detail += ' logFailedLine=' + (($newLog -split "`r?`n" | Where-Object { $_ -match 'FAILED:' } | Select-Object -First 1)) }
            Add-Result 't4.standalone_userapply_apply' $(if ($passApply) { 'PASS' } else { 'FAIL' }) $detail
        }
    }
}
catch {
    Write-Log ('FATAL: ' + $_.Exception.Message)
    if (-not ($script:Results | Where-Object { $_.status -eq 'FAIL' })) {
        Add-Result 'script.fatal' 'FAIL' $_.Exception.Message
    }
}
finally {
    # Release any holders that are still active
    foreach ($rf in $script:ReleaseFiles) {
        try { if ($rf -and -not (Test-Path -LiteralPath $rf)) { Set-Content -LiteralPath $rf -Value 'release' -Encoding ASCII } } catch { }
    }
    if ($script:ActiveGuiPid -gt 0) { Stop-MediumGui $script:ActiveGuiPid }
    if ($script:DirectHolderProc -and -not $script:DirectHolderProc.HasExited) { try { $script:DirectHolderProc.WaitForExit(3000) | Out-Null } catch { }; if (-not $script:DirectHolderProc.HasExited) { try { $script:DirectHolderProc.Kill() } catch { } } }
    Start-Sleep -Milliseconds 800
    if (-not $KeepTasks) {
        foreach ($tn in $taskNames) { Remove-TestTask $tn }
    }

    $pass = @($script:Results | Where-Object { $_.status -eq 'PASS' }).Count
    $fail = @($script:Results | Where-Object { $_.status -eq 'FAIL' }).Count
    $skip = @($script:Results | Where-Object { $_.status -eq 'SKIP' }).Count
    $warn = @($script:Results | Where-Object { $_.status -eq 'WARN' }).Count
    $summary = [pscustomobject]@{
        runAt = (Get-Date -Format o)
        elevatedUser = $script:UserName
        configDir = $script:ConfigDir
        evidenceDir = $script:EvidenceDir
        appExe = $script:AppExe
        pass = $pass
        fail = $fail
        skip = $skip
        warn = $warn
        results = @($script:Results)
    }
    try {
        $summary | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $script:EvidenceDir 'results.json') -Encoding UTF8
        $lines = New-Object System.Collections.ArrayList
        [void]$lines.Add('PASS=' + $pass + ' FAIL=' + $fail + ' SKIP=' + $skip + ' WARN=' + $warn)
        foreach ($r in $script:Results) { [void]$lines.Add(('[' + $r.status + '] ' + $r.id + ' - ' + $r.detail)) }
        Set-Content -LiteralPath (Join-Path $script:EvidenceDir 'summary.txt') -Value ($lines -join "`r`n") -Encoding UTF8
    } catch { Write-Host ('failed to write results: ' + $_.Exception.Message) }
    Write-Host ('PASS=' + $pass + ' FAIL=' + $fail + ' SKIP=' + $skip + ' WARN=' + $warn)
    Write-Host ('Evidence: ' + $script:EvidenceDir)
    $script:ExitCode = if ($fail -gt 0) { 1 } else { 0 }
}
exit $script:ExitCode
