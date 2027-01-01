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
		t.Fatal("UTF-16 编码应当报错")
	}
}

func TestReplaceBlockIdempotent(t *testing.T) {
	base := "127.0.0.1 localhost\n::1 localhost\n"
	out := ReplaceBlock(base, map[string]string{"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"}, "")
	if !strings.HasPrefix(out, base) || strings.Count(out, BeginMark) != 1 {
		t.Fatal(out)
	}
	if strings.Index(out, "203.0.113.1 a.example.com") > strings.Index(out, "203.0.113.2 b.example.com") {
		t.Fatal("顺序不对")
	}
	if ReplaceBlock(out, map[string]string{"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"}, "") != out {
		t.Fatal("不幂等")
	}
	if ip, ok, err := ReadManagedIP(out, "a.example.com"); err != nil || !ok || ip != "203.0.113.1" {
		t.Fatal(ip, ok, err)
	}
	if ReplaceBlock(out, map[string]string{}, "") != base {
		t.Fatal("受管区块未移除")
	}
	crlf := ReplaceBlock("127.0.0.1 localhost\r\n", map[string]string{"a.example.com": "203.0.113.1"}, "\r\n")
	if !strings.Contains(crlf, "\r\n") || strings.Contains(strings.ReplaceAll(crlf, "\r\n", ""), "\n") {
		t.Fatal("CRLF 换行未保留")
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
			t.Fatalf("用例 %d 应当报错：%q", i, text)
		}
	}
	text := "127.0.0.1 localhost\n" + ReplaceBlock("", map[string]string{"a.example.com": "203.0.113.1"}, "")
	if got, err := ValidateExisting(text, []string{"a.example.com"}); err != nil || got["a.example.com"] != "203.0.113.1" {
		t.Fatal(got, err)
	}
	if _, err := ValidateExisting(BeginMark+"\n203.0.113.1 a.example.com\n"+EndMark+"\n127.0.0.1 localhost\n", []string{"a.example.com"}); err == nil {
		t.Fatal("受管区块不在末尾时应当报错")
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
		t.Fatal("备份内容不对")
	}
	if err := RollbackHosts(hp, bp); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(hp); string(b) != original {
		t.Fatal("回滚结果不对")
	}
	if err := RollbackHosts(hp, filepath.Join(dir, "missing")); err == nil {
		t.Fatal("备份缺失时应当报错")
	}
	if err := os.WriteFile(bp, []byte{0xff, 0xfe, 0}, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := RollbackHosts(hp, bp); err == nil {
		t.Fatal("损坏的备份应当报错")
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
		t.Fatal("BOM 丢失")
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
		t.Fatalf("实际 %v", got)
	}
	empty, err := ReadManagedEntries("127.0.0.1 localhost\n")
	if err != nil || len(empty) != 0 {
		t.Fatalf("空结果=%v 错误=%v", empty, err)
	}
}
