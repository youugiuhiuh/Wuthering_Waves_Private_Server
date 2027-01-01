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

func platformLaunchElevated(exe, mode, payloadPath, resultPath string) error {
	pkexec, err := exec.LookPath("pkexec")
	if err != nil {
		return fmt.Errorf("未找到 pkexec；请以 root/sudo 运行或安装 polkit：%w", err)
	}
	cmd := exec.Command(pkexec, exe, mode, payloadPath, resultPath)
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
			return fmt.Errorf("提权失败：%s", msg)
		}
	}
	return nil
}
