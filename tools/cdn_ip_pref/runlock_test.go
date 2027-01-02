package main

import (
	"errors"
	"os"
	"sync"
	"testing"
)

func TestRunLockExclusiveAndPersistent(t *testing.T) {
	dir := t.TempDir()
	release, err := acquireRunLock(dir)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := acquireRunLock(dir); !errors.Is(err, ErrRunInProgress) {
		t.Fatalf("expected ErrRunInProgress, got %v", err)
	}
	release()
	release() // idempotent
	lock := lockFilePath(dir)
	if _, err := os.Stat(lock); err != nil {
		t.Fatalf("lock file must persist: %v", err)
	}
	release2, err := acquireRunLock(dir)
	if err != nil {
		t.Fatalf("reacquire after release failed: %v", err)
	}
	release2()
}

func TestRunLockEmptyAndCorruptFilesDoNotBlock(t *testing.T) {
	dir := t.TempDir()
	lock := lockFilePath(dir)
	for _, content := range [][]byte{{}, []byte("garbage"), []byte("0 0\n")} {
		if err := os.WriteFile(lock, content, 0o644); err != nil {
			t.Fatal(err)
		}
		release, err := acquireRunLock(dir)
		if err != nil {
			t.Fatalf("content %q should not block: %v", content, err)
		}
		release()
	}
}

func TestRunLockConcurrentAcquireOnlyOneWins(t *testing.T) {
	dir := t.TempDir()
	const workers = 16
	var wg sync.WaitGroup
	results := make(chan func(), workers)
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			release, err := acquireRunLock(dir)
			if err == nil {
				results <- release
			}
		}()
	}
	wg.Wait()
	close(results)
	var releases []func()
	for r := range results {
		releases = append(releases, r)
	}
	if len(releases) != 1 {
		t.Fatalf("exactly one lock holder allowed, got %d", len(releases))
	}
	releases[0]()
	// After release one more can acquire.
	release, err := acquireRunLock(dir)
	if err != nil {
		t.Fatalf("reacquire failed: %v", err)
	}
	release()
}

func TestBackgroundRunActiveReflectsOwnLock(t *testing.T) {
	dir := t.TempDir()
	if backgroundRunActive(dir) {
		t.Fatal("empty dir should not be active")
	}
	release, err := acquireRunLock(dir)
	if err != nil {
		t.Fatal(err)
	}
	if backgroundRunActive(dir) {
		t.Fatal("own process lock must not report background running")
	}
	release()
}

func TestRunLockReadOnlyFileStillLocks(t *testing.T) {
	dir := t.TempDir()
	lock := lockFilePath(dir)
	if err := os.WriteFile(lock, nil, 0o444); err != nil {
		t.Fatal(err)
	}
	release, err := acquireRunLock(dir)
	if err != nil {
		t.Fatalf("read-only lock file should still be lockable: %v", err)
	}
	release()
}
