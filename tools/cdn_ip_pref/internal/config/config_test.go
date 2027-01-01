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
		t.Fatalf("期望 15 个网段，实际 %d", len(DefaultIPRanges))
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
			t.Fatalf("%v 应当报错", b)
		}
	}
	got, err := ValidateDomains([]string{"Example.COM.", "example.com", "b.example.org"})
	if err != nil || len(got) != 2 || got[0] != "example.com" || got[1] != "b.example.org" {
		t.Fatalf("实际 %v 错误 %v", got, err)
	}
}

func TestConfigValidation(t *testing.T) {
	c := Default([]string{"example.com"})
	c.Port = 70000
	if err := c.Validate(); err == nil {
		t.Fatal("端口越界")
	}
	c = Default([]string{"example.com"})
	c.MaxLoss = 1.5
	if err := c.Validate(); err == nil {
		t.Fatal("丢包上限越界")
	}
	c = Default([]string{"example.com"})
	c.IPRanges = []string{"173.245.48.0/12"}
	if err := c.Validate(); err != nil { // /12 allowed boundary
		t.Fatal(err)
	}
	c.IPRanges = []string{"173.245.48.0/8"}
	if err := c.Validate(); err == nil {
		t.Fatal("网段过宽")
	}
	c = Default([]string{"example.com"})
	c.MaxCandidates = 0
	if err := c.Validate(); err == nil {
		t.Fatal("候选数不合法")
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
			t.Fatalf("字段 %s 应当报错", tc.field)
		}
	}
}

func TestInitLoadSaveRoundTrip(t *testing.T) {
	p := filepath.Join(t.TempDir(), "sub", "config.json")
	if err := Init(p); err != nil {
		t.Fatal(err)
	}
	if _, err := Load(p); err == nil {
		t.Fatal("空域名的样例配置必须让 Load 失败")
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
		t.Fatalf("往返序列化结果不符：%+v", got)
	}
	if strings.Contains(DefaultPath(), "..") {
		t.Fatal("默认路径不对")
	}
}
