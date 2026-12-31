package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/elevate"
)

// handleElevatedArgs runs the privileged helper mode and exits. Returns -1 for normal startup.
func handleElevatedArgs(args []string) int {
	if len(args) < 4 || args[1] != "--elevated-apply" {
		return -1
	}
	payloadPath, resultPath := args[2], args[3]
	raw, err := os.ReadFile(payloadPath)
	var action elevate.Action
	if err == nil {
		err = json.Unmarshal(raw, &action)
	}
	if err == nil {
		err = elevate.Execute(action)
	}
	if werr := elevate.WriteResult(resultPath, err); werr != nil {
		return 1
	}
	if err != nil {
		return 1
	}
	return 0
}

func isElevated() bool { return platformElevated() }

// runHostAction writes hosts/rollback through an elevated helper process and returns its result.
func runHostAction(action elevate.Action, payloadDir string) error {
	if isElevated() {
		return elevate.Execute(action)
	}
	if err := os.MkdirAll(payloadDir, 0o755); err != nil {
		return err
	}
	stamp := time.Now().UnixNano()
	payloadPath := filepath.Join(payloadDir, fmt.Sprintf(".hosts-elevate-%d.json", stamp))
	resultPath := payloadPath + ".result"
	defer os.Remove(payloadPath)
	defer os.Remove(resultPath)
	data, err := json.Marshal(action)
	if err != nil {
		return err
	}
	if err := os.WriteFile(payloadPath, data, 0o600); err != nil {
		return err
	}
	_ = os.Remove(resultPath)
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	if err := platformLaunchElevated(exe, payloadPath, resultPath); err != nil {
		return err
	}
	deadline := time.Now().Add(5 * time.Minute)
	for time.Now().Before(deadline) {
		res, rerr := elevate.ReadResult(resultPath)
		if rerr == nil {
			if !res.OK {
				if res.Error == "" {
					return errors.New("elevated helper failed")
				}
				return errors.New(res.Error)
			}
			return nil
		}
		if !errors.Is(rerr, os.ErrNotExist) {
			// partial write; retry shortly
			time.Sleep(100 * time.Millisecond)
			continue
		}
		time.Sleep(200 * time.Millisecond)
	}
	return errors.New("elevated helper timed out (elevation cancelled or no result)")
}
