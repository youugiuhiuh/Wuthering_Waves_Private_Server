package hosts

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestDecodeHosts(t *testing.T) {
	text, nl, err := DecodeHosts([]byte("127.0.0.1 localhost\r\n"))
	if err != nil || nl != "\r\n" || !strings.Contains(text, "localhost") {
		t.Fatal(text, nl, err)
	}
	if _, _, err := DecodeHosts([]byte{0xff, 0xfe, 'x', 0}); err == nil {
		t.Fatal("utf16 should fail")
	}
}

func TestReplaceBlockIdempotent(t *testing.T) {
	base := "127.0.0.1 localhost\n::1 localhost\n"
	out := ReplaceBlock(base, map[string]string{"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"}, "")
	if !strings.HasPrefix(out, base) || strings.Count(out, BeginMark) != 1 {
		t.Fatal(out)
	}
	if strings.Index(out, "203.0.113.1 a.example.com") > strings.Index(out, "203.0.113.2 b.example.com") {
		t.Fatal("order")
	}
	if ReplaceBlock(out, map[string]string{"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"}, "") != out {
		t.Fatal("not idempotent")
	}
	if ip, ok, err := ReadManagedIP(out, "a.example.com"); err != nil || !ok || ip != "203.0.113.1" {
		t.Fatal(ip, ok, err)
	}
	if ReplaceBlock(out, map[string]string{}, "") != base {
		t.Fatal("remove block")
	}
	crlf := ReplaceBlock("127.0.0.1 localhost\r\n", map[string]string{"a.example.com": "203.0.113.1"}, "\r\n")
	if !strings.Contains(crlf, "\r\n") || strings.Contains(strings.ReplaceAll(crlf, "\r\n", ""), "\n") {
		t.Fatal("crlf")
	}
}

func TestValidateConflicts(t *testing.T) {
	bad := []string{
		BeginMark + "\n203.0.113.1 a.example.com\n",
		EndMark + "\n",
		BeginMark + "\n" + BeginMark + "\n" + EndMark + "\n",
		BeginMark + "\n203.0.113.1 a.example.com\n" + EndMark + "\n" + EndMark + "\n",
		"203.0.113.1 a.example.com b.example.com\n",
		"203.0.113.1 a.example.com\n",
		"2001:db8::1 a.example.com\n",
		"# OtherTool BEGIN\n203.0.113.1 a.example.com\n# OtherTool END\n",
	}
	for i, text := range bad {
		if _, err := ValidateExisting(text, []string{"a.example.com"}); err == nil {
			t.Fatalf("case %d should fail: %q", i, text)
		}
	}
	text := "127.0.0.1 localhost\n" + ReplaceBlock("", map[string]string{"a.example.com": "203.0.113.1"}, "")
	if got, err := ValidateExisting(text, []string{"a.example.com"}); err != nil || got["a.example.com"] != "203.0.113.1" {
		t.Fatal(got, err)
	}
	if _, err := ValidateExisting(BeginMark+"\n203.0.113.1 a.example.com\n"+EndMark+"\n127.0.0.1 localhost\n", []string{"a.example.com"}); err == nil {
		t.Fatal("block not at end should fail")
	}
}

func TestWriteRollback(t *testing.T) {
	dir := t.TempDir()
	hp := filepath.Join(dir, "hosts")
	bp := filepath.Join(dir, "hosts.backup")
	original := "127.0.0.1 localhost\n"
	if err := os.WriteFile(hp, []byte(original), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := WriteHosts(map[string]string{"a.example.com": "203.0.113.1"}, hp, bp, []string{"a.example.com"}); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(hp); !strings.Contains(string(b), "203.0.113.1 a.example.com") {
		t.Fatal(string(b))
	}
	if b, _ := os.ReadFile(bp); string(b) != original {
		t.Fatal("backup")
	}
	if err := RollbackHosts(hp, bp); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(hp); string(b) != original {
		t.Fatal("rollback")
	}
	if err := RollbackHosts(hp, filepath.Join(dir, "missing")); err == nil {
		t.Fatal("missing backup")
	}
	if err := os.WriteFile(bp, []byte{0xff, 0xfe, 0}, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := RollbackHosts(hp, bp); err == nil {
		t.Fatal("bad backup")
	}
}

func TestWriteBOM(t *testing.T) {
	dir := t.TempDir()
	hp := filepath.Join(dir, "hosts")
	bp := filepath.Join(dir, "hosts.backup")
	if err := os.WriteFile(hp, []byte("\xef\xbb\xbf127.0.0.1 localhost\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := WriteHosts(map[string]string{"a.example.com": "203.0.113.1"}, hp, bp, []string{"a.example.com"}); err != nil {
		t.Fatal(err)
	}
	raw, _ := os.ReadFile(hp)
	if len(raw) < 3 || raw[0] != 0xef || raw[1] != 0xbb || raw[2] != 0xbf {
		t.Fatal("bom lost")
	}
}

func TestReadManagedEntries(t *testing.T) {
	text := ReplaceBlock("127.0.0.1 localhost\n", map[string]string{
		"b.example.com": "203.0.113.2",
		"a.example.com": "203.0.113.1",
	}, "")
	got, err := ReadManagedEntries(text)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got["a.example.com"] != "203.0.113.1" || got["b.example.com"] != "203.0.113.2" {
		t.Fatalf("got %v", got)
	}
	empty, err := ReadManagedEntries("127.0.0.1 localhost\n")
	if err != nil || len(empty) != 0 {
		t.Fatalf("empty=%v err=%v", empty, err)
	}
}
