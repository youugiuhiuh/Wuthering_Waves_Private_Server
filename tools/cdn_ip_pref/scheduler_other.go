//go:build !windows && !linux

package main

import (
	"errors"
	"runtime"
)

func platformSchedulerStatus(configPath string) SchedulerStatus {
	return SchedulerStatus{
		Platform: runtime.GOOS,
		Detail:   "当前平台不支持后台定时任务：" + runtime.GOOS,
	}
}

func platformSetAutostart(enabled bool, exe string) error {
	return errors.New("当前平台不支持开机自启动：" + runtime.GOOS)
}

func executeSchedulerRequest(req schedulerRequest) error {
	return errors.New("当前平台不支持后台定时任务：" + runtime.GOOS)
}

func fixScheduledFileOwnership(configPath string, files ...string) {}
