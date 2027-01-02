package main

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
)

// ErrRunInProgress identifies a conflict with another optimization run
// (a manual GUI run or a scheduled headless run) holding the run lock.
var ErrRunInProgress = errors.New("已有一次运行正在进行中")

// selfLocks tracks run locks held by this process (separate OS handles still
// conflict with each other, but backgroundRunActive must not report our own run).
var selfLocks atomic.Int32

func lockFilePath(dir string) string {
	return filepath.Join(dir, ".cdn-ip-pref-run.lock")
}

// acquireRunLock prevents manual GUI runs and scheduled headless runs from
// writing hosts at the same time. It uses an OS advisory lock (flock on Unix,
// LockFileEx on Windows): the kernel releases it automatically if the process
// crashes, so the lock file is intentionally never deleted.
func acquireRunLock(dir string) (func(), error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	path := lockFilePath(dir)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o644)
	if errors.Is(err, os.ErrPermission) {
		// e.g. the file was created by a root scheduled task with 0644; flock/LockFileEx
		// still work on a read-only handle, so fall back instead of failing.
		f, err = os.OpenFile(path, os.O_RDONLY, 0)
	}
	if err != nil {
		return nil, err
	}
	if err := lockFileExclusive(f); err != nil {
		_ = f.Close()
		if errors.Is(err, ErrRunInProgress) {
			return nil, ErrRunInProgress
		}
		return nil, err
	}
	selfLocks.Add(1)
	var once sync.Once
	release := func() {
		once.Do(func() {
			_ = unlockFile(f)
			_ = f.Close()
			selfLocks.Add(-1)
		})
	}
	return release, nil
}

// backgroundRunActive reports whether another process (typically the
// scheduled headless task) currently holds the run lock.
func backgroundRunActive(dir string) bool {
	if selfLocks.Load() > 0 {
		return false
	}
	release, err := acquireRunLock(dir)
	if err == nil {
		release()
		return false
	}
	return errors.Is(err, ErrRunInProgress)
}
