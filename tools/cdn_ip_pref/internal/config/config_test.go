package config

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestDefaultRanges(t *testing.T) {
	if len(DefaultIPRanges) != 15 {
		t.Fatalf("want 15 ranges, got %d", len(DefaultIPRanges))
	}
	for _, d := range Default([]string{"example.com"}).Domains {
		if d != "example.com" {
			t.Fatal(d)
		}
	}
}

func TestDomainsValidation(t *testing.T) {
	bad := [][]string{{}, {"not a domain"}, {"exämple.com"}, {"-bad.com"}, {"a..b.com"}, {strings.Repeat("a", 64) + ".com"}}
	for _, b := range bad {
		if _, err := ValidateDomains(b); err == nil {
			t.Fatalf("expected error for %v", b)
		}
	}
	got, err := ValidateDomains([]string{"Example.COM.", "example.com", "b.example.org"})
	if err != nil || len(got) != 2 || got[0] != "example.com" || got[1] != "b.example.org" {
		t.Fatalf("got %v err %v", got, err)
	}
}

func TestConfigValidation(t *testing.T) {
	c := Default([]string{"example.com"})
	c.Port = 70000
	if err := c.Validate(); err == nil {
		t.Fatal("port")
	}
	c = Default([]string{"example.com"})
	c.MaxLoss = 1.5
	if err := c.Validate(); err == nil {
		t.Fatal("loss")
	}
	c = Default([]string{"example.com"})
	c.IPRanges = []string{"173.245.48.0/12"}
	if err := c.Validate(); err != nil { // /12 allowed boundary
		t.Fatal(err)
	}
	c.IPRanges = []string{"173.245.48.0/8"}
	if err := c.Validate(); err == nil {
		t.Fatal("broad range")
	}
	c = Default([]string{"example.com"})
	c.MaxCandidates = 0
	if err := c.Validate(); err == nil {
		t.Fatal("candidates")
	}
}

func TestJSONRejectsWrongTypes(t *testing.T) {
	base := Default([]string{"example.com"})
	for _, tc := range []struct {
		field string
		val   any
	}{
		{"download_test", "false"},
		{"require_direct", 0},
		{"outbound_interface", 123},
		{"port", nil},
		{"unknown_key", 1},
	} {
		m := map[string]any{}
		b, _ := json.Marshal(base)
		_ = json.Unmarshal(b, &m)
		m[tc.field] = tc.val
		data, _ := json.Marshal(m)
		p := filepath.Join(t.TempDir(), "c.json")
		_ = os.WriteFile(p, data, 0o600)
		if _, err := Load(p); err == nil {
			t.Fatalf("expected error for field %s", tc.field)
		}
	}
}

func TestInitLoadSaveRoundTrip(t *testing.T) {
	p := filepath.Join(t.TempDir(), "sub", "config.json")
	if err := Init(p); err != nil {
		t.Fatal(err)
	}
	if _, err := Load(p); err == nil {
		t.Fatal("sample with empty domains must fail Load")
	}
	c := Default([]string{"Example.com"})
	c.DownloadTest = false
	if err := Save(c, p); err != nil {
		t.Fatal(err)
	}
	got, err := Load(p)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Domains) != 1 || got.Domains[0] != "example.com" || got.DownloadTest {
		t.Fatalf("bad roundtrip: %+v", got)
	}
	if strings.Contains(DefaultPath(), "..") {
		t.Fatal("bad default path")
	}
}
