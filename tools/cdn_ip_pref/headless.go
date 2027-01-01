package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/service"
)

// handleScheduledApply runs one headless optimization pass for the OS scheduler.
func handleScheduledApply(args []string) int {
	configPath := ""
	for i := 1; i < len(args); i++ {
		if args[i] == "--config" && i+1 < len(args) {
			configPath = args[i+1]
		}
	}
	if configPath == "" {
		configPath = os.Getenv("CDN_IP_PREF_CONFIG")
	}
	if configPath == "" {
		configPath = config.DefaultPath()
	}
	dir := filepath.Dir(configPath)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		fmt.Fprintln(os.Stderr, "cdn-ip-pref:", err)
		return 2
	}
	release, err := acquireRunLock(dir)
	if err != nil {
		if errors.Is(err, ErrRunInProgress) {
			appendHeadlessLog(dir, "SKIPPED: another run is already in progress")
		}
		fmt.Fprintln(os.Stderr, "cdn-ip-pref: another run is already in progress")
		return 2
	}
	defer release()

	cfg, err := config.Load(configPath)
	if err != nil {
		appendHeadlessLog(dir, "FAILED: "+err.Error())
		fmt.Fprintln(os.Stderr, "cdn-ip-pref:", err)
		return 2
	}
	svc := service.NewService(cfg, dir)
	res := svc.Run(false, false)
	report := svc.FormatReport(res)
	appendHeadlessLog(dir, report)
	logPath := filepath.Join(dir, "cdn-ip-pref.log")
	backupPath := filepath.Join(dir, "hosts.backup")
	fixScheduledFileOwnership(configPath, logPath, backupPath)
	if !res.OK {
		return 1
	}
	return 0
}

func appendHeadlessLog(dir, text string) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return
	}
	f, err := os.OpenFile(filepath.Join(dir, "cdn-ip-pref.log"), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	_, _ = fmt.Fprintf(f, "[%s] %s", time.Now().Format("2006-01-02 15:04:05"), text)
	if len(text) == 0 || text[len(text)-1] != '\n' {
		_, _ = f.WriteString("\n")
	}
}
