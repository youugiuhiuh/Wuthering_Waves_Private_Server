package elevate

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestExecuteApplyRollbackAndResult(t *testing.T) {
	dir := t.TempDir()
	hp := filepath.Join(dir, "hosts")
	bp := filepath.Join(dir, "hosts.backup")
	if err := os.WriteFile(hp, []byte("127.0.0.1 localhost\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	action := Action{
		Mode:       "apply",
		Entries:    map[string]string{"a.example.com": "203.0.113.1"},
		Protected:  []string{"a.example.com"},
		HostsPath:  hp,
		BackupPath: bp,
	}
	if err := Execute(action); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(hp); string(b) == "127.0.0.1 localhost\n" {
		t.Fatal("hosts not updated")
	}
	if err := Execute(Action{Mode: "rollback", HostsPath: hp, BackupPath: bp}); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(hp); string(b) != "127.0.0.1 localhost\n" {
		t.Fatal("not rolled back")
	}
	if err := Execute(Action{Mode: "bad", HostsPath: hp}); err == nil {
		t.Fatal("bad mode should error")
	}
	rp := filepath.Join(dir, "res.json")
	if err := WriteResult(rp, errors.New("boom")); err != nil {
		t.Fatal(err)
	}
	res, err := ReadResult(rp)
	if err != nil || res.OK || res.Error != "boom" {
		t.Fatalf("%+v %v", res, err)
	}
	if err := WriteResult(rp, nil); err != nil {
		t.Fatal(err)
	}
	res, err = ReadResult(rp)
	if err != nil || !res.OK {
		t.Fatalf("%+v %v", res, err)
	}
}
