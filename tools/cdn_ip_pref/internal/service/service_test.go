package service

import (
	"math/rand"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/hosts"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/netdirect"
)

type fakeProber struct {
	traceLatency float64
	headStatus   map[string]int
	headTTFB     map[string]float64
	smallStatus  int
	smallBody    string
	calls        []string
	traceErr     error
}

func (f *fakeProber) Trace(ip string, port int, domain string) (netdirect.TraceResult, error) {
	f.calls = append(f.calls, "trace:"+ip)
	if f.traceErr != nil {
		return netdirect.TraceResult{}, f.traceErr
	}
	pt := f.traceLatency
	if pt == 0 {
		pt = 100
	}
	return netdirect.TraceResult{OK: true, LatencyMs: pt, Colo: "HKG"}, nil
}

func (f *fakeProber) Download(ip string, port int, bytesCount int) (int, int, time.Duration, error) {
	f.calls = append(f.calls, "download:"+ip)
	return 200, bytesCount, time.Second, nil
}

func (f *fakeProber) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	f.calls = append(f.calls, "head:"+ip)
	status := 200
	if f.headStatus != nil {
		if s, ok := f.headStatus[ip]; ok {
			status = s
		}
	}
	ttfb := 100.0
	if f.headTTFB != nil {
		if v, ok := f.headTTFB[ip]; ok {
			ttfb = v
		}
	}
	return netdirect.HttpResult{Status: status, TTFBMs: ttfb}, nil
}

func (f *fakeProber) DomainTrace(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 404}, nil
}

func (f *fakeProber) GetSmall(ip string, port int, domain string) (netdirect.HttpResult, error) {
	f.calls = append(f.calls, "small:"+ip)
	status := f.smallStatus
	if status == 0 {
		status = 403
	}
	return netdirect.HttpResult{Status: status, Body: []byte(f.smallBody)}, nil
}

func newTestService(t *testing.T, cfg config.Config, p Prober, hostsText string) *Service {
	t.Helper()
	dir := t.TempDir()
	hp := filepath.Join(dir, "hosts")
	if hostsText != "" {
		if err := os.WriteFile(hp, []byte(hostsText), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	svc := NewService(cfg, dir)
	svc.HostsPath = hp
	svc.BackupPath = filepath.Join(dir, "hosts.backup")
	svc.ProberFactory = func(*netdirect.Outbound) Prober { return p }
	svc.OutboundResolver = func(string, string) (netdirect.Outbound, error) {
		return netdirect.Outbound{Interface: "eth0", Index: 2}, nil
	}
	svc.DNSResolver = func(string, []string) string { return "" }
	svc.Rng = rand.New(rand.NewSource(1))
	if err := cfg.Validate(); err != nil {
		t.Fatal(err)
	}
	svc.Config = cfg
	return svc
}

func baseCfg() config.Config {
	c := config.Default([]string{"a.example.com"})
	c.IPRanges = []string{"198.18.0.0/20"}
	c.MaxCandidates = 3
	c.Attempts = 1
	c.MaxWorkers = 2
	c.ThroughputTop = 3
	c.CandidatesPerDomain = 3
	c.DownloadBytes = 1000
	c.FinalBytes = 1000
	c.FinalRounds = 1
	return c
}

func TestNormalFlowWritesHosts(t *testing.T) {
	cfg := baseCfg()
	p := &fakeProber{}
	svc := newTestService(t, cfg, p, "127.0.0.1 localhost\n")
	res := svc.Run(false, false)
	if !res.OK || res.Entries["a.example.com"] == "" {
		t.Fatalf("res=%+v", res)
	}
	if len(res.Decisions) != 1 || res.Decisions[0].Colo != "HKG" || res.Decisions[0].SpeedMBps <= 0 {
		t.Fatalf("decision meta missing: %+v", res.Decisions)
	}
	raw, _ := os.ReadFile(svc.HostsPath)
	if !strings.Contains(string(raw), "a.example.com") {
		t.Fatal(string(raw))
	}
}

func TestAllRestrictedReturnsDNS(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	p := &fakeProber{headStatus: map[string]int{}, smallBody: "Error 1034 Edge IP Restricted"}
	// mark all sampled candidates 403 via default? set big map impossible; make fake return 403 always
	p2 := &alwaysRestricted{fakeProber: p}
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	svc := newTestService(t, cfg, p2, old)
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "return_dns" || res.Entries["a.example.com"] != "" {
		t.Fatalf("res=%+v", res)
	}
}

type alwaysRestricted struct{ *fakeProber }

func (a *alwaysRestricted) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 403, TTFBMs: 50}, nil
}

func TestPartialRestrictedKeepsOld(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	cfg.CandidatesPerDomain = 2
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	p := &partialFake{fakeProber: &fakeProber{}, count: 0}
	svc := newTestService(t, cfg, p, old)
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "keep" || res.Entries["a.example.com"] != "203.0.113.9" {
		t.Fatalf("res=%+v", res)
	}
}

type partialFake struct {
	*fakeProber
	count int
}

func (p *partialFake) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	p.count++
	if p.count == 1 {
		return netdirect.HttpResult{Status: 403, TTFBMs: 50}, nil
	}
	return netdirect.HttpResult{Status: 500, TTFBMs: 50}, nil
}

func (p *partialFake) GetSmall(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 403, Body: []byte("Error 1034")}, nil
}

func Test429TwiceKeepsOld(t *testing.T) {
	cfg := baseCfg()
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	p := &always429{fakeProber: &fakeProber{}}
	svc := newTestService(t, cfg, p, old)
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "skip_429" || res.Entries["a.example.com"] != "203.0.113.9" {
		t.Fatalf("res=%+v", res)
	}
}

type always429 struct{ *fakeProber }

func (a *always429) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 429, TTFBMs: 50}, nil
}

func TestBindErrorFailClosed(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	p := &fakeProber{traceErr: &netdirect.DirectBindError{Msg: "bind failed"}}
	svc := newTestService(t, cfg, p, "127.0.0.1 localhost\n")
	before, _ := os.ReadFile(svc.HostsPath)
	res := svc.Run(false, false)
	if res.OK || !strings.Contains(res.Error, "bind failed") {
		t.Fatalf("res=%+v", res)
	}
	after, _ := os.ReadFile(svc.HostsPath)
	if string(before) != string(after) {
		t.Fatal("hosts changed")
	}
}

func TestDryRunAndBaselineThreshold(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	p := &fakeProber{headTTFB: map[string]float64{"203.0.113.9": 50}}
	svc := newTestService(t, cfg, p, old)
	before, _ := os.ReadFile(svc.HostsPath)
	res := svc.Run(true, false)
	if !res.OK || !res.DryRun || res.Decisions[0].Action != "keep" {
		t.Fatalf("res=%+v", res)
	}
	after, _ := os.ReadFile(svc.HostsPath)
	if string(before) != string(after) {
		t.Fatal("dry-run modified hosts")
	}
}

func TestWriteFailureAndRollback(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	p := &fakeProber{}
	svc := newTestService(t, cfg, p, "127.0.0.1 localhost\n")
	blocker := filepath.Join(t.TempDir(), "blocker")
	if err := os.WriteFile(blocker, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	svc.BackupPath = filepath.Join(blocker, "backup")
	res := svc.Run(false, false)
	if res.OK {
		t.Fatal("should fail backup")
	}
}

type traceOKHead404 struct{ *fakeProber }

func (t *traceOKHead404) DomainTrace(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 200, TTFBMs: 120, Body: []byte("colo=HKG\n")}, nil
}

func (t *traceOKHead404) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	return netdirect.HttpResult{Status: 404, TTFBMs: 90}, nil
}

func TestXHTTPDomainValidatedByTraceEvenIfRoot404(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	svc := newTestService(t, cfg, &traceOKHead404{fakeProber: &fakeProber{}}, "127.0.0.1 localhost\n")
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "switch" || res.Entries["a.example.com"] == "" {
		t.Fatalf("res=%+v", res)
	}
}

// recheckProber 让候选首次测量达标（100ms），复核测量不达标（190ms）。
type recheckProber struct {
	*fakeProber
	candCalls map[string]int
}

func (r *recheckProber) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	if ip == "203.0.113.9" {
		return netdirect.HttpResult{Status: 200, TTFBMs: 200}, nil
	}
	if r.candCalls == nil {
		r.candCalls = map[string]int{}
	}
	r.candCalls[ip]++
	if r.candCalls[ip] > 1 {
		return netdirect.HttpResult{Status: 200, TTFBMs: 190}, nil
	}
	return netdirect.HttpResult{Status: 200, TTFBMs: 100}, nil
}

func TestRecheckMissKeepsBaselineWithRecheckNumbers(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	svc := newTestService(t, cfg, &recheckProber{fakeProber: &fakeProber{}}, old)
	res := svc.Run(false, false)
	if !res.OK {
		t.Fatalf("res=%+v", res)
	}
	d := res.Decisions[0]
	if d.Action != "keep" || d.Note != "recheck did not beat threshold" {
		t.Fatalf("decision=%+v", d)
	}
	if d.BaselineMs == nil || *d.BaselineMs != 200 || d.CandidateMs != 190 {
		t.Fatalf("want recheck numbers base 200 cand 190, got %+v", d)
	}
}
