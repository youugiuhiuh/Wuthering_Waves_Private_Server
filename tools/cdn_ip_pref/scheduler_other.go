//go:build !windows && !linux

package main

import (
	"errors"
	"runtime"
)

func platformSchedulerStatus(configPath string) SchedulerStatus {
	return SchedulerStatus{
		Platform: runtime.GOOS,
		Detail:   "scheduled apply is not supported on " + runtime.GOOS,
	}
}

func platformSetAutostart(enabled bool, exe string) error {
	return errors.New("autostart is not supported on " + runtime.GOOS)
}

func executeSchedulerRequest(req schedulerRequest) error {
	return errors.New("scheduled apply is not supported on " + runtime.GOOS)
}

func fixScheduledFileOwnership(configPath string, files ...string) {}
