package elevate

import (
	"encoding/json"
	"fmt"
	"os"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/hosts"
)

type Action struct {
	Mode       string            `json:"mode"`
	Entries    map[string]string `json:"entries"`
	Protected  []string          `json:"protected"`
	HostsPath  string            `json:"hosts_path"`
	BackupPath string            `json:"backup_path"`
}

type Result struct {
	OK    bool   `json:"ok"`
	Error string `json:"error"`
}

func Execute(a Action) error {
	switch a.Mode {
	case "apply":
		if err := hosts.WriteHosts(a.Entries, a.HostsPath, a.BackupPath, a.Protected); err != nil {
			return err
		}
	case "rollback":
		if err := hosts.RollbackHosts(a.HostsPath, a.BackupPath); err != nil {
			return err
		}
	default:
		return fmt.Errorf("unknown elevated mode: %s", a.Mode)
	}
	hosts.FlushDNS()
	return nil
}

func WriteResult(path string, err error) error {
	res := Result{OK: err == nil}
	if err != nil {
		res.Error = err.Error()
	}
	b, merr := json.Marshal(res)
	if merr != nil {
		return merr
	}
	if err := os.WriteFile(path, b, 0o644); err != nil {
		return err
	}
	// pkexec/UAC helper runs as root; ensure the normal-user GUI can read it.
	return os.Chmod(path, 0o644)
}

func ReadResult(path string) (Result, error) {
	var res Result
	b, err := os.ReadFile(path)
	if err != nil {
		return res, err
	}
	if err := json.Unmarshal(b, &res); err != nil {
		return res, err
	}
	return res, nil
}
