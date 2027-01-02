package config

import (
	"encoding/json"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
)

// DefaultIPRanges are Cloudflare's official IPv4 ranges.
var DefaultIPRanges = []string{
	"173.245.48.0/20",
	"103.21.244.0/22",
	"103.22.200.0/22",
	"103.31.4.0/22",
	"141.101.64.0/18",
	"108.162.192.0/18",
	"190.93.240.0/20",
	"188.114.96.0/20",
	"197.234.240.0/22",
	"198.41.128.0/17",
	"162.158.0.0/15",
	"104.16.0.0/13",
	"104.24.0.0/14",
	"172.64.0.0/13",
	"131.0.72.0/22",
}

type Config struct {
	Domains             []string `json:"domains"`
	Port                int      `json:"port"`
	IPRanges            []string `json:"ip_ranges"`
	MaxCandidates       int      `json:"max_candidates"`
	Attempts            int      `json:"attempts"`
	MaxWorkers          int      `json:"max_workers"`
	MaxLatencyMs        float64  `json:"max_latency_ms"`
	MaxLoss             float64  `json:"max_loss"`
	ThroughputTop       int      `json:"throughput_top"`
	CandidatesPerDomain int      `json:"candidates_per_domain"`
	DownloadTest        bool     `json:"download_test"`
	DownloadBytes       int      `json:"download_bytes"`
	FinalBytes          int      `json:"final_bytes"`
	FinalRounds         int      `json:"final_rounds"`
	OutboundInterface   string   `json:"outbound_interface"`
	RequireDirect       bool     `json:"require_direct"`
	MinImprovementPct   float64  `json:"min_improvement_pct"`
	MinImprovementMs    float64  `json:"min_improvement_ms"`
	AutoIntervalHours   float64  `json:"auto_interval_hours"`
	ProbeDomain         string   `json:"probe_domain"`
	DownloadDomain      string   `json:"download_domain"`
}

func Default(domains []string) Config {
	return Config{
		Domains:             domains,
		Port:                443,
		IPRanges:            append([]string(nil), DefaultIPRanges...),
		MaxCandidates:       256,
		Attempts:            2,
		MaxWorkers:          64,
		MaxLatencyMs:        9999,
		MaxLoss:             0.05,
		ThroughputTop:       32,
		CandidatesPerDomain: 3,
		DownloadTest:        true,
		DownloadBytes:       1_000_000,
		FinalBytes:          2_000_000,
		FinalRounds:         3,
		OutboundInterface:   "",
		RequireDirect:       true,
		MinImprovementPct:   15,
		MinImprovementMs:    30,
		AutoIntervalHours:   0,
		ProbeDomain:         "",
		DownloadDomain:      "speed.cloudflare.com",
	}
}

var labelRe = regexp.MustCompile(`^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$`)

func ValidateDomains(items []string) ([]string, error) {
	if items == nil {
		return nil, fmt.Errorf("域名列表不能为空")
	}
	seen := map[string]bool{}
	out := make([]string, 0, len(items))
	for _, item := range items {
		for i := 0; i < len(item); i++ {
			if item[i] == 0 || item[i] > 127 {
				return nil, fmt.Errorf("域名格式不合法：%q", item)
			}
		}
		d := strings.ToLower(strings.TrimSuffix(strings.TrimSpace(item), "."))
		if d == "" || len(d) > 253 || !strings.Contains(d, ".") {
			return nil, fmt.Errorf("域名格式不合法：%q", item)
		}
		for _, label := range strings.Split(d, ".") {
			if !labelRe.MatchString(label) {
				return nil, fmt.Errorf("域名格式不合法：%q", item)
			}
		}
		if !seen[d] {
			seen[d] = true
			out = append(out, d)
		}
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("域名列表不能为空")
	}
	return out, nil
}

// Validate normalizes and validates a Config.
func (c *Config) Validate() error {
	domains, err := ValidateDomains(c.Domains)
	if err != nil {
		return err
	}
	c.Domains = domains
	if c.Port < 1 || c.Port > 65535 {
		return fmt.Errorf("端口必须在 1..65535 之间")
	}
	if len(c.IPRanges) == 0 {
		c.IPRanges = append([]string(nil), DefaultIPRanges...)
	}
	ranges := make([]string, 0, len(c.IPRanges))
	seenRange := map[string]bool{}
	for _, raw := range c.IPRanges {
		_, ipnet, err := net.ParseCIDR(raw)
		if err != nil || ipnet.IP.To4() == nil {
			return fmt.Errorf("IPv4 网段不合法：%q", raw)
		}
		ones, bits := ipnet.Mask.Size()
		if bits != 32 || ones < 12 {
			return fmt.Errorf("网段过宽（不允许小于 /12 的前缀）：%q", raw)
		}
		s := ipnet.String()
		if !seenRange[s] {
			seenRange[s] = true
			ranges = append(ranges, s)
		}
	}
	c.IPRanges = ranges
	if !isASCII(c.OutboundInterface) || !isASCII(c.ProbeDomain) || !isASCII(c.DownloadDomain) {
		return fmt.Errorf("outbound_interface、probe_domain 与 download_domain 必须是 ASCII")
	}
	bounds := []struct {
		name string
		val  int
		min  int
	}{
		{"max_candidates", c.MaxCandidates, 1},
		{"attempts", c.Attempts, 1},
		{"max_workers", c.MaxWorkers, 1},
		{"throughput_top", c.ThroughputTop, 1},
		{"candidates_per_domain", c.CandidatesPerDomain, 1},
		{"download_bytes", c.DownloadBytes, 1},
		{"final_bytes", c.FinalBytes, 1},
		{"final_rounds", c.FinalRounds, 1},
	}
	for _, b := range bounds {
		if b.val < b.min {
			return fmt.Errorf("%s 必须 >= %d", b.name, b.min)
		}
	}
	if c.MaxLoss < 0 || c.MaxLoss > 1 {
		return fmt.Errorf("max_loss 必须在 0..1 之间")
	}
	if c.MaxLatencyMs <= 0 {
		return fmt.Errorf("max_latency_ms 必须大于 0")
	}
	if c.MinImprovementPct < 0 || c.MinImprovementMs < 0 || c.AutoIntervalHours < 0 {
		return fmt.Errorf("改善阈值与 auto_interval_hours 不能为负")
	}
	return nil
}

func isASCII(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] > 127 {
			return false
		}
	}
	return true
}

func DefaultPath() string {
	base, err := os.UserConfigDir()
	if err != nil || base == "" {
		if runtime.GOOS == "windows" {
			base = filepath.Join(os.Getenv("APPDATA"), "cdn-ip-pref")
		} else {
			home, _ := os.UserHomeDir()
			base = filepath.Join(home, ".config", "cdn-ip-pref")
		}
	}
	return filepath.Join(base, "cdn-ip-pref", "config.json")
}

// Sample builds an editable sample config (empty domains intentionally invalid until edited).
func Sample() Config {
	c := Default([]string{"example.com"})
	c.Domains = []string{}
	return c
}

func Load(path string) (Config, error) {
	var c Config
	raw, err := os.ReadFile(path)
	if err != nil {
		return c, fmt.Errorf("无法读取配置 %s：%w", path, err)
	}
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&c); err != nil {
		return c, fmt.Errorf("配置无效 %s：%w", path, err)
	}
	if len(c.Domains) == 0 {
		return c, fmt.Errorf("域名列表不能为空（请编辑配置后重试）")
	}
	if err := c.Validate(); err != nil {
		return Config{}, err
	}
	return c, nil
}

func writeAtomic(path string, data []byte) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(path), ".cdn-ip-pref-cfg.*")
	if err != nil {
		return err
	}
	name := tmp.Name()
	defer os.Remove(name)
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(name, path)
}

func Save(c Config, path string) error {
	b, err := json.MarshalIndent(c, "", "  ")
	if err != nil {
		return err
	}
	return writeAtomic(path, append(b, '\n'))
}

func Init(path string) error {
	return Save(Sample(), path)
}
