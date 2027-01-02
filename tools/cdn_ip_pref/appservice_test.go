package main

import (
	"errors"
	"math/rand"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/elevate"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/hosts"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/netdirect"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/service"
)

func TestAppServiceConfigStateAndValidation(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "config.json")
	svc := NewAppService(cfgPath)
	st := svc.GetState()
	if st.ConfigPath != cfgPath {
		t.Fatal(st.ConfigPath)
	}
	if st.ConfigError == "" {
		t.Fatal("空域名的新样例配置应报 configError")
	}
	cfg := config.Default([]string{"a.example.com"})
	if err := svc.SaveConfig(cfg); err != nil {
		t.Fatal(err)
	}
	st = svc.GetState()
	if st.ConfigError != "" || len(st.Config.Domains) != 1 {
		t.Fatalf("%+v", st)
	}
	bad := cfg
	bad.Domains = nil
	if err := svc.SaveConfig(bad); err == nil {
		t.Fatal("空域名应当保存失败")
	}
	if _, err := os.Stat(filepath.Join(dir, "cdn-ip-pref.log")); err != nil && !strings.Contains(err.Error(), "no such") {
		t.Fatal(err)
	}
}

type appFakeProber struct{}

func (appFakeProber) Trace(ip string, port int, domain string) (netdirect.TraceResult, error) {
	return netdirect.TraceResult{OK: true, LatencyMs: 100, Colo: "HKG"}, nil
}
func (appFakeProber) Download(ip string, port int, domain string, bytesCount int) (int, int, time.Duration, error) {
	return 200, bytesCount, time.Second, nil
}
func (appFakeProber) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 404, TTFBMs: 90}, nil
}
func (appFakeProber) GetSmall(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 404}, nil
}
func (appFakeProber) DomainTrace(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 200, TTFBMs: 120, Body: []byte("colo=HKG\n")}, nil
}

func TestApplyElevatesOnlyHostsWrite(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "config.json")
	cfg := config.Default([]string{"a.example.com"})
	cfg.IPRanges = []string{"198.18.0.0/20"}
	cfg.MaxCandidates = 2
	cfg.Attempts = 1
	cfg.MaxWorkers = 2
	cfg.DownloadTest = false
	cfg.CandidatesPerDomain = 2
	if err := config.Save(cfg, cfgPath); err != nil {
		t.Fatal(err)
	}
	hostsPath := filepath.Join(dir, "hosts")
	if err := os.WriteFile(hostsPath, []byte("127.0.0.1 localhost\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	svc := NewAppService(cfgPath)
	svc.elevated = func() bool { return false }
	var got elevate.Action
	svc.elevate = func(action elevate.Action, payloadDir string) error {
		got = action
		return elevate.Execute(action)
	}
	svc.serviceFunc = func(c config.Config, configDir string) *service.Service {
		s := service.NewService(c, configDir)
		s.HostsPath = hostsPath
		s.BackupPath = filepath.Join(configDir, "hosts.backup")
		s.ProberFactory = func(*netdirect.Outbound) service.Prober { return appFakeProber{} }
		s.OutboundResolver = func(string, string) (netdirect.Outbound, error) {
			return netdirect.Outbound{Interface: "eth0", Index: 2}, nil
		}
		s.DNSResolver = func(string, []string) string { return "" }
		s.Rng = rand.New(rand.NewSource(1))
		return s
	}
	res, err := svc.Apply()
	if err != nil || !res.OK || res.DryRun || res.Entries["a.example.com"] == "" {
		t.Fatalf("结果=%+v 错误=%v", res, err)
	}
	if got.Mode != "apply" || got.Entries["a.example.com"] == "" {
		t.Fatalf("动作=%+v", got)
	}
	text, _ := os.ReadFile(hostsPath)
	if !strings.Contains(string(text), "a.example.com") {
		t.Fatalf("hosts 未写入：%s", text)
	}
	if _, ok, err := hosts.ReadManagedIP(string(text), "a.example.com"); err != nil || !ok {
		t.Fatal(ok, err)
	}
}

func TestRunConflictDoesNotMarkFailureAndDetectsBackground(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "config.json")
	if err := config.Save(config.Default([]string{"a.example.com"}), cfgPath); err != nil {
		t.Fatal(err)
	}
	svc := NewAppService(cfgPath)
	lock := filepath.Join(dir, ".cdn-ip-pref-run.lock")
	// Simulate another holder: a plain PID file is no longer a lock.
	if err := os.WriteFile(lock, []byte("999999 1700000000\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if svc.IsBackgroundRunning() {
		t.Fatal("stale PID content without an OS lock must not count as running")
	}
	release, err := acquireRunLock(dir)
	if err != nil {
		t.Fatalf("legacy stale lock file must not block: %v", err)
	}
	if _, err := svc.Apply(); !errors.Is(err, ErrRunInProgress) {
		t.Fatalf("expected ErrRunInProgress, got %v", err)
	}
	if err := svc.Rollback(); !errors.Is(err, ErrRunInProgress) {
		t.Fatalf("expected Rollback ErrRunInProgress, got %v", err)
	}
	st := svc.GetState()
	if st.LastError != "" || st.Result != nil {
		t.Fatalf("conflict must not pollute failure state: %+v", st)
	}
	release()
	if _, err := os.Stat(lock); err != nil {
		t.Fatalf("lock file should persist as sentinel: %v", err)
	}
	if svc.IsBackgroundRunning() {
		t.Fatal("released lock must not count as background running")
	}
}
