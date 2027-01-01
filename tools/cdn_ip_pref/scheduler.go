package main

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"math"
	"os"
	"os/user"
	"strings"
)

type schedulerRequest struct {
	Action        string  `json:"action"`
	SourceExe     string  `json:"source_exe"`
	ConfigPath    string  `json:"config_path"`
	UserName      string  `json:"user_name"`
	IntervalHours float64 `json:"interval_hours"`
}

type scheduleMarker struct {
	Version       int     `json:"version"`
	IntervalHours float64 `json:"interval_hours"`
	ConfigPath    string  `json:"config_path"`
}

const schedulerMarkerVersion = 2

type SchedulerStatus struct {
	Platform             string  `json:"platform"`
	AutostartSupported   bool    `json:"autostartSupported"`
	AutostartEnabled     bool    `json:"autostartEnabled"`
	AutostartDetail      string  `json:"autostartDetail"`
	TaskSupported        bool    `json:"taskSupported"`
	TaskInstalled        bool    `json:"taskInstalled"`
	TaskIntervalHours    float64 `json:"taskIntervalHours"`
	MarkerVersion        int     `json:"markerVersion"`
	TaskState            string  `json:"taskState"`
	NextRunAt            string  `json:"nextRunAt"`
	TaskLastRunAt        string  `json:"taskLastRunAt"`
	TaskLastResult       string  `json:"taskLastResult"`
	ProtectedExe         string  `json:"protectedExe"`
	ProtectedCopyExists  bool    `json:"protectedCopyExists"`
	ProtectedCopyMatches bool    `json:"protectedCopyMatches"`
	Detail               string  `json:"detail"`
}

func fileSHA256(path string) string {
	f, err := os.Open(path)
	if err != nil {
		return ""
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return ""
	}
	return hex.EncodeToString(h.Sum(nil))
}

func intervalMinutes(hours float64) int {
	if hours <= 0 {
		return 0
	}
	m := int(math.Round(hours * 60))
	if m < 1 {
		m = 1
	}
	return m
}

func (a *AppService) GetSchedulerStatus() SchedulerStatus {
	return platformSchedulerStatus(a.configPath)
}

func (a *AppService) SetAutostart(enabled bool) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	return platformSetAutostart(enabled, exe)
}

func (a *AppService) SyncSchedule() error {
	cfg, err := a.loadConfig()
	if err != nil {
		return err
	}
	st := platformSchedulerStatus(a.configPath)
	if cfg.AutoIntervalHours <= 0 {
		if st.TaskInstalled {
			return runSchedulerElevated(schedulerRequest{Action: "remove", ConfigPath: a.configPath, UserName: currentUserName()}, a.configDir)
		}
		return nil
	}
	if !st.TaskInstalled || st.MarkerVersion != schedulerMarkerVersion || math.Abs(st.TaskIntervalHours-cfg.AutoIntervalHours) > 1e-9 {
		exe, err := os.Executable()
		if err != nil {
			return err
		}
		return runSchedulerElevated(schedulerRequest{
			Action: "install", SourceExe: exe, ConfigPath: a.configPath,
			UserName: currentUserName(), IntervalHours: cfg.AutoIntervalHours,
		}, a.configDir)
	}
	return nil
}

func (a *AppService) SyncProtectedCopy() error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	interval := 0.0
	if cfg, err := a.loadConfig(); err == nil {
		interval = cfg.AutoIntervalHours
	}
	return runSchedulerElevated(schedulerRequest{
		Action: "sync", SourceExe: exe, ConfigPath: a.configPath,
		UserName: currentUserName(), IntervalHours: interval,
	}, a.configDir)
}

func currentUserName() string {
	if u, err := user.Current(); err == nil {
		if u.Username != "" {
			return u.Username
		}
		if u.Name != "" {
			return u.Name
		}
	}
	name := os.Getenv("USERNAME")
	if name == "" {
		name = os.Getenv("USER")
	}
	if domain := os.Getenv("USERDOMAIN"); domain != "" && name != "" {
		return domain + `\` + name
	}
	return name
}

func validateSchedulerRequest(req schedulerRequest) error {
	switch req.Action {
	case "install":
		if req.IntervalHours <= 0 {
			return errors.New("scheduled interval must be > 0")
		}
		if _, err := os.Stat(req.SourceExe); err != nil {
			return err
		}
	case "sync":
		if _, err := os.Stat(req.SourceExe); err != nil {
			return err
		}
	case "remove":
	default:
		return errors.New("unknown scheduler action: " + req.Action)
	}
	if strings.TrimSpace(req.ConfigPath) == "" {
		return errors.New("config path must not be empty")
	}
	return nil
}
