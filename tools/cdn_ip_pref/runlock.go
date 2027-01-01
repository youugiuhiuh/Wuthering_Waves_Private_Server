package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

// acquireRunLock prevents manual GUI runs and scheduled headless runs from
// writing hosts at the same time. A stale lock older than two hours is removed.
func acquireRunLock(dir string) (func(), error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	path := filepath.Join(dir, ".cdn-ip-pref-run.lock")
	for attempt := 0; attempt < 2; attempt++ {
		f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
		if err == nil {
			_, _ = fmt.Fprintf(f, "%d %d\n", os.Getpid(), time.Now().Unix())
			_ = f.Close()
			return func() { _ = os.Remove(path) }, nil
		}
		if !os.IsExist(err) {
			return nil, err
		}
		if st, serr := os.Stat(path); serr == nil && time.Since(st.ModTime()) > 2*time.Hour {
			_ = os.Remove(path)
			continue
		}
		return nil, errors.New("another run is already in progress")
	}
	return nil, errors.New("another run is already in progress")
}
