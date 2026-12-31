package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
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
		t.Fatal("new sample config with empty domains should report configError")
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
		t.Fatal("empty domains should fail")
	}
	if _, err := os.Stat(filepath.Join(dir, "cdn-ip-pref.log")); err != nil && !strings.Contains(err.Error(), "no such") {
		t.Fatal(err)
	}
}
