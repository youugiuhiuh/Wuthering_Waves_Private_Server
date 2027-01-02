package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/wailsapp/wails/v3/pkg/application"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/elevate"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/hosts"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/netdirect"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/service"
)

const appVersion = "0.1.0"

type State struct {
	Config        config.Config      `json:"config"`
	ConfigPath    string             `json:"configPath"`
	HostsPath     string             `json:"hostsPath"`
	BackupPath    string             `json:"backupPath"`
	Report        string             `json:"report"`
	Log           string             `json:"log"`
	ConfigError   string             `json:"configError"`
	Running       bool               `json:"running"`
	LastOK        bool               `json:"lastOk"`
	LastError     string             `json:"lastError"`
	Version       string             `json:"version"`
	Outbound      string             `json:"outbound"`
	OutboundError string             `json:"outboundError"`
	LastRunAt     string             `json:"lastRunAt"`
	HostsEntries  map[string]string  `json:"hostsEntries"`
	Progress      service.Progress   `json:"progress"`
	Result        *service.RunResult `json:"result"`
}

type AppService struct {
	mu          sync.Mutex
	running     bool
	configPath  string
	configDir   string
	report      string
	lastOK      bool
	lastError   string
	lastRunAt   string
	app         *application.App
	serviceFunc func(cfg config.Config, dir string) *service.Service
	progress    service.Progress
	result      *service.RunResult
	elevated    func() bool
	elevate     func(elevate.Action, string) error
}

func NewAppService(configPath string) *AppService {
	if configPath == "" {
		configPath = config.DefaultPath()
	}
	if env := os.Getenv("CDN_IP_PREF_CONFIG"); env != "" && configPath == config.DefaultPath() {
		configPath = env
	}
	dir := filepath.Dir(configPath)
	if _, err := os.Stat(configPath); errors.Is(err, os.ErrNotExist) {
		_ = os.MkdirAll(dir, 0o755)
		_ = config.Init(configPath)
	}
	svc := &AppService{
		configPath: configPath,
		configDir:  dir,
		progress:   service.Progress{Stage: "就绪", Percent: 0, Message: "等待运行"},
		elevated:   func() bool { return isElevated() },
		elevate:    func(a elevate.Action, dir string) error { return runHostAction(a, dir) },
		serviceFunc: func(cfg config.Config, dir string) *service.Service {
			return service.NewService(cfg, dir)
		},
	}
	svc.lastRunAt = lastRunFromLog(svc.logPath())
	return svc
}

func (a *AppService) logPath() string { return filepath.Join(a.configDir, "cdn-ip-pref.log") }

func (a *AppService) emitProgress(p service.Progress) {
	a.mu.Lock()
	a.progress = p
	app := a.app
	a.mu.Unlock()
	if app != nil {
		app.Event.Emit("cdn:progress", p)
	}
}

func (a *AppService) appendLog(text string) {
	if err := os.MkdirAll(a.configDir, 0o755); err != nil {
		return
	}
	f, err := os.OpenFile(a.logPath(), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	_, _ = fmt.Fprintf(f, "[%s] %s\n", time.Now().Format("2006-01-02 15:04:05"), text)
}

func tailFile(path string, maxBytes int) string {
	raw, err := os.ReadFile(path)
	if err != nil {
		return ""
	}
	if len(raw) > maxBytes {
		raw = raw[len(raw)-maxBytes:]
	}
	return string(raw)
}

func (a *AppService) loadConfig() (config.Config, error) {
	cfg, err := config.Load(a.configPath)
	if err != nil {
		return config.Config{}, err
	}
	return cfg, nil
}

func (a *AppService) GetState() State {
	a.mu.Lock()
	running := a.running
	report := a.report
	lastOK := a.lastOK
	lastError := a.lastError
	lastRunAt := a.lastRunAt
	progress := a.progress
	var lastResult *service.RunResult
	if a.result != nil {
		copyRes := *a.result
		lastResult = &copyRes
	}
	a.mu.Unlock()
	state := State{
		Progress:     progress,
		Result:       lastResult,
		ConfigPath:   a.configPath,
		HostsPath:    hosts.SystemHostsPath(),
		BackupPath:   filepath.Join(a.configDir, "hosts.backup"),
		Report:       report,
		Log:          tailFile(a.logPath(), 64*1024),
		Running:      running,
		LastOK:       lastOK,
		LastError:    lastError,
		Version:      appVersion,
		LastRunAt:    lastRunAt,
		HostsEntries: readManagedHosts(),
	}
	if fromLog := lastRunFromLog(a.logPath()); fromLog != "" {
		state.LastRunAt = fromLog
	}
	cfg, err := a.loadConfig()
	if err != nil {
		state.Config = config.Sample()
		state.ConfigError = err.Error()
	}
	if err == nil {
		state.Config = cfg
		if out, rerr := netdirect.ResolveOutbound(cfg.OutboundInterface, ""); rerr != nil {
			state.OutboundError = rerr.Error()
		} else {
			state.Outbound = fmt.Sprintf("%s (index %d)", out.Interface, out.Index)
		}
	}
	return state
}

func (a *AppService) SaveConfig(cfg config.Config) error {
	if err := cfg.Validate(); err != nil {
		return err
	}
	if err := config.Save(cfg, a.configPath); err != nil {
		return err
	}
	a.appendLog("config saved")
	return nil
}

func (a *AppService) run(dryRun bool) (service.RunResult, error) {
	a.mu.Lock()
	if a.running {
		a.mu.Unlock()
		return service.RunResult{}, ErrRunInProgress
	}
	a.running = true
	a.mu.Unlock()
	defer func() {
		a.mu.Lock()
		a.running = false
		a.mu.Unlock()
	}()
	release, err := acquireRunLock(a.configDir)
	if err != nil {
		if errors.Is(err, ErrRunInProgress) {
			return service.RunResult{}, ErrRunInProgress
		}
		res := service.RunResult{OK: false, Error: err.Error(), DryRun: dryRun}
		a.finish(res)
		return res, nil
	}
	defer release()
	cfg, err := a.loadConfig()
	if err != nil {
		res := service.RunResult{OK: false, Error: err.Error(), DryRun: dryRun}
		a.finish(res)
		return res, nil
	}
	a.emitProgress(service.Progress{Stage: "准备", Percent: 0, Message: "启动优选流程"})
	svc := a.serviceFunc(cfg, a.configDir)
	_ = svc
	svc.Progress = func(p service.Progress) {
		// During non-elevated Apply the first pass is a plan; suppress its 100% completion.
		if !dryRun && !a.elevated() && p.Stage == "完成" {
			return
		}
		a.emitProgress(p)
	}
	var res service.RunResult
	if !dryRun && !a.elevated() {
		// Compute plan as the normal user, then elevate only for the hosts write.
		res = svc.Run(true, false)
		if res.OK {
			a.emitProgress(service.Progress{Stage: "提权", Percent: 98, Message: "请求管理员权限写入 hosts"})
			protectedSet := map[string]bool{}
			for _, d := range cfg.Domains {
				protectedSet[d] = true
			}
			for k := range res.Entries {
				protectedSet[k] = true
			}
			protected := make([]string, 0, len(protectedSet))
			for k := range protectedSet {
				protected = append(protected, k)
			}
			action := elevate.Action{
				Mode:       "apply",
				Entries:    res.Entries,
				Protected:  protected,
				HostsPath:  svc.HostsPath,
				BackupPath: svc.BackupPath,
			}
			if err := a.elevate(action, a.configDir); err != nil {
				res.OK = false
				res.Error = err.Error()
				a.emitProgress(service.Progress{Stage: "失败", Percent: 100, Message: err.Error()})
			} else {
				res.DryRun = false
				a.emitProgress(service.Progress{Stage: "完成", Percent: 100, Message: fmt.Sprintf("已写入 %d 条 hosts 映射", len(res.Entries))})
			}
		}
	} else {
		res = svc.Run(dryRun, false)
	}
	report := svc.FormatReport(res)
	a.finish(res)
	a.report = report
	a.mu.Lock()
	copyRes := res
	a.result = &copyRes
	a.mu.Unlock()
	a.appendLog(report)
	a.mu.Lock()
	a.lastRunAt = time.Now().Format("2006-01-02 15:04:05")
	a.mu.Unlock()
	if a.app != nil {
		a.app.Event.Emit("cdn:report", map[string]any{"ok": res.OK, "report": report, "running": false, "result": res})
	}
	return res, nil
}

func (a *AppService) finish(res service.RunResult) service.RunResult {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.lastOK = res.OK
	if res.OK {
		a.lastError = ""
	} else {
		a.lastError = res.Error
	}
	return res
}

func (a *AppService) DryRun() (service.RunResult, error) {
	return a.run(true)
}

func (a *AppService) Apply() (service.RunResult, error) {
	return a.run(false)
}

func (a *AppService) Rollback() error {
	a.mu.Lock()
	if a.running {
		a.mu.Unlock()
		return ErrRunInProgress
	}
	a.running = true
	a.mu.Unlock()
	defer func() {
		a.mu.Lock()
		a.running = false
		a.mu.Unlock()
	}()
	release, err := acquireRunLock(a.configDir)
	if err != nil {
		if errors.Is(err, ErrRunInProgress) {
			return ErrRunInProgress
		}
		a.emitProgress(service.Progress{Stage: "失败", Percent: 100, Message: err.Error()})
		return err
	}
	defer release()
	a.emitProgress(service.Progress{Stage: "回滚", Percent: 50, Message: "请求管理员权限恢复 hosts"})
	action := elevate.Action{
		Mode:       "rollback",
		HostsPath:  hosts.SystemHostsPath(),
		BackupPath: filepath.Join(a.configDir, "hosts.backup"),
	}
	if err := a.elevate(action, a.configDir); err != nil {
		a.emitProgress(service.Progress{Stage: "失败", Percent: 100, Message: err.Error()})
		return err
	}
	msg := "hosts rolled back from backup"
	a.report = msg
	a.appendLog(msg)
	a.mu.Lock()
	a.lastOK = true
	a.lastError = ""
	a.lastRunAt = time.Now().Format("2006-01-02 15:04:05")
	a.result = nil
	a.mu.Unlock()
	a.emitProgress(service.Progress{Stage: "回滚", Percent: 100, Message: msg})
	if a.app != nil {
		a.app.Event.Emit("cdn:report", map[string]any{"ok": true, "report": msg, "running": false})
	}
	return nil
}

func (a *AppService) GetConfigPath() string { return a.configPath }

func (a *AppService) GetVersion() string { return appVersion }

// DefaultConfig returns the built-in defaults while keeping the configured domains.
func (a *AppService) DefaultConfig() config.Config {
	domains := []string{}
	if cfg, err := a.loadConfig(); err == nil {
		domains = cfg.Domains
	}
	return config.Default(domains)
}

func (a *AppService) Running() bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.running
}

// IsBackgroundRunning reports whether a scheduled/headless process holds the run lock.
func (a *AppService) IsBackgroundRunning() bool {
	return backgroundRunActive(a.configDir)
}

// RevealPath opens the containing folder with the given known app path selected.
func (a *AppService) RevealPath(target string) error {
	if strings.TrimSpace(target) == "" {
		return errors.New("路径不能为空")
	}
	allowed := map[string]bool{
		filepath.Clean(a.configPath):                               true,
		filepath.Clean(hosts.SystemHostsPath()):                    true,
		filepath.Clean(filepath.Join(a.configDir, "hosts.backup")): true,
		filepath.Clean(a.logPath()):                                true,
	}
	clean := filepath.Clean(target)
	if !allowed[clean] {
		return errors.New("路径不是可执行程序路径")
	}
	if _, err := os.Stat(clean); err != nil {
		return err
	}
	return revealInFileManager(clean)
}

func readManagedHosts() map[string]string {
	raw, err := os.ReadFile(hosts.SystemHostsPath())
	if err != nil {
		return map[string]string{}
	}
	text, _, err := hosts.DecodeHosts(raw)
	if err != nil {
		return map[string]string{}
	}
	entries, err := hosts.ReadManagedEntries(text)
	if err != nil {
		return map[string]string{}
	}
	return entries
}

func lastRunFromLog(path string) string {
	raw, err := os.ReadFile(path)
	if err != nil {
		return ""
	}
	lines := strings.Split(string(raw), "\n")
	for i := len(lines) - 1; i >= 0; i-- {
		line := strings.TrimSpace(lines[i])
		if len(line) < 12 || line[0] != '[' {
			continue
		}
		end := strings.IndexByte(line, ']')
		if end <= 1 {
			continue
		}
		msg := strings.TrimSpace(line[end+1:])
		if strings.Contains(msg, "cdn-ip-pref applied:") ||
			strings.Contains(msg, "cdn-ip-pref dry-run:") ||
			strings.HasPrefix(msg, "FAILED:") ||
			strings.Contains(msg, "hosts rolled back") {
			return line[1:end]
		}
	}
	return ""
}
