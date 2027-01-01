package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

// ErrRunInProgress identifies a conflict with another optimization run
// (a manual GUI run or a scheduled headless run) holding the run lock.
var ErrRunInProgress = errors.New("已有一次运行正在进行中")

func lockFilePath(dir string) string {
	return filepath.Join(dir, ".cdn-ip-pref-run.lock")
}

func lockPID(path string) int {
	raw, err := os.ReadFile(path)
	if err != nil {
		return 0
	}
	fields := strings.Fields(string(raw))
	if len(fields) == 0 {
		return 0
	}
	pid, err := strconv.Atoi(fields[0])
	if err != nil || pid <= 0 {
		return 0
	}
	return pid
}

func lockIsDeadOrStale(path string, st os.FileInfo) bool {
	if time.Since(st.ModTime()) > 2*time.Hour {
		return true
	}
	if pid := lockPID(path); pid > 0 && pid != os.Getpid() && !processAlive(pid) {
		return true
	}
	return false
}

// backgroundRunActive reports whether another process (typically the
// scheduled headless task) currently holds the run lock.
func backgroundRunActive(dir string) bool {
	path := lockFilePath(dir)
	st, err := os.Stat(path)
	if err != nil {
		return false
	}
	if lockIsDeadOrStale(path, st) {
		return false
	}
	if pid := lockPID(path); pid == os.Getpid() {
		return false
	}
	return true
}

// acquireRunLock prevents manual GUI runs and scheduled headless runs from
// writing hosts at the same time. A stale lock older than two hours is removed.
func acquireRunLock(dir string) (func(), error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	path := lockFilePath(dir)
	for attempt := 0; attempt < 2; attempt++ {
		f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o644)
		if err == nil {
			_, _ = fmt.Fprintf(f, "%d %d\n", os.Getpid(), time.Now().Unix())
			_ = f.Close()
			return func() { _ = os.Remove(path) }, nil
		}
		if !os.IsExist(err) {
			return nil, err
		}
		if st, serr := os.Stat(path); serr == nil && lockIsDeadOrStale(path, st) {
			_ = os.Remove(path)
			continue
		}
		return nil, ErrRunInProgress
	}
	return nil, ErrRunInProgress
}
