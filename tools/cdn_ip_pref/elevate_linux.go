//go:build linux

package main

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"strings"
)

func platformElevated() bool { return os.Geteuid() == 0 }

func platformLaunchElevated(exe, payloadPath, resultPath string) error {
	pkexec, err := exec.LookPath("pkexec")
	if err != nil {
		return fmt.Errorf("pkexec not found; run as root/sudo or install polkit: %w", err)
	}
	cmd := exec.Command(pkexec, exe, "--elevated-apply", payloadPath, resultPath)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	cmd.Stdout = &stderr
	runErr := cmd.Run()
	if runErr != nil {
		if _, statErr := os.Stat(resultPath); statErr != nil {
			msg := strings.TrimSpace(stderr.String())
			if msg == "" {
				msg = runErr.Error()
			}
			return fmt.Errorf("elevation failed: %s", msg)
		}
	}
	return nil
}
