// Command lockhelper is a small test helper for real Windows run-lock tests.
// It intentionally mirrors the lock acquisition logic in runlock.go:
// O_CREATE|O_RDWR, fallback to O_RDONLY on permission errors, then LockFileEx
// exclusive + fail-immediately on the first byte of .cdn-ip-pref-run.lock.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/windows"
)

const lockName = ".cdn-ip-pref-run.lock"

type Identity struct {
	User      string `json:"user"`
	Elevated  bool   `json:"elevated"`
	Integrity string `json:"integrity"`
	PID       int    `json:"pid"`
}

type LockResult struct {
	Status     string   `json:"status"`
	OpenMode   string   `json:"openMode,omitempty"`
	Detail     string   `json:"detail,omitempty"`
	Identity   Identity `json:"identity"`
	Dir        string   `json:"dir,omitempty"`
	Timestamp  string   `json:"timestamp"`
	ReleasedAt string   `json:"releasedAt,omitempty"`
	Seconds    int      `json:"seconds,omitempty"`
}

type RunResult struct {
	Status     string   `json:"status"`
	ExitCode   int      `json:"exitCode"`
	Stdout     string   `json:"stdout"`
	Stderr     string   `json:"stderr"`
	DurationMs int64    `json:"durationMs"`
	TimedOut   bool     `json:"timedOut"`
	Detail     string   `json:"detail,omitempty"`
	Exe        string   `json:"exe"`
	Args       []string `json:"args"`
	Identity   Identity `json:"identity"`
	Timestamp  string   `json:"timestamp"`
}

type LaunchResult struct {
	Status    string   `json:"status"`
	PID       int      `json:"pid"`
	Detail    string   `json:"detail,omitempty"`
	Exe       string   `json:"exe"`
	Args      []string `json:"args"`
	Identity  Identity `json:"identity"`
	Timestamp string   `json:"timestamp"`
}

func now() string { return time.Now().Format(time.RFC3339) }

func identity() Identity {
	user := strings.TrimSpace(os.Getenv("USERDOMAIN") + `\` + os.Getenv("USERNAME"))
	if out, err := exec.Command("whoami").Output(); err == nil {
		if s := strings.TrimSpace(string(out)); s != "" {
			user = s
		}
	}
	integ := "Unknown"
	if out, err := exec.Command("whoami", "/groups").Output(); err == nil {
		re := regexp.MustCompile(`S-1-16-(\d+)`)
		if m := re.FindStringSubmatch(string(out)); len(m) == 2 {
			switch m[1] {
			case "4096":
				integ = "Low"
			case "8192":
				integ = "Medium"
			case "12288":
				integ = "High"
			case "16384":
				integ = "System"
			}
		}
	}
	return Identity{
		User:      user,
		Elevated:  windows.GetCurrentProcessToken().IsElevated(),
		Integrity: integ,
		PID:       os.Getpid(),
	}
}

func writeJSON(path string, v any) {
	if path == "" {
		return
	}
	_ = os.MkdirAll(filepath.Dir(path), 0o755)
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return
	}
	_ = os.WriteFile(path, append(b, '\n'), 0o644)
}

func printJSON(v any) {
	b, _ := json.Marshal(v)
	fmt.Println(string(b))
}

type heldLock struct {
	f        *os.File
	openMode string
}

func acquireLock(dir string) (*heldLock, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	path := filepath.Join(dir, lockName)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o644)
	mode := "rw"
	if err != nil && (errors.Is(err, os.ErrPermission) || errors.Is(err, windows.ERROR_ACCESS_DENIED)) {
		f, err = os.OpenFile(path, os.O_RDONLY, 0)
		mode = "ro"
	}
	if err != nil {
		return nil, err
	}
	var ol windows.Overlapped
	if err := windows.LockFileEx(windows.Handle(f.Fd()), windows.LOCKFILE_EXCLUSIVE_LOCK|windows.LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &ol); err != nil {
		_ = f.Close()
		return nil, err
	}
	return &heldLock{f: f, openMode: mode}, nil
}

func (h *heldLock) release() {
	var ol windows.Overlapped
	_ = windows.UnlockFileEx(windows.Handle(h.f.Fd()), 0, 1, 0, &ol)
	_ = h.f.Close()
}

func isBusy(err error) bool { return errors.Is(err, windows.ERROR_LOCK_VIOLATION) }

func cmdProbe(args []string) int {
	if len(args) < 1 {
		fmt.Fprintln(os.Stderr, "probe <dir> [--out file]")
		return 3
	}
	dir := args[0]
	out := ""
	for i := 1; i < len(args); i++ {
		if args[i] == "--out" && i+1 < len(args) {
			out = args[i+1]
			i++
		}
	}
	h, err := acquireLock(dir)
	res := LockResult{Dir: dir, Timestamp: now(), Identity: identity()}
	if err != nil {
		if isBusy(err) {
			res.Status = "BUSY"
			writeJSON(out, res)
			printJSON(res)
			return 2
		}
		res.Status = "ERR"
		res.Detail = err.Error()
		writeJSON(out, res)
		printJSON(res)
		return 3
	}
	res.Status = "FREE"
	res.OpenMode = h.openMode
	h.release()
	writeJSON(out, res)
	printJSON(res)
	return 0
}

func cmdHold(args []string) int {
	if len(args) < 1 {
		fmt.Fprintln(os.Stderr, "hold <dir> [--seconds N] [--ready file] [--release file] [--out file]")
		return 3
	}
	dir := args[0]
	seconds := 30
	ready, release, out := "", "", ""
	for i := 1; i < len(args); i++ {
		switch args[i] {
		case "--seconds":
			if i+1 < len(args) {
				seconds, _ = strconv.Atoi(args[i+1])
				i++
			}
		case "--ready":
			if i+1 < len(args) {
				ready = args[i+1]
				i++
			}
		case "--release":
			if i+1 < len(args) {
				release = args[i+1]
				i++
			}
		case "--out":
			if i+1 < len(args) {
				out = args[i+1]
				i++
			}
		}
	}
	if seconds < 1 {
		seconds = 1
	}
	h, err := acquireLock(dir)
	res := LockResult{Dir: dir, Timestamp: now(), Identity: identity(), Seconds: seconds}
	if err != nil {
		res.Status = "BUSY"
		if !isBusy(err) {
			res.Status = "ERR"
		}
		res.Detail = err.Error()
		// Publish failure on the ready path too so the orchestrator does not wait for timeout.
		writeJSON(ready, res)
		writeJSON(out, res)
		if res.Status == "BUSY" {
			return 2
		}
		return 3
	}
	res.Status = "LOCKED"
	res.OpenMode = h.openMode
	writeJSON(ready, res)
	deadline := time.Now().Add(time.Duration(seconds) * time.Second)
	for {
		if release != "" {
			if _, err := os.Stat(release); err == nil {
				break
			}
		}
		if time.Now().After(deadline) {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	h.release()
	res.Status = "RELEASED"
	res.ReleasedAt = now()
	writeJSON(out, res)
	return 0
}

func cmdRun(args []string) int {
	out := ""
	timeoutSec := 600
	i := 0
	for i < len(args) {
		switch args[i] {
		case "--out":
			if i+1 < len(args) {
				out = args[i+1]
				i += 2
				continue
			}
		case "--timeout":
			if i+1 < len(args) {
				timeoutSec, _ = strconv.Atoi(args[i+1])
				i += 2
				continue
			}
		}
		if args[i] == "--" {
			i++
		}
		break
	}
	if i >= len(args) {
		fmt.Fprintln(os.Stderr, "run --out file [--timeout N] -- <exe> [args...]")
		return 3
	}
	exe := args[i]
	childArgs := args[i+1:]
	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(timeoutSec)*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, exe, childArgs...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	start := time.Now()
	err := cmd.Run()
	res := RunResult{
		Exe:        exe,
		Args:       childArgs,
		Stdout:     stdout.String(),
		Stderr:     stderr.String(),
		DurationMs: time.Since(start).Milliseconds(),
		Identity:   identity(),
		Timestamp:  now(),
		Status:     "EXITED",
	}
	if ctx.Err() == context.DeadlineExceeded {
		res.TimedOut = true
		res.ExitCode = 124
		res.Status = "TIMEOUT"
		res.Detail = "timed out"
	} else if err != nil {
		var ee *exec.ExitError
		if errors.As(err, &ee) {
			res.ExitCode = ee.ExitCode()
		} else {
			res.ExitCode = -1
			res.Status = "START_ERROR"
			res.Detail = err.Error()
		}
	}
	writeJSON(out, res)
	printJSON(res)
	if res.ExitCode >= 0 && res.ExitCode <= 255 {
		return res.ExitCode
	}
	return 1
}

func cmdLaunch(args []string) int {
	pidfile := ""
	envs := []string{}
	keepAlive := false
	i := 0
	for i < len(args) {
		switch args[i] {
		case "--keep-alive":
			keepAlive = true
			i++
			continue
		case "--pidfile":
			if i+1 < len(args) {
				pidfile = args[i+1]
				i += 2
				continue
			}
		case "--env":
			if i+1 < len(args) {
				envs = append(envs, args[i+1])
				i += 2
				continue
			}
		}
		if args[i] == "--" {
			i++
		}
		break
	}
	if i >= len(args) {
		fmt.Fprintln(os.Stderr, "launch --pidfile file [--env KEY=VALUE]... -- <exe> [args...]")
		return 3
	}
	exe := args[i]
	childArgs := args[i+1:]
	cmd := exec.Command(exe, childArgs...)
	cmd.Env = append(os.Environ(), envs...)
	res := LaunchResult{Exe: exe, Args: childArgs, Identity: identity(), Timestamp: now()}
	if err := cmd.Start(); err != nil {
		res.Status = "ERROR"
		res.Detail = err.Error()
		writeJSON(pidfile, res)
		printJSON(res)
		return 1
	}
	res.Status = "STARTED"
	res.PID = cmd.Process.Pid
	writeJSON(pidfile, res)
	printJSON(res)
	if keepAlive {
		// Keep the Task Scheduler task Running while the GUI is alive so the
		// scheduler cannot treat the task as finished and clean up descendants.
		err := cmd.Wait()
		if err != nil {
			var ee *exec.ExitError
			if errors.As(err, &ee) {
				return ee.ExitCode()
			}
			return 1
		}
		return 0
	}
	_ = cmd.Process.Release()
	return 0
}

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: lockhelper <probe|hold|run|launch> ...")
		os.Exit(3)
	}
	code := 3
	switch os.Args[1] {
	case "probe":
		code = cmdProbe(os.Args[2:])
	case "hold":
		code = cmdHold(os.Args[2:])
	case "run":
		code = cmdRun(os.Args[2:])
	case "launch":
		code = cmdLaunch(os.Args[2:])
	default:
		fmt.Fprintln(os.Stderr, "unknown subcommand:", os.Args[1])
	}
	os.Exit(code)
}
