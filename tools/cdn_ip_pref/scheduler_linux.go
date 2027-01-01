//go:build linux

package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	linuxProtectedDir = "/usr/local/libexec/cdn-ip-pref"
	linuxProtectedExe = "/usr/local/libexec/cdn-ip-pref/cdn-ip-pref"
	linuxMarkerPath   = "/usr/local/libexec/cdn-ip-pref/schedule.json"
	linuxServicePath  = "/etc/systemd/system/cdn-ip-pref-apply.service"
	linuxTimerPath    = "/etc/systemd/system/cdn-ip-pref-apply.timer"
	linuxServiceUnit  = "cdn-ip-pref-apply.service"
	linuxTimerUnit    = "cdn-ip-pref-apply.timer"
)

func xdgAutostartPath() string {
	base := os.Getenv("XDG_CONFIG_HOME")
	if base == "" {
		if home, err := os.UserHomeDir(); err == nil {
			base = filepath.Join(home, ".config")
		}
	}
	return filepath.Join(base, "autostart", "cdn-ip-pref.desktop")
}

func desktopQuote(s string) string {
	s = strings.ReplaceAll(s, `\`, `\\`)
	s = strings.ReplaceAll(s, `"`, `\"`)
	return `"` + s + `"`
}

func platformSetAutostart(enabled bool, exe string) error {
	path := xdgAutostartPath()
	if !enabled {
		if err := os.Remove(path); err != nil && !os.IsNotExist(err) {
			return err
		}
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	content := fmt.Sprintf(`[Desktop Entry]
Type=Application
Name=CDN IP Pref
Comment=Cloudflare edge IP preference for hosts
Exec=%s --background
X-GNOME-Autostart-enabled=true
Hidden=false
NoDisplay=false
Terminal=false
`, desktopQuote(exe))
	return os.WriteFile(path, []byte(content), 0o644)
}

func systemdQuote(s string) string {
	s = strings.ReplaceAll(s, `\`, `\\`)
	s = strings.ReplaceAll(s, `"`, `\"`)
	return `"` + s + `"`
}

func serviceUnit(configPath string) string {
	dir := filepath.Dir(configPath)
	return fmt.Sprintf(`[Unit]
Description=CDN IP Pref scheduled apply
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=%s --scheduled-apply --config %s
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=/etc %s
`, linuxProtectedExe, systemdQuote(configPath), systemdQuote(dir))
}

func timerUnit(intervalHours float64) string {
	minutes := intervalMinutes(intervalHours)
	return fmt.Sprintf(`[Unit]
Description=Run CDN IP Pref scheduled apply every %d minutes

[Timer]
OnBootSec=2min
OnUnitActiveSec=%dmin
AccuracySec=1min
Persistent=true
Unit=%s

[Install]
WantedBy=timers.target
`, minutes, minutes, linuxServiceUnit)
}

func copyProtectedExeLinux(src string) error {
	if src == "" {
		return errors.New("source executable path is empty")
	}
	if filepath.Clean(src) == filepath.Clean(linuxProtectedExe) {
		return nil
	}
	raw, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(linuxProtectedDir, 0o755); err != nil {
		return err
	}
	tmp := linuxProtectedExe + ".new"
	if err := os.WriteFile(tmp, raw, 0o755); err != nil {
		return err
	}
	if err := os.Chmod(tmp, 0o755); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	_ = os.Chown(tmp, 0, 0)
	_ = os.Chown(linuxProtectedDir, 0, 0)
	if err := os.Rename(tmp, linuxProtectedExe); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	return nil
}

func writeMarkerLinux(interval float64, configPath string) error {
	b, _ := json.MarshalIndent(scheduleMarker{Version: schedulerMarkerVersion, IntervalHours: interval, ConfigPath: configPath}, "", "  ")
	if err := os.WriteFile(linuxMarkerPath, b, 0o644); err != nil {
		return err
	}
	_ = os.Chown(linuxMarkerPath, 0, 0)
	return nil
}

func writeRootFile(path, content string, mode os.FileMode) error {
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		return err
	}
	_ = os.Chmod(path, mode)
	_ = os.Chown(path, 0, 0)
	return nil
}

func runCmd(name string, args ...string) error {
	out, err := exec.Command(name, args...).CombinedOutput()
	if err != nil {
		return fmt.Errorf("%s %s failed: %v: %s", name, strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return nil
}

func installLinuxUnits(configPath string, intervalHours float64) error {
	if err := writeRootFile(linuxServicePath, serviceUnit(configPath), 0o644); err != nil {
		return err
	}
	if err := writeRootFile(linuxTimerPath, timerUnit(intervalHours), 0o644); err != nil {
		return err
	}
	_ = runCmd("systemctl", "daemon-reload")
	if err := runCmd("systemctl", "enable", linuxTimerUnit); err != nil {
		return err
	}
	if err := runCmd("systemctl", "restart", linuxTimerUnit); err != nil {
		return err
	}
	return nil
}

func removeLinuxUnits() error {
	_ = runCmd("systemctl", "disable", "--now", linuxTimerUnit)
	_ = os.Remove(linuxServicePath)
	_ = os.Remove(linuxTimerPath)
	_ = runCmd("systemctl", "daemon-reload")
	exe, _ := os.Executable()
	if filepath.Clean(exe) != filepath.Clean(linuxProtectedExe) {
		_ = os.Remove(linuxProtectedExe)
		_ = os.Remove(linuxMarkerPath)
		_ = os.Remove(linuxProtectedDir)
	}
	return nil
}

func systemctlShow(unit string, props ...string) map[string]string {
	args := []string{"show", unit}
	for _, p := range props {
		args = append(args, "-p", p)
	}
	out, err := exec.Command("systemctl", args...).Output()
	if err != nil {
		return map[string]string{}
	}
	res := map[string]string{}
	for _, line := range strings.Split(string(out), "\n") {
		if k, v, ok := strings.Cut(strings.TrimSpace(line), "="); ok {
			res[k] = v
		}
	}
	return res
}

// timerNextRun 以墙上时间返回下次触发时间。systemctl show 对 OnUnitActiveSec
// 型 timer 只给单调时长（或 infinity），所以改用 list-timers 里算好的绝对时间。
func timerNextRun() string {
	out, err := exec.Command("systemctl", "list-timers", "--all", "--output=json", linuxTimerUnit).Output()
	if err != nil {
		return ""
	}
	return parseTimerNextRun(out)
}

func parseTimerNextRun(out []byte) string {
	var entries []struct {
		Next int64 `json:"next"`
	}
	if json.Unmarshal(out, &entries) != nil || len(entries) == 0 || entries[0].Next <= 0 {
		return ""
	}
	return time.UnixMicro(entries[0].Next).Format("Mon 2006-01-02 15:04:05 MST")
}

func platformSchedulerStatus(configPath string) SchedulerStatus {
	st := SchedulerStatus{
		Platform:           "linux",
		AutostartSupported: true,
		Detail:             "systemd timer 使用普通用户配置路径；受保护副本在 /usr/local/libexec/cdn-ip-pref/",
		ProtectedExe:       linuxProtectedExe,
	}
	desktop := xdgAutostartPath()
	if raw, err := os.ReadFile(desktop); err == nil {
		s := string(raw)
		st.AutostartEnabled = !strings.Contains(s, "Hidden=true")
		st.AutostartDetail = desktop
	} else {
		st.AutostartDetail = "XDG autostart: " + desktop
	}
	if _, err := os.Stat(linuxProtectedExe); err == nil {
		st.ProtectedCopyExists = true
		if exe, err := os.Executable(); err == nil {
			st.ProtectedCopyMatches = fileSHA256(exe) != "" && fileSHA256(exe) == fileSHA256(linuxProtectedExe)
		}
	}
	if raw, err := os.ReadFile(linuxMarkerPath); err == nil {
		var m scheduleMarker
		if json.Unmarshal(raw, &m) == nil {
			st.TaskIntervalHours = m.IntervalHours
			st.MarkerVersion = m.Version
		}
	}
	if _, err := os.Stat(linuxTimerPath); err == nil {
		st.TaskSupported = true
		st.TaskInstalled = true
		props := systemctlShow(linuxTimerUnit, "ActiveState")
		st.TaskState = props["ActiveState"]
		if st.TaskState == "" {
			st.TaskState = "installed"
		}
		st.NextRunAt = timerNextRun()
		svc := systemctlShow(linuxServiceUnit, "ExecMainStartTimestamp", "ExecMainStatus", "Result")
		st.TaskLastRunAt = svc["ExecMainStartTimestamp"]
		st.TaskLastResult = svc["ExecMainStatus"]
		if st.TaskLastResult == "" {
			st.TaskLastResult = svc["Result"]
		}
	} else {
		st.TaskSupported = true
		st.TaskInstalled = false
	}
	return st
}

func executeSchedulerRequest(req schedulerRequest) error {
	if err := validateSchedulerRequest(req); err != nil {
		return err
	}
	switch req.Action {
	case "install":
		if err := copyProtectedExeLinux(req.SourceExe); err != nil {
			return err
		}
		if err := writeMarkerLinux(req.IntervalHours, req.ConfigPath); err != nil {
			return err
		}
		return installLinuxUnits(req.ConfigPath, req.IntervalHours)
	case "sync":
		if err := copyProtectedExeLinux(req.SourceExe); err != nil {
			return err
		}
		if req.IntervalHours > 0 {
			if err := writeMarkerLinux(req.IntervalHours, req.ConfigPath); err != nil {
				return err
			}
			if _, err := os.Stat(linuxTimerPath); err == nil {
				return installLinuxUnits(req.ConfigPath, req.IntervalHours)
			}
		}
		return nil
	case "remove":
		return removeLinuxUnits()
	}
	return errors.New("unknown scheduler action")
}

func fixScheduledFileOwnership(configPath string, files ...string) {
	if os.Geteuid() != 0 {
		return
	}
	st, err := os.Stat(configPath)
	if err != nil {
		if u, uerr := user.Current(); uerr == nil {
			uid, _ := strconv.Atoi(u.Uid)
			gid, _ := strconv.Atoi(u.Gid)
			for _, f := range files {
				_ = os.Chown(f, uid, gid)
			}
		}
		return
	}
	sys, ok := st.Sys().(*syscall.Stat_t)
	if !ok {
		return
	}
	for _, f := range files {
		if _, err := os.Stat(f); err == nil {
			_ = os.Chown(f, int(sys.Uid), int(sys.Gid))
		}
	}
}
