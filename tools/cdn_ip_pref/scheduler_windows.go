//go:build windows

package main

import (
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"html"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf16"
)

const (
	trayTaskName     = "CDN IP Pref Tray"
	applyTaskName    = "CDN IP Pref Scheduled Apply"
	protectedDirName = "CDN IP Pref"
	protectedExeName = "cdn-ip-pref.exe"
	schedulerMarker  = "schedule.json"
)

type taskQuery struct {
	TrayExists bool   `json:"tray_exists"`
	TrayState  string `json:"tray_state"`
	TaskExists bool   `json:"task_exists"`
	TaskState  string `json:"task_state"`
	NextRun    string `json:"next_run"`
	LastRun    string `json:"last_run"`
	LastResult string `json:"last_result"`
}

func protectedDir() string {
	base := os.Getenv("ProgramFiles")
	if base == "" {
		base = `C:\Program Files`
	}
	return filepath.Join(base, protectedDirName)
}

func protectedExePath() string {
	return filepath.Join(protectedDir(), protectedExeName)
}

func markerPath() string {
	return filepath.Join(protectedDir(), schedulerMarker)
}

func psQuote(s string) string {
	return strings.ReplaceAll(s, "'", "''")
}

func runPowerShell(script string) (string, error) {
	bin, err := exec.LookPath("pwsh")
	if err != nil {
		bin = "powershell"
	}
	full := "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; " + script
	u := utf16.Encode([]rune(full))
	buf := make([]byte, len(u)*2)
	for i, v := range u {
		buf[i*2] = byte(v)
		buf[i*2+1] = byte(v >> 8)
	}
	enc := base64.StdEncoding.EncodeToString(buf)
	out, err := exec.Command(bin, "-NoProfile", "-NonInteractive", "-EncodedCommand", enc).Output()
	if err != nil {
		return "", err
	}
	return strings.TrimSpace(string(out)), nil
}

func queryTasks() taskQuery {
	script := `
$out = [ordered]@{tray_exists=$false; tray_state=''; task_exists=$false; task_state=''; next_run=''; last_run=''; last_result=''}
try {
  $t = Get-ScheduledTask -TaskName 'CDN IP Pref Tray' -ErrorAction SilentlyContinue
  if ($t) { $out.tray_exists = $true; $out.tray_state = [string]$t.State }
} catch {}
try {
  $t = Get-ScheduledTask -TaskName 'CDN IP Pref Scheduled Apply' -ErrorAction SilentlyContinue
  if ($t) {
    $out.task_exists = $true
    $out.task_state = [string]$t.State
    $i = Get-ScheduledTaskInfo -TaskName 'CDN IP Pref Scheduled Apply' -ErrorAction SilentlyContinue
    if ($i) {
      if ($i.NextRunTime) { $out.next_run = $i.NextRunTime.ToString('yyyy-MM-dd HH:mm:ss') }
      if ($i.LastRunTime -and $i.LastRunTime.Year -gt 2000) { $out.last_run = $i.LastRunTime.ToString('yyyy-MM-dd HH:mm:ss') }
      $out.last_result = [string]$i.LastTaskResult
    }
  }
} catch {}
$out | ConvertTo-Json -Compress
`
	out, err := runPowerShell(script)
	if err != nil {
		return taskQuery{}
	}
	if idx := strings.Index(out, "{"); idx >= 0 {
		out = out[idx:]
	}
	var q taskQuery
	_ = json.Unmarshal([]byte(out), &q)
	return q
}

func platformSchedulerStatus(configPath string) SchedulerStatus {
	q := queryTasks()
	st := SchedulerStatus{
		Platform:           "windows",
		AutostartSupported: true,
		AutostartEnabled:   q.TrayExists,
		AutostartDetail:    "登录后延迟 15 秒启动到托盘",
		TaskSupported:      true,
		TaskInstalled:      q.TaskExists,
		TaskState:          q.TaskState,
		NextRunAt:          q.NextRun,
		TaskLastRunAt:      q.LastRun,
		TaskLastResult:     q.LastResult,
		ProtectedExe:       protectedExePath(),
		Detail:             "计划任务使用 Program Files 下的受保护副本，以最高权限运行一次后退出",
	}
	if raw, err := os.ReadFile(markerPath()); err == nil {
		var m scheduleMarker
		if json.Unmarshal(raw, &m) == nil {
			st.TaskIntervalHours = m.IntervalHours
			st.MarkerVersion = m.Version
		}
	}
	if _, err := os.Stat(st.ProtectedExe); err == nil {
		st.ProtectedCopyExists = true
		if exe, err := os.Executable(); err == nil {
			st.ProtectedCopyMatches = fileSHA256(exe) != "" && fileSHA256(exe) == fileSHA256(st.ProtectedExe)
		}
	}
	return st
}

func platformSetAutostart(enabled bool, exe string) error {
	user := currentUserName()
	var script string
	if enabled {
		script = fmt.Sprintf(`
$ErrorActionPreference = 'Stop'
$a = New-ScheduledTaskAction -Execute '%s' -Argument '--background'
$t = New-ScheduledTaskTrigger -AtLogOn -User '%s'
$t.Delay = 'PT15S'
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName 'CDN IP Pref Tray' -Action $a -Trigger $t -Settings $s -Description 'CDN IP Pref tray autostart' -Force | Out-Null
`, psQuote(exe), psQuote(user))
	} else {
		script = `
$ErrorActionPreference = 'SilentlyContinue'
Unregister-ScheduledTask -TaskName 'CDN IP Pref Tray' -Confirm:$false
`
	}
	out, err := runPowerShell(script)
	if err != nil {
		return fmt.Errorf("update startup task failed: %v %s", err, out)
	}
	return nil
}

func copyProtectedExeWindows(src string) error {
	if src == "" {
		return errors.New("source executable path is empty")
	}
	target := protectedExePath()
	if filepath.Clean(src) == filepath.Clean(target) {
		return nil
	}
	raw, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	dir := protectedDir()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	tmp := target + ".new"
	if err := os.WriteFile(tmp, raw, 0o755); err != nil {
		return err
	}
	if err := os.Remove(target); err != nil && !os.IsNotExist(err) {
		_ = os.Remove(tmp)
		return err
	}
	if err := os.Rename(tmp, target); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	// Lock the directory down: SYSTEM/Administrators full, Users read/execute.
	_ = exec.Command("icacls", dir, "/inheritance:r",
		"/grant:r", "*S-1-5-18:(OI)(CI)F",
		"/grant:r", "*S-1-5-32-544:(OI)(CI)F",
		"/grant:r", "*S-1-5-32-545:(OI)(CI)RX").Run()
	return nil
}

func writeMarker(interval float64, configPath string) error {
	b, _ := json.MarshalIndent(scheduleMarker{Version: schedulerMarkerVersion, IntervalHours: interval, ConfigPath: configPath}, "", "  ")
	return os.WriteFile(markerPath(), b, 0o644)
}

func taskXML(exe, configPath string, intervalHours float64, user string) string {
	minutes := intervalMinutes(intervalHours)
	interval := fmt.Sprintf("PT%dM", minutes)
	startBoundary := time.Now().Add(time.Minute).Format("2006-01-02T15:04:05")
	taskUser := html.EscapeString(user)
	taskExe := html.EscapeString(exe)
	taskArgs := html.EscapeString(fmt.Sprintf(`--scheduled-apply --config "%s"`, configPath))
	return fmt.Sprintf(`<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>CDN IP Pref scheduled apply</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>%s</UserId>
      <Delay>PT15S</Delay>
    </LogonTrigger>
    <TimeTrigger>
      <StartBoundary>%s</StartBoundary>
      <Enabled>true</Enabled>
      <Repetition>
        <Interval>%s</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>%s</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT2H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>%s</Command>
      <Arguments>%s</Arguments>
    </Exec>
  </Actions>
</Task>
`, taskUser, startBoundary, interval, taskUser, taskExe, taskArgs)
}

func writeTaskUTF16(path, content string) error {
	u := utf16.Encode([]rune(content))
	buf := make([]byte, 0, 2+len(u)*2)
	buf = append(buf, 0xFF, 0xFE)
	for _, v := range u {
		buf = append(buf, byte(v), byte(v>>8))
	}
	return os.WriteFile(path, buf, 0o600)
}

func createTaskWindows(exe, configPath string, intervalHours float64, user string) error {
	tmp, err := os.CreateTemp("", "cdn-ip-pref-task-*.xml")
	if err != nil {
		return err
	}
	name := tmp.Name()
	_ = tmp.Close()
	defer os.Remove(name)
	if err := writeTaskUTF16(name, taskXML(exe, configPath, intervalHours, user)); err != nil {
		return err
	}
	out, err := exec.Command("schtasks", "/Create", "/TN", applyTaskName, "/XML", name, "/F").CombinedOutput()
	if err != nil {
		return fmt.Errorf("create scheduled task failed: %v: %s", err, strings.TrimSpace(string(out)))
	}
	return nil
}

func deleteTaskWindows() error {
	out, err := exec.Command("schtasks", "/Delete", "/TN", applyTaskName, "/F").CombinedOutput()
	if err != nil {
		msg := strings.TrimSpace(string(out))
		if strings.Contains(strings.ToLower(msg), "cannot find") || strings.Contains(msg, "找不到") {
			return nil
		}
		return fmt.Errorf("delete scheduled task failed: %v: %s", err, msg)
	}
	return nil
}

func executeSchedulerRequest(req schedulerRequest) error {
	if err := validateSchedulerRequest(req); err != nil {
		return err
	}
	switch req.Action {
	case "install":
		if err := copyProtectedExeWindows(req.SourceExe); err != nil {
			return err
		}
		if err := writeMarker(req.IntervalHours, req.ConfigPath); err != nil {
			return err
		}
		return createTaskWindows(protectedExePath(), req.ConfigPath, req.IntervalHours, req.UserName)
	case "sync":
		if err := copyProtectedExeWindows(req.SourceExe); err != nil {
			return err
		}
		q := queryTasks()
		if q.TaskExists && req.IntervalHours > 0 {
			if err := writeMarker(req.IntervalHours, req.ConfigPath); err != nil {
				return err
			}
			return createTaskWindows(protectedExePath(), req.ConfigPath, req.IntervalHours, req.UserName)
		}
		return nil
	case "remove":
		if err := deleteTaskWindows(); err != nil {
			return err
		}
		exe, _ := os.Executable()
		target := protectedExePath()
		if filepath.Clean(exe) != filepath.Clean(target) {
			_ = os.Remove(target)
			_ = os.Remove(markerPath())
			_ = os.Remove(protectedDir())
		}
		return nil
	}
	return errors.New("unknown scheduler action")
}

func fixScheduledFileOwnership(configPath string, files ...string) {}
