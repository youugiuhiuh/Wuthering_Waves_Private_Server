package selector

import (
	"encoding/binary"
	"fmt"
	"math/rand"
	"net"
	"regexp"
	"sort"
)

type Candidate struct {
	IP        string  `json:"ip"`
	LatencyMs float64 `json:"latency_ms"`
	Loss      float64 `json:"loss"`
	Colo      string  `json:"colo"`
}

type SpeedResult struct {
	IP        string  `json:"ip"`
	SpeedMBps float64 `json:"speed_mbps"`
	Valid     bool    `json:"valid"`
}

func ipToUint(ip net.IP) uint32 {
	v4 := ip.To4()
	if v4 == nil {
		return 0
	}
	return binary.BigEndian.Uint32(v4)
}

func uintToIP(v uint32) string {
	b := make(net.IP, 4)
	binary.BigEndian.PutUint32(b, v)
	return b.String()
}

func usableHost(ipnet *net.IPNet, prefixLen int, rng *rand.Rand) string {
	base := ipToUint(ipnet.IP)
	count := uint32(1) << uint(32-prefixLen)
	if prefixLen == 32 {
		return uintToIP(base)
	}
	if prefixLen == 31 {
		return uintToIP(base + uint32(rng.Intn(int(count))))
	}
	first := base + 1
	last := base + count - 2
	return uintToIP(first + uint32(rng.Int63n(int64(last-first)+1)))
}

func SampleCandidates(ranges []string, maxCandidates int, rng *rand.Rand) ([]string, error) {
	if maxCandidates < 1 {
		return nil, fmt.Errorf("max_candidates must be >= 1")
	}
	if rng == nil {
		rng = rand.New(rand.NewSource(1))
	}
	seen := map[string]bool{}
	prefixes := make([]*net.IPNet, 0, len(ranges))
	prefixLens := make([]int, 0, len(ranges))
	for _, raw := range ranges {
		_, ipnet, err := net.ParseCIDR(raw)
		if err != nil || ipnet.IP.To4() == nil {
			return nil, fmt.Errorf("only IPv4 supported: %s", raw)
		}
		ones, bits := ipnet.Mask.Size()
		if bits != 32 || ones < 12 {
			return nil, fmt.Errorf("range too broad: %s", raw)
		}
		if ones < 24 {
			base := ipToUint(ipnet.IP)
			count := uint32(1) << uint(24-ones)
			// store each /24 for host selection
			for i := uint32(0); i < count; i++ {
				sub := &net.IPNet{IP: make(net.IP, 4), Mask: net.CIDRMask(24, 32)}
				binary.BigEndian.PutUint32(sub.IP, base+i*256)
				prefixes = append(prefixes, sub)
				prefixLens = append(prefixLens, 24)
			}
		} else {
			key := ipnet.String()
			if !seen[key] {
				seen[key] = true
				prefixes = append(prefixes, ipnet)
				prefixLens = append(prefixLens, ones)
			}
		}
	}
	// Shuffle the /24s (all entries generated in order; shuffle indices).
	idx := rng.Perm(len(prefixes))
	if len(idx) > maxCandidates {
		idx = idx[:maxCandidates]
	}
	out := make([]string, 0, len(idx))
	for _, i := range idx {
		out = append(out, usableHost(prefixes[i], prefixLens[i], rng))
	}
	return out, nil
}

func FilterCandidates(items []Candidate, maxLatencyMs, maxLoss float64) []Candidate {
	kept := make([]Candidate, 0, len(items))
	for _, c := range items {
		if c.LatencyMs > 0 && c.LatencyMs <= maxLatencyMs && c.Loss <= maxLoss {
			kept = append(kept, c)
		}
	}
	sort.SliceStable(kept, func(i, j int) bool {
		if kept[i].LatencyMs != kept[j].LatencyMs {
			return kept[i].LatencyMs < kept[j].LatencyMs
		}
		if kept[i].Loss != kept[j].Loss {
			return kept[i].Loss < kept[j].Loss
		}
		return kept[i].IP < kept[j].IP
	})
	return kept
}

func StratifiedByColo(candidates []Candidate, topN int) []Candidate {
	if topN <= 0 {
		return nil
	}
	groups := map[string][]Candidate{}
	cols := []string{}
	sorted := append([]Candidate(nil), candidates...)
	sort.SliceStable(sorted, func(i, j int) bool {
		if sorted[i].LatencyMs != sorted[j].LatencyMs {
			return sorted[i].LatencyMs < sorted[j].LatencyMs
		}
		return sorted[i].IP < sorted[j].IP
	})
	for _, c := range sorted {
		colo := c.Colo
		if colo == "" {
			colo = "???"
		}
		if _, ok := groups[colo]; !ok {
			cols = append(cols, colo)
		}
		groups[colo] = append(groups[colo], c)
	}
	sort.SliceStable(cols, func(i, j int) bool {
		a, b := groups[cols[i]][0], groups[cols[j]][0]
		if a.LatencyMs != b.LatencyMs {
			return a.LatencyMs < b.LatencyMs
		}
		return cols[i] < cols[j]
	})
	out := make([]Candidate, 0, topN)
	for round := 0; len(out) < topN; round++ {
		added := false
		for _, colo := range cols {
			bucket := groups[colo]
			if round < len(bucket) {
				out = append(out, bucket[round])
				added = true
				if len(out) >= topN {
					break
				}
			}
		}
		if !added {
			break
		}
	}
	return out
}

func IsValidDownload(status, received, expected int, ratio float64) bool {
	if ratio == 0 {
		ratio = 0.95
	}
	return (status == 200 || status == 206) && float64(received) >= float64(expected)*ratio
}

func MedianMbps(results []SpeedResult) float64 {
	vals := make([]float64, 0, len(results))
	for _, r := range results {
		if r.Valid {
			vals = append(vals, r.SpeedMBps)
		}
	}
	if len(vals) == 0 {
		return 0
	}
	sort.Float64s(vals)
	mid := len(vals) / 2
	if len(vals)%2 == 1 {
		return vals[mid]
	}
	return (vals[mid-1] + vals[mid]) / 2
}

var blockRe = regexp.MustCompile(`\b(1034|1003)\b`)

func DetectBlockStatus(body string) string {
	matches := blockRe.FindAllStringSubmatch(body, -1)
	for _, m := range matches {
		if m[1] == "1034" {
			return "1034"
		}
	}
	if len(matches) > 0 {
		return matches[0][1]
	}
	return ""
}

var headOK = map[int]bool{200: true, 204: true, 301: true, 302: true, 303: true, 307: true, 308: true, 401: true, 403: true}

func HeadStatusAcceptable(status int) bool { return headOK[status] }

func ShouldSwitch(baselineMs *float64, candidateMs, pct, minMs float64) bool {
	if baselineMs == nil || *baselineMs <= 0 {
		return true
	}
	improvement := *baselineMs - candidateMs
	const eps = 1e-9
	return improvement+eps >= minMs && (improvement/(*baselineMs)*100.0)+eps >= pct
}
