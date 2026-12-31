package selector

import (
	"math/rand"
	"testing"
)

func TestSampleCandidates(t *testing.T) {
	rng := rand.New(rand.NewSource(7))
	ips, err := SampleCandidates([]string{"198.18.0.0/20", "203.0.113.0/24"}, 10, rng)
	if err != nil || len(ips) != 10 {
		t.Fatalf("len=%d err=%v", len(ips), err)
	}
	seen := map[string]bool{}
	for _, ip := range ips {
		if seen[ip] {
			t.Fatal("dup")
		}
		seen[ip] = true
	}
	// /31 and /32 handled without panic.
	if ips, err = SampleCandidates([]string{"198.18.0.0/31"}, 4, rng); err != nil || len(ips) != 1 {
		t.Fatalf("slash31: %v %v", ips, err)
	}
	if ips, err = SampleCandidates([]string{"198.18.0.7/32"}, 4, rng); err != nil || len(ips) != 1 || ips[0] != "198.18.0.7" {
		t.Fatalf("slash32: %v %v", ips, err)
	}
}

func TestFilterAndColo(t *testing.T) {
	items := []Candidate{
		{IP: "a", LatencyMs: 100, Loss: 0.05},
		{IP: "b", LatencyMs: 50, Loss: 0.051},
		{IP: "c", LatencyMs: 400},
		{IP: "d", LatencyMs: 500},
		{IP: "e", LatencyMs: 501},
	}
	out := FilterCandidates(items, 500, 0.05)
	if len(out) != 3 || out[0].IP != "a" || out[1].IP != "c" || out[2].IP != "d" {
		t.Fatalf("%+v", out)
	}
	strat := StratifiedByColo([]Candidate{
		{IP: "h1", LatencyMs: 10, Colo: "HKG"},
		{IP: "h2", LatencyMs: 20, Colo: "HKG"},
		{IP: "l1", LatencyMs: 15, Colo: "LAX"},
		{IP: "s1", LatencyMs: 12, Colo: "SJC"},
	}, 4)
	want := []string{"h1", "s1", "l1", "h2"}
	for i, w := range want {
		if strat[i].IP != w {
			t.Fatalf("got %+v want %v", strat, want)
		}
	}
}

func TestDownloadMedianBlockStatus(t *testing.T) {
	if !IsValidDownload(200, 950, 1000, 0) || !IsValidDownload(206, 1000, 1000, 0) || IsValidDownload(200, 949, 1000, 0) || IsValidDownload(302, 1000, 1000, 0) {
		t.Fatal("download validation")
	}
	if MedianMbps(nil) != 0 || MedianMbps([]SpeedResult{{SpeedMBps: 1, Valid: true}, {SpeedMBps: 3, Valid: true}}) != 2 {
		t.Fatal("median")
	}
	if MedianMbps([]SpeedResult{{SpeedMBps: 1, Valid: true}, {SpeedMBps: 99, Valid: false}, {SpeedMBps: 5, Valid: true}, {SpeedMBps: 7, Valid: true}}) != 5 {
		t.Fatal("median odd")
	}
	if DetectBlockStatus("Error 1034 Edge IP Restricted") != "1034" || DetectBlockStatus("error code: 1003") != "1003" || DetectBlockStatus("serial 10345") != "" || DetectBlockStatus("1034 and 1003") != "1034" || DetectBlockStatus("ok") != "" {
		t.Fatal("block status")
	}
	for _, s := range []int{200, 204, 301, 302, 303, 307, 308, 401, 403} {
		if !HeadStatusAcceptable(s) {
			t.Fatal(s)
		}
	}
	for _, s := range []int{400, 404, 429, 500, 503} {
		if HeadStatusAcceptable(s) {
			t.Fatal(s)
		}
	}
}

func f(v float64) *float64 { return &v }

func TestShouldSwitch(t *testing.T) {
	if !ShouldSwitch(nil, 100, 15, 30) || !ShouldSwitch(f(0), 100, 15, 30) || !ShouldSwitch(f(100), 70, 15, 30) {
		t.Fatal("should switch true cases")
	}
	if ShouldSwitch(f(100), 70.01, 15, 30) || ShouldSwitch(f(1000), 850.1, 15, 30) || ShouldSwitch(f(200), 185, 15, 30) {
		t.Fatal("should switch false cases")
	}
}
