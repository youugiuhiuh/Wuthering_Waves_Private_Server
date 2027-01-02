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
	selector "github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/select"
)

type fakeProber struct {
	traceLatency    float64
	headStatus      map[string]int
	headTTFB        map[string]float64
	smallStatus     int
	smallBody       string
	calls           []string
	traceErr        error
	downloadElapsed map[string]time.Duration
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

func (f *fakeProber) Download(ip string, port int, domain string, bytesCount int) (int, int, time.Duration, error) {
	f.calls = append(f.calls, "download:"+ip)
	elapsed := time.Second
	if f.downloadElapsed != nil {
		if v, ok := f.downloadElapsed[ip]; ok {
			elapsed = v
		}
	}
	return 200, bytesCount, elapsed, nil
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
		t.Fatalf("结果=%+v", res)
	}
	if len(res.Decisions) != 1 || res.Decisions[0].Colo != "HKG" || res.Decisions[0].SpeedMBps <= 0 {
		t.Fatalf("决策缺少 meta：%+v", res.Decisions)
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
	// 无法靠默认值给所有抽样候选打 403（IP 未知），改用始终返回 403 的 prober
	p2 := &alwaysRestricted{fakeProber: p}
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	svc := newTestService(t, cfg, p2, old)
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "return_dns" || res.Entries["a.example.com"] != "" {
		t.Fatalf("结果=%+v", res)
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
		t.Fatalf("结果=%+v", res)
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
		t.Fatalf("结果=%+v", res)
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
		t.Fatalf("结果=%+v", res)
	}
	after, _ := os.ReadFile(svc.HostsPath)
	if string(before) != string(after) {
		t.Fatal("hosts 被改动")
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
		t.Fatalf("结果=%+v", res)
	}
	after, _ := os.ReadFile(svc.HostsPath)
	if string(before) != string(after) {
		t.Fatal("仅测速模式改动了 hosts")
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
		t.Fatal("备份失败时应返回失败")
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
		t.Fatalf("结果=%+v", res)
	}
}

// domainBaselineProber 让 DNS 基线（baselineIP）按域名返回不同 TTFB/429，
// 其余候选 IP 返回 100ms。
type domainBaselineProber struct {
	*fakeProber
	baselineIP   string
	baselineTTFB map[string]float64
	baseline429  map[string]bool
}

func (p *domainBaselineProber) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	if ip == p.baselineIP {
		if p.baseline429[domain] {
			return netdirect.HttpResult{Status: 429, TTFBMs: 50}, nil
		}
		ms := 50.0
		if v, ok := p.baselineTTFB[domain]; ok {
			ms = v
		}
		return netdirect.HttpResult{Status: 200, TTFBMs: ms}, nil
	}
	return netdirect.HttpResult{Status: 200, TTFBMs: 100}, nil
}

const clearedHosts = "# Copyright (c) 1993-2009 Microsoft Corp.\n#\n" +
	"# localhost name resolution is handled within DNS itself.\n" +
	"#\t127.0.0.1       localhost\n" +
	"#\t::1             localhost\n"

func TestMissingHostsMappingRestoresAllDomainsRegardlessOfThreshold(t *testing.T) {
	cfg := baseCfg()
	cfg.Domains = []string{"a.example.com", "b.example.com"}
	cfg.DownloadTest = false
	p := &domainBaselineProber{
		fakeProber:   &fakeProber{},
		baselineIP:   "203.0.113.9",
		baselineTTFB: map[string]float64{"a.example.com": 200, "b.example.com": 50},
	}
	svc := newTestService(t, cfg, p, clearedHosts)
	svc.DNSResolver = func(string, []string) string { return "203.0.113.9" }
	res := svc.Run(false, false)
	if !res.OK {
		t.Fatalf("结果=%+v", res)
	}
	for _, d := range cfg.Domains {
		if res.Entries[d] == "" {
			t.Fatalf("hosts 缺失映射 %s 应写入最佳候选，实际结果=%+v", d, res)
		}
	}
	raw, _ := os.ReadFile(svc.HostsPath)
	text := string(raw)
	for _, d := range cfg.Domains {
		if !strings.Contains(text, d) {
			t.Fatalf("hosts 缺少 %s：\n%s", d, text)
		}
	}
	if !strings.Contains(text, hosts.BeginMark) || !strings.Contains(text, hosts.EndMark) {
		t.Fatalf("hosts 受管区块缺失：\n%s", text)
	}
}

func TestMissingHostsMappingBaseline429WritesCandidate(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	p := &domainBaselineProber{
		fakeProber:  &fakeProber{},
		baselineIP:  "203.0.113.9",
		baseline429: map[string]bool{"a.example.com": true},
	}
	svc := newTestService(t, cfg, p, clearedHosts)
	svc.DNSResolver = func(string, []string) string { return "203.0.113.9" }
	res := svc.Run(false, false)
	if !res.OK || res.Entries["a.example.com"] == "" {
		t.Fatalf("无旧映射且基线 429 时应写入最佳候选，结果=%+v", res)
	}
	if res.Decisions[0].Action != "switch" {
		t.Fatalf("决策应为 switch：%+v", res.Decisions[0])
	}
}

func TestExistingMappingBelowThresholdKeepsOld(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = false
	p := &domainBaselineProber{
		fakeProber:   &fakeProber{},
		baselineIP:   "203.0.113.9",
		baselineTTFB: map[string]float64{"a.example.com": 50},
	}
	old := hosts.ReplaceBlock("127.0.0.1 localhost\n", map[string]string{"a.example.com": "203.0.113.9"}, "")
	svc := newTestService(t, cfg, p, old)
	res := svc.Run(false, false)
	if !res.OK || res.Decisions[0].Action != "keep" || res.Entries["a.example.com"] != "203.0.113.9" {
		t.Fatalf("已有映射且未达阈值时应保留旧映射，结果=%+v", res)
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
		t.Fatalf("结果=%+v", res)
	}
	d := res.Decisions[0]
	if d.Action != "keep" || d.Note != "recheck did not beat threshold" {
		t.Fatalf("决策=%+v", d)
	}
	if d.BaselineMs == nil || *d.BaselineMs != 200 || d.CandidateMs != 190 {
		t.Fatalf("复核数字应为 基线 200 候选 190，实际 %+v", d)
	}
}

// 候选圈定必须按目标域名的 TTFB 走：实测 TTFB 差异（700ms~10s）远大于吞吐差异（18%）。
func TestRankPrefersLowerTTFBOverSpeed(t *testing.T) {
	cfg := baseCfg()
	cfg.DownloadTest = true
	p := &fakeProber{downloadElapsed: map[string]time.Duration{
		"198.18.0.1": 2 * time.Second,
		"198.18.0.2": 500 * time.Millisecond,
	}}
	svc := newTestService(t, cfg, p, "127.0.0.1 localhost\n")
	ranked, speeds, err := svc.rankCandidates(p, []selector.Candidate{
		{IP: "198.18.0.1", LatencyMs: 100, Colo: "HKG"},
		{IP: "198.18.0.2", LatencyMs: 400, Colo: "SJC"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(ranked) != 2 || ranked[0].IP != "198.18.0.1" {
		t.Fatalf("应按 TTFB 排序，得到 %+v", ranked)
	}
	if !(speeds[0] < speeds[1]) {
		t.Fatalf("速度数组必须仍与 IP 对齐（慢下载的排前面）: %v", speeds)
	}
}
