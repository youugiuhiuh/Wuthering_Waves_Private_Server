package service

import (
	"errors"
	"fmt"
	"math/rand"
	"net"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/hosts"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/netdirect"
	selector "github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/select"
)

type Decision struct {
	Domain      string   `json:"domain"`
	Action      string   `json:"action"`
	CandidateIP *string  `json:"candidate_ip"`
	BaselineIP  string   `json:"baseline_ip"`
	BaselineMs  *float64 `json:"baseline_ms"`
	CandidateMs float64  `json:"candidate_ms"`
	Colo        string   `json:"colo"`
	SpeedMBps   float64  `json:"speed_mbps"`
	Note        string   `json:"note"`
}

type RunResult struct {
	OK         bool              `json:"ok"`
	DryRun     bool              `json:"dry_run"`
	Decisions  []Decision        `json:"decisions"`
	Entries    map[string]string `json:"entries"`
	Error      string            `json:"error"`
	StartedAt  string            `json:"started_at"`
	DurationMs float64           `json:"duration_ms"`
}

type Prober interface {
	Trace(ip string, port int, domain string) (netdirect.TraceResult, error)
	Download(ip string, port int, domain string, bytesCount int) (status int, received int, elapsed time.Duration, err error)
	Head(ip string, port int, domain string) (netdirect.HttpResult, error)
	GetSmall(ip string, port int, domain string) (netdirect.HttpResult, error)
	DomainTrace(ip string, port int, domain string) (netdirect.HttpResult, error)
}

type DirectProber struct {
	Outbound *netdirect.Outbound
	Timeout  time.Duration
}

func (p *DirectProber) Trace(ip string, port int, domain string) (netdirect.TraceResult, error) {
	tr := timeoutOr(p.Timeout, 6*time.Second)
	return netdirect.TraceProbe(ip, port, domain, p.Outbound, tr)
}

func (p *DirectProber) Download(ip string, port int, domain string, bytesCount int) (int, int, time.Duration, error) {
	t0 := time.Now()
	timeout := timeoutOr(p.Timeout, 15*time.Second)
	status, received, err := netdirect.DownloadProbe(ip, port, domain, p.Outbound, bytesCount, timeout)
	return status, received, maxDuration(time.Since(t0), time.Microsecond), err
}

func (p *DirectProber) Head(ip string, port int, domain string) (netdirect.HttpResult, error) {
	timeout := timeoutOr(p.Timeout, 8*time.Second)
	return netdirect.HTTPTLS(ip, port, domain, domain, "HEAD", "/", p.Outbound, timeout, nil, 0)
}

func (p *DirectProber) GetSmall(ip string, port int, domain string) (netdirect.HttpResult, error) {
	timeout := timeoutOr(p.Timeout, 8*time.Second)
	return netdirect.HTTPTLS(ip, port, domain, domain, "GET", "/", p.Outbound, timeout, map[string]string{"Range": "bytes=0-16383"}, 16384)
}

func (p *DirectProber) DomainTrace(ip string, port int, domain string) (netdirect.HttpResult, error) {
	timeout := timeoutOr(p.Timeout, 8*time.Second)
	return netdirect.HTTPTLS(ip, port, domain, domain, "GET", "/cdn-cgi/trace", p.Outbound, timeout, nil, 4096)
}

func timeoutOr(t, d time.Duration) time.Duration {
	if t <= 0 {
		return d
	}
	return t
}

func maxDuration(a, b time.Duration) time.Duration {
	if a < b {
		return b
	}
	return a
}

type Progress struct {
	Stage   string  `json:"stage"`
	Current int     `json:"current"`
	Total   int     `json:"total"`
	Percent float64 `json:"percent"`
	Message string  `json:"message"`
}

type Service struct {
	Config           config.Config
	ConfigDir        string
	HostsPath        string
	BackupPath       string
	ProberFactory    func(*netdirect.Outbound) Prober
	OutboundResolver func(string, string) (netdirect.Outbound, error)
	DNSResolver      func(string, []string) string
	Rng              *rand.Rand
	Progress         func(Progress)
}

func (s *Service) reportProgress(stage string, current, total int, percent float64, message string) {
	if s.Progress != nil {
		s.Progress(Progress{Stage: stage, Current: current, Total: total, Percent: percent, Message: message})
	}
}

func NewService(cfg config.Config, configDir string) *Service {
	return &Service{
		Config:           cfg,
		ConfigDir:        configDir,
		HostsPath:        hosts.SystemHostsPath(),
		BackupPath:       filepath.Join(configDir, "hosts.backup"),
		OutboundResolver: netdirect.ResolveOutbound,
		DNSResolver:      SystemDNSIP,
		Rng:              rand.New(rand.NewSource(time.Now().UnixNano())),
		ProberFactory: func(out *netdirect.Outbound) Prober {
			return &DirectProber{Outbound: out}
		},
	}
}

func SystemDNSIP(domain string, ranges []string) string {
	ips, err := net.LookupIP(domain)
	if err != nil {
		return ""
	}
	var nets []*net.IPNet
	for _, r := range ranges {
		_, n, err := net.ParseCIDR(r)
		if err == nil {
			nets = append(nets, n)
		}
	}
	for _, ip := range ips {
		v4 := ip.To4()
		if v4 == nil {
			continue
		}
		for _, n := range nets {
			if n.Contains(v4) {
				return v4.String()
			}
		}
	}
	return ""
}

func (s *Service) readExisting() (string, string, map[string]string, error) {
	raw, err := os.ReadFile(s.HostsPath)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return "", "", nil, err
	}
	if len(raw) == 0 {
		return "", "\n", map[string]string{}, nil
	}
	text, nl, err := hosts.DecodeHosts(raw)
	if err != nil {
		return "", "", nil, err
	}
	existing, err := hosts.ValidateExisting(text, s.Config.Domains)
	if err != nil {
		return "", "", nil, err
	}
	return text, nl, existing, nil
}

func isDirectBind(err error) bool {
	var dbe *netdirect.DirectBindError
	return errors.As(err, &dbe)
}

func (s *Service) probeOne(p Prober, ip string) (selector.Candidate, bool, error) {
	var latencies []float64
	colo := ""
	for i := 0; i < s.Config.Attempts; i++ {
		probeDomain := s.probeDomain()
		res, err := p.Trace(ip, s.Config.Port, probeDomain)
		if err != nil {
			if isDirectBind(err) {
				return selector.Candidate{}, false, err
			}
			continue
		}
		if res.OK {
			latencies = append(latencies, res.LatencyMs)
			if res.Colo != "" {
				colo = res.Colo
			}
		}
	}
	if len(latencies) == 0 {
		return selector.Candidate{}, false, nil
	}
	avg := 0.0
	for _, v := range latencies {
		avg += v
	}
	avg /= float64(len(latencies))
	loss := float64(s.Config.Attempts-len(latencies)) / float64(s.Config.Attempts)
	return selector.Candidate{IP: ip, LatencyMs: avg, Loss: loss, Colo: colo}, true, nil
}

// probeDomain is what /cdn-cgi/trace is measured against: the first configured
// domain. It must be the site the user actually visits — the same IP can be
// 0.7s for one orange-cloud domain and 10s for another. Config.ProbeDomain is
// deprecated and ignored (kept only so old config.json files still decode).
func (s *Service) probeDomain() string {
	if len(s.Config.Domains) > 0 {
		return s.Config.Domains[0]
	}
	return "speed.cloudflare.com"
}

// downloadDomain keeps the /__down throughput probe on a domain that actually
// serves that path; business domains usually 404 there.
func (s *Service) downloadDomain() string {
	if s.Config.DownloadDomain != "" {
		return s.Config.DownloadDomain
	}
	return "speed.cloudflare.com"
}

func (s *Service) downloadResult(p Prober, ip string, bytesCount int) (selector.SpeedResult, error) {
	status, received, elapsed, err := p.Download(ip, s.Config.Port, s.downloadDomain(), bytesCount)
	if err != nil {
		if isDirectBind(err) {
			return selector.SpeedResult{}, err
		}
		return selector.SpeedResult{IP: ip, Valid: false}, nil
	}
	valid := selector.IsValidDownload(status, received, bytesCount, 0.95)
	speed := 0.0
	if valid && elapsed > 0 {
		speed = float64(received) / 1_000_000.0 / elapsed.Seconds()
	}
	return selector.SpeedResult{IP: ip, SpeedMBps: speed, Valid: valid && speed > 0}, nil
}

func (s *Service) rankCandidates(p Prober, candidates []selector.Candidate) ([]selector.Candidate, []float64, error) {
	if !s.Config.DownloadTest {
		sorted := append([]selector.Candidate(nil), candidates...)
		sort.SliceStable(sorted, func(i, j int) bool {
			if sorted[i].LatencyMs != sorted[j].LatencyMs {
				return sorted[i].LatencyMs < sorted[j].LatencyMs
			}
			return sorted[i].IP < sorted[j].IP
		})
		speeds := make([]float64, len(sorted))
		s.reportProgress("吞吐", 0, 0, 70, "已关闭吞吐测速，按延迟排序")
		return sorted, speeds, nil
	}
	shortlist := selector.StratifiedByColo(candidates, s.Config.ThroughputTop)
	if len(shortlist) == 0 {
		return nil, nil, fmt.Errorf("没有可用于吞吐测速的候选")
	}
	s.reportProgress("吞吐", 0, len(shortlist), 60, fmt.Sprintf("吞吐初测 %d 个候选", len(shortlist)))
	type initialItem struct {
		cand  selector.Candidate
		speed selector.SpeedResult
		err   error
	}
	workers := 8
	if len(shortlist) < workers {
		workers = len(shortlist)
	}
	sem := make(chan struct{}, workers)
	var wg sync.WaitGroup
	results := make([]initialItem, len(shortlist))
	var initialDone atomic.Int64
	for i, c := range shortlist {
		wg.Add(1)
		go func(idx int, cand selector.Candidate) {
			defer wg.Done()
			sem <- struct{}{}
			defer func() { <-sem }()
			sr, err := s.downloadResult(p, cand.IP, s.Config.DownloadBytes)
			results[idx] = initialItem{cand: cand, speed: sr, err: err}
			done := int(initialDone.Add(1))
			s.reportProgress("吞吐", done, len(shortlist), 60+float64(done)/float64(len(shortlist))*15, fmt.Sprintf("吞吐初测 %d/%d", done, len(shortlist)))
		}(i, c)
	}
	wg.Wait()
	var valid []initialItem
	for _, r := range results {
		if r.err != nil && isDirectBind(r.err) {
			return nil, nil, r.err
		}
		if r.err == nil && r.speed.Valid {
			valid = append(valid, r)
		}
	}
	if len(valid) == 0 {
		return nil, nil, fmt.Errorf("所有候选的吞吐测速都失败了")
	}
	sort.SliceStable(valid, func(i, j int) bool {
		if valid[i].speed.SpeedMBps != valid[j].speed.SpeedMBps {
			return valid[i].speed.SpeedMBps > valid[j].speed.SpeedMBps
		}
		return valid[i].cand.LatencyMs < valid[j].cand.LatencyMs
	})
	finalCount := maxInt(6, s.Config.CandidatesPerDomain)
	if len(valid) < finalCount {
		finalCount = len(valid)
	}
	type rankedItem struct {
		cand  selector.Candidate
		speed float64
	}
	var ranked []rankedItem
	for fi, item := range valid[:finalCount] {
		var samples []selector.SpeedResult
		for r := 0; r < s.Config.FinalRounds; r++ {
			s.reportProgress("吞吐", fi*s.Config.FinalRounds+r+1, finalCount*s.Config.FinalRounds, 75+float64(fi*s.Config.FinalRounds+r)/float64(finalCount*s.Config.FinalRounds)*10, fmt.Sprintf("吞吐决赛 %d/%d 轮 %d", fi+1, finalCount, r+1))
			sr, err := s.downloadResult(p, item.cand.IP, s.Config.FinalBytes)
			if err != nil && isDirectBind(err) {
				return nil, nil, err
			}
			if err != nil {
				sr = selector.SpeedResult{}
			}
			samples = append(samples, sr)
		}
		med := selector.MedianMbps(samples)
		if med > 0 {
			ranked = append(ranked, rankedItem{cand: item.cand, speed: med})
		}
	}
	if len(ranked) == 0 {
		return nil, nil, fmt.Errorf("所有候选的吞吐决赛都失败了")
	}
	sort.SliceStable(ranked, func(i, j int) bool {
		if ranked[i].cand.LatencyMs != ranked[j].cand.LatencyMs {
			return ranked[i].cand.LatencyMs < ranked[j].cand.LatencyMs
		}
		if ranked[i].speed != ranked[j].speed {
			return ranked[i].speed > ranked[j].speed
		}
		return ranked[i].cand.IP < ranked[j].cand.IP
	})
	out := make([]selector.Candidate, len(ranked))
	speeds := make([]float64, len(ranked))
	for i, r := range ranked {
		out[i] = r.cand
		speeds[i] = r.speed
	}
	return out, speeds, nil
}

func (s *Service) verify(p Prober, ip, domain string) (ok bool, ttfb float64, blockCode string, status int, err error) {
	// Primary validation for orange-cloud/XHTTP domains: /cdn-cgi/trace works even
	// when the origin root returns 404 (unlike HEAD /).
	if tr, terr := p.DomainTrace(ip, s.Config.Port, domain); terr != nil {
		if isDirectBind(terr) {
			return false, 0, "", 0, terr
		}
	} else {
		if tr.Status == 429 {
			return false, tr.TTFBMs, "", 429, nil
		}
		body := string(tr.Body)
		if code := selector.DetectBlockStatus(body); code != "" {
			return false, tr.TTFBMs, code, tr.Status, nil
		}
		if tr.Status == 200 && strings.Contains(body, "colo=") {
			return true, tr.TTFBMs, "", 200, nil
		}
	}
	head, err := p.Head(ip, s.Config.Port, domain)
	if err != nil {
		if isDirectBind(err) {
			return false, 0, "", 0, err
		}
		return false, 0, "", 0, nil
	}
	if head.Status == 429 {
		return false, head.TTFBMs, "", 429, nil
	}
	if head.Status == 403 || head.Status == 503 {
		small, serr := p.GetSmall(ip, s.Config.Port, domain)
		if serr != nil {
			if isDirectBind(serr) {
				return false, 0, "", 0, serr
			}
		} else {
			if small.Status == 200 || small.Status == 403 || small.Status == 503 {
				if code := selector.DetectBlockStatus(string(small.Body)); code != "" {
					return false, head.TTFBMs, code, head.Status, nil
				}
			}
			if head.Status == 503 {
				return false, head.TTFBMs, "", 503, nil
			}
		}
		if head.Status == 503 {
			return false, head.TTFBMs, "", 503, nil
		}
	}
	if selector.HeadStatusAcceptable(head.Status) {
		return true, head.TTFBMs, "", head.Status, nil
	}
	return false, head.TTFBMs, "", head.Status, nil
}

func (s *Service) decideDomain(p Prober, domain string, ranked []selector.Candidate, speeds []float64, oldIP string) (Decision, bool, *string, error) {
	n := s.Config.CandidatesPerDomain
	if n > len(ranked) {
		n = len(ranked)
	}
	top := ranked[:n]
	type candMeta struct {
		colo  string
		speed float64
	}
	meta := make(map[string]candMeta, len(ranked))
	for i, c := range ranked {
		m := candMeta{colo: c.Colo}
		if i < len(speeds) {
			m.speed = speeds[i]
		}
		meta[c.IP] = m
	}
	withMeta := func(d Decision, ip string) Decision {
		if ip != "" {
			if m, ok := meta[ip]; ok {
				d.Colo = m.colo
				d.SpeedMBps = m.speed
			}
		}
		return d
	}
	type usableItem struct {
		cand  selector.Candidate
		ms    float64
		speed float64
	}
	var usable []usableItem
	restrictedCount := 0
	var blockCodes []string
	consecutive429 := 0
	for _, cand := range top {
		ok, ttfb, code, status, err := s.verify(p, cand.IP, domain)
		if err != nil {
			return Decision{}, false, nil, err
		}
		if status == 429 {
			consecutive429++
			if consecutive429 >= 2 {
				return Decision{Domain: domain, Action: "skip_429", BaselineIP: oldIP, Note: "site rate limited (429 x2)"}, false, nil, nil
			}
			continue
		}
		consecutive429 = 0
		if code != "" {
			restrictedCount++
			blockCodes = append(blockCodes, code)
			continue
		}
		if ok {
			usable = append(usable, usableItem{cand: cand, ms: ttfb, speed: meta[cand.IP].speed})
		}
	}
	if len(usable) == 0 {
		if len(top) > 0 && restrictedCount == len(top) {
			code := selector.DetectBlockStatus(strings.Join(blockCodes, " "))
			if code == "" && len(blockCodes) > 0 {
				code = blockCodes[0]
			}
			return Decision{Domain: domain, Action: "return_dns", BaselineIP: oldIP, Note: fmt.Sprintf("edge IP restricted (%s)", code)}, true, nil, nil
		}
		return Decision{Domain: domain, Action: "keep", BaselineIP: oldIP, Note: "no usable candidate"}, false, nil, nil
	}
	sort.SliceStable(usable, func(i, j int) bool {
		if usable[i].ms != usable[j].ms {
			return usable[i].ms < usable[j].ms
		}
		if usable[i].speed != usable[j].speed {
			return usable[i].speed > usable[j].speed
		}
		return usable[i].cand.IP < usable[j].cand.IP
	})
	best := usable[0]
	bestMs := best.ms

	var baselineIP string
	var baselineMs *float64
	baselineRateLimited := false
	if oldIP != "" {
		baselineIP = oldIP
		ok, ttfb, code, status, err := s.verify(p, baselineIP, domain)
		if err != nil {
			return Decision{}, false, nil, err
		}
		if ok {
			v := ttfb
			baselineMs = &v
		} else if code == "" && status == 429 {
			baselineRateLimited = true
		}
	} else {
		if dnsIP := s.DNSResolver(domain, s.Config.IPRanges); dnsIP != "" {
			baselineIP = dnsIP
			ok, ttfb, _, status, err := s.verify(p, dnsIP, domain)
			if err != nil {
				return Decision{}, false, nil, err
			}
			if ok {
				v := ttfb
				baselineMs = &v
			} else if status == 429 {
				baselineRateLimited = true
			}
		}
	}
	if oldIP != "" && best.cand.IP == oldIP {
		ipCopy := best.cand.IP
		return withMeta(Decision{Domain: domain, Action: "keep", CandidateIP: &ipCopy, BaselineIP: oldIP, BaselineMs: baselineMs, CandidateMs: bestMs, Note: "already best"}, ipCopy), false, nil, nil
	}
	if oldIP == "" {
		// 受管区块中没有该域名的映射（hosts 被清空、首次运行或条目缺失）时，
		// 切换阈值只用于比较已有映射；这里直接写入当前最佳候选，避免“只写入触发阈值的域名，
		// 其余已丢失域名继续空缺”。DNS 基线仍记录在决策里供展示。
		ipCopy := best.cand.IP
		return withMeta(Decision{Domain: domain, Action: "switch", CandidateIP: &ipCopy, BaselineIP: baselineIP, BaselineMs: baselineMs, CandidateMs: bestMs, Note: "hosts mapping missing; write best candidate"}, ipCopy), true, &ipCopy, nil
	}
	if baselineRateLimited {
		ipCopy := best.cand.IP
		return withMeta(Decision{Domain: domain, Action: "keep", CandidateIP: &ipCopy, BaselineIP: baselineIP, BaselineMs: baselineMs, CandidateMs: bestMs, Note: "baseline 429; keep old"}, ipCopy), false, nil, nil
	}
	switchNow := selector.ShouldSwitch(baselineMs, bestMs, s.Config.MinImprovementPct, s.Config.MinImprovementMs)
	note := "baseline not beaten by threshold"
	if switchNow && baselineMs != nil && baselineIP != "" {
		candOK, candTTFB, candCode, candStatus, err := s.verify(p, best.cand.IP, domain)
		if err != nil {
			return Decision{}, false, nil, err
		}
		baseOK, baseTTFB, _, baseStatus, err := s.verify(p, baselineIP, domain)
		if err != nil {
			return Decision{}, false, nil, err
		}
		if !candOK || candCode != "" || candStatus == 429 || baseStatus == 429 {
			// 复核测量无效，保留复核前的数字
			switchNow = false
			note = "recheck measurement invalid"
		} else if baseOK {
			bestMs = candTTFB
			v := baseTTFB
			baselineMs = &v
			if !selector.ShouldSwitch(baselineMs, bestMs, s.Config.MinImprovementPct, s.Config.MinImprovementMs) {
				switchNow = false
				note = "recheck did not beat threshold"
			}
		}
	}
	ipCopy := best.cand.IP
	if switchNow {
		return withMeta(Decision{Domain: domain, Action: "switch", CandidateIP: &ipCopy, BaselineIP: baselineIP, BaselineMs: baselineMs, CandidateMs: bestMs}, ipCopy), true, &ipCopy, nil
	}
	return withMeta(Decision{Domain: domain, Action: "keep", CandidateIP: &ipCopy, BaselineIP: baselineIP, BaselineMs: baselineMs, CandidateMs: bestMs, Note: note}, ipCopy), false, nil, nil
}

func (s *Service) Run(dryRun bool, plan bool) (result RunResult) {
	started := time.Now()
	result = RunResult{Entries: map[string]string{}, StartedAt: started.UTC().Format(time.RFC3339), DryRun: dryRun || plan}
	noWrite := dryRun || plan
	s.reportProgress("准备", 0, 0, 1, "读取 hosts 与配置")
	fail := func(err error) RunResult {
		result.OK = false
		result.Error = err.Error()
		result.DurationMs = float64(time.Since(started).Microseconds()) / 1000.0
		s.reportProgress("失败", 0, 0, 100, err.Error())
		return result
	}
	_, _, existing, err := s.readExisting()
	if err != nil {
		return fail(err)
	}
	var outbound *netdirect.Outbound
	if s.Config.RequireDirect {
		out, err := s.OutboundResolver(s.Config.OutboundInterface, "")
		if err != nil {
			return fail(err)
		}
		outbound = &out
	} else {
		if out, err := s.OutboundResolver(s.Config.OutboundInterface, ""); err == nil {
			outbound = &out
		}
	}
	var prober Prober
	if s.ProberFactory != nil {
		prober = s.ProberFactory(outbound)
	} else {
		prober = &DirectProber{Outbound: outbound}
	}
	if s.Rng == nil {
		s.Rng = rand.New(rand.NewSource(time.Now().UnixNano()))
	}
	sampled, err := selector.SampleCandidates(s.Config.IPRanges, s.Config.MaxCandidates, s.Rng)
	if err != nil {
		return fail(err)
	}
	s.reportProgress("采样", 0, len(sampled), 5, fmt.Sprintf("抽取 %d 个候选 IP", len(sampled)))
	type probeOut struct {
		cand selector.Candidate
		ok   bool
		err  error
	}
	probeResults := make([]probeOut, len(sampled))
	jobs := make(chan int, len(sampled))
	for i := range sampled {
		jobs <- i
	}
	close(jobs)
	workers := s.Config.MaxWorkers
	if workers > len(sampled) {
		workers = len(sampled)
	}
	if workers < 1 {
		workers = 1
	}
	var wg sync.WaitGroup
	var firstBindErr error
	var bindMu sync.Mutex
	var probeDone atomic.Int64
	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for idx := range jobs {
				cand, ok, err := s.probeOne(prober, sampled[idx])
				probeResults[idx] = probeOut{cand: cand, ok: ok, err: err}
				done := int(probeDone.Add(1))
				s.reportProgress("探测", done, len(sampled), 10+float64(done)/float64(len(sampled))*45, fmt.Sprintf("直连探测候选 %d/%d", done, len(sampled)))
				if err != nil && isDirectBind(err) {
					bindMu.Lock()
					if firstBindErr == nil {
						firstBindErr = err
					}
					bindMu.Unlock()
				}
			}
		}()
	}
	wg.Wait()
	if firstBindErr != nil {
		return fail(firstBindErr)
	}
	rawCandidates := make([]selector.Candidate, 0, len(probeResults))
	for _, r := range probeResults {
		if r.ok {
			rawCandidates = append(rawCandidates, r.cand)
		}
	}
	candidates := selector.FilterCandidates(rawCandidates, s.Config.MaxLatencyMs, s.Config.MaxLoss)
	if len(candidates) == 0 {
		return fail(fmt.Errorf("未找到可用的 Cloudflare 候选 IP（抽样 %d，trace 通过 %d，被 max_latency_ms=%.0f/max_loss=%.2f 过滤）", len(sampled), len(rawCandidates), s.Config.MaxLatencyMs, s.Config.MaxLoss))
	}
	s.reportProgress("筛选", len(candidates), len(sampled), 58, fmt.Sprintf("可用候选 %d/%d", len(candidates), len(sampled)))
	ranked, speeds, err := s.rankCandidates(prober, candidates)
	if err != nil {
		return fail(err)
	}
	entries := map[string]string{}
	for k, v := range existing {
		entries[k] = v
	}
	decisions := make([]Decision, 0, len(s.Config.Domains))
	for di, domain := range s.Config.Domains {
		s.reportProgress("验证", di+1, len(s.Config.Domains), 85+float64(di)/float64(len(s.Config.Domains))*13, fmt.Sprintf("逐域名验证 %s (%d/%d)", domain, di+1, len(s.Config.Domains)))
		decision, shouldWrite, newIP, err := s.decideDomain(prober, domain, ranked, speeds, existing[domain])
		if err != nil {
			return fail(err)
		}
		decisions = append(decisions, decision)
		if shouldWrite {
			if newIP == nil {
				delete(entries, domain)
			} else {
				entries[domain] = *newIP
			}
		}
	}
	if !noWrite {
		s.reportProgress("写入", 0, 1, 98, "写入 hosts 受管区块")
		protectedSet := map[string]bool{}
		for k := range existing {
			protectedSet[k] = true
		}
		for _, d := range s.Config.Domains {
			protectedSet[d] = true
		}
		protected := make([]string, 0, len(protectedSet))
		for k := range protectedSet {
			protected = append(protected, k)
		}
		if err := hosts.WriteHosts(entries, s.HostsPath, s.BackupPath, protected); err != nil {
			return fail(err)
		}
		hosts.FlushDNS()
	}
	result.OK = true
	result.Decisions = decisions
	result.Entries = entries
	result.DurationMs = float64(time.Since(started).Microseconds()) / 1000.0
	s.reportProgress("完成", 1, 1, 100, fmt.Sprintf("完成，共 %d 条 hosts 映射", len(entries)))
	return result
}

func (s *Service) Rollback() error {
	if err := hosts.RollbackHosts(s.HostsPath, s.BackupPath); err != nil {
		return err
	}
	hosts.FlushDNS()
	return nil
}

func (s *Service) FormatReport(result RunResult) string {
	var b strings.Builder
	if !result.OK {
		b.WriteString("FAILED: " + result.Error + "\n")
		return b.String()
	}
	mode := "applied"
	if result.DryRun {
		mode = "dry-run"
	}
	fmt.Fprintf(&b, "cdn-ip-pref %s: %d hosts entries (%.0f ms)\n", mode, len(result.Entries), result.DurationMs)
	for _, d := range result.Decisions {
		base := "-"
		if d.BaselineMs != nil {
			base = fmt.Sprintf("%.1fms", *d.BaselineMs)
		}
		cand := "-"
		if d.CandidateIP != nil {
			cand = *d.CandidateIP
		}
		fmt.Fprintf(&b, "  %s: %s -> %s (base %s, cand %.1fms, %s)\n", d.Domain, d.Action, cand, base, d.CandidateMs, d.Note)
	}
	if len(result.Entries) > 0 {
		b.WriteString("hosts plan:\n")
		keys := make([]string, 0, len(result.Entries))
		for k := range result.Entries {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, d := range keys {
			fmt.Fprintf(&b, "  %s %s\n", result.Entries[d], d)
		}
	}
	return b.String()
}

func maxInt(a, b int) int {
	if a > b {
		return a
	}
	return b
}
