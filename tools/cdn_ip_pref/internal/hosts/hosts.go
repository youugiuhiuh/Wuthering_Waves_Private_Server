package hosts

import (
	"bytes"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"unicode/utf8"
)

const (
	BeginMark = "# >>> cdn-ip-pref begin"
	EndMark   = "# <<< cdn-ip-pref end <<<"
)

type HostsError struct{ Msg string }

func (e *HostsError) Error() string { return e.Msg }

func errf(format string, args ...any) error { return &HostsError{Msg: fmt.Sprintf(format, args...)} }

func SystemHostsPath() string {
	if runtime.GOOS == "windows" {
		root := os.Getenv("SystemRoot")
		if root == "" {
			root = `C:\Windows`
		}
		return filepath.Join(root, "System32", "drivers", "etc", "hosts")
	}
	return "/etc/hosts"
}

func DecodeHosts(raw []byte) (string, string, error) {
	if bytes.HasPrefix(raw, []byte{0xff, 0xfe}) || bytes.HasPrefix(raw, []byte{0xfe, 0xff}) {
		return "", "", errf("不支持 UTF-16 编码的 hosts 文件")
	}
	if bytes.Contains(raw, []byte{0}) {
		return "", "", errf("hosts 文件看起来是二进制或 UTF-16，拒绝修改")
	}
	data := raw
	if bytes.HasPrefix(raw, []byte{0xef, 0xbb, 0xbf}) {
		data = raw[3:]
	}
	if !utf8.Valid(data) {
		return "", "", errf("hosts 文件不是 UTF-8/ASCII 编码")
	}
	text := string(data)
	nl := "\n"
	if strings.Contains(text, "\r\n") {
		nl = "\r\n"
	}
	return text, nl, nil
}

func splitLines(text string) []string {
	text = strings.ReplaceAll(text, "\r\n", "\n")
	return strings.Split(text, "\n")
}

func stripBlockLines(lines []string) ([]string, []string, error) {
	var begins, ends []int
	for i, l := range lines {
		if strings.TrimSpace(l) == BeginMark {
			begins = append(begins, i)
		}
		if strings.TrimSpace(l) == EndMark {
			ends = append(ends, i)
		}
	}
	if len(begins) == 0 && len(ends) == 0 {
		return lines, nil, nil
	}
	if len(begins) != 1 || len(ends) != 1 {
		return nil, nil, errf("受管区块的起止标记不配对")
	}
	b, e := begins[0], ends[0]
	if b > e {
		return nil, nil, errf("受管区块的结束标记出现在起始标记之前")
	}
	for _, l := range lines[e+1:] {
		if strings.TrimSpace(l) != "" {
			return nil, nil, errf("受管区块必须位于 hosts 文件末尾")
		}
	}
	outside := append(append([]string{}, lines[:b]...), lines[e+1:]...)
	return outside, lines[b+1 : e], nil
}

var otherBegin = regexp.MustCompile(`^\s*#.*\b(?i:begin)\b`)
var otherEnd = regexp.MustCompile(`^\s*#.*\b(?i:end)\b`)

func ValidateExisting(text string, managedDomains []string) (map[string]string, error) {
	lines := splitLines(text)
	outside, block, err := stripBlockLines(lines)
	if err != nil {
		return nil, err
	}
	managed := map[string]string{}
	for _, line := range block {
		s := strings.TrimSpace(line)
		if s == "" || strings.HasPrefix(s, "#") {
			continue
		}
		parts := strings.Fields(s)
		if len(parts) != 2 {
			return nil, errf("受管区块中的行不合法：%q", line)
		}
		ip := net.ParseIP(parts[0])
		if ip == nil || ip.To4() == nil {
			return nil, errf("受管区块中的 IPv4 不合法：%s", parts[0])
		}
		managed[strings.ToLower(parts[1])] = parts[0]
	}
	domains := map[string]bool{}
	for _, d := range managedDomains {
		domains[strings.ToLower(d)] = true
	}
	inOther := false
	for lineno, line := range outside {
		s := strings.TrimSpace(line)
		if otherBegin.MatchString(s) && !strings.Contains(s, BeginMark) && !strings.Contains(s, "cdn-ip-pref") {
			inOther = true
			continue
		}
		if otherEnd.MatchString(s) && !strings.Contains(s, EndMark) && !strings.Contains(s, "cdn-ip-pref") {
			inOther = false
			continue
		}
		if s == "" || strings.HasPrefix(s, "#") {
			continue
		}
		if idx := strings.Index(s, "#"); idx >= 0 {
			s = strings.TrimSpace(s[:idx])
		}
		if s == "" {
			continue
		}
		parts := strings.Fields(s)
		if len(parts) < 2 {
			continue
		}
		hit := false
		for _, h := range parts[1:] {
			if domains[strings.ToLower(h)] {
				hit = true
				break
			}
		}
		if !hit {
			continue
		}
		if inOther {
			return nil, errf("第 %d 行存在其他工具的区块，且包含受保护域名", lineno+1)
		}
		if strings.Contains(parts[0], ":") {
			return nil, errf("第 %d 行存在受保护域名的 IPv6 映射", lineno+1)
		}
		if len(parts) > 2 {
			return nil, errf("第 %d 行存在受保护域名的多别名映射", lineno+1)
		}
		return nil, errf("第 %d 行在受管区块之外已有受保护域名的映射", lineno+1)
	}
	return managed, nil
}

func ReplaceBlock(text string, entries map[string]string, newline string) string {
	if newline == "" {
		newline = "\n"
		if strings.Contains(text, "\r\n") {
			newline = "\r\n"
		}
	}
	lines := splitLines(text)
	outside, _, _ := stripBlockLines(lines)
	for len(outside) > 0 && strings.TrimSpace(outside[len(outside)-1]) == "" {
		outside = outside[:len(outside)-1]
	}
	var b strings.Builder
	if len(outside) > 0 {
		b.WriteString(strings.Join(outside, "\n"))
		b.WriteString(newline)
	}
	if len(entries) > 0 {
		keys := make([]string, 0, len(entries))
		for k := range entries {
			keys = append(keys, k)
		}
		// simple deterministic sort
		for i := 1; i < len(keys); i++ {
			for j := i; j > 0 && keys[j] < keys[j-1]; j-- {
				keys[j], keys[j-1] = keys[j-1], keys[j]
			}
		}
		b.WriteString(BeginMark + newline)
		for _, d := range keys {
			b.WriteString(entries[d] + " " + d + newline)
		}
		b.WriteString(EndMark + newline)
	}
	// normalize newlines to requested style (outside join used \n)
	res := b.String()
	if newline == "\r\n" {
		res = strings.ReplaceAll(strings.ReplaceAll(res, "\r\n", "\n"), "\n", "\r\n")
	} else {
		res = strings.ReplaceAll(res, "\r\n", "\n")
	}
	return res
}

func ReadManagedIP(text, domain string) (string, bool, error) {
	lines := splitLines(text)
	var begins, ends []int
	for i, l := range lines {
		if strings.TrimSpace(l) == BeginMark {
			begins = append(begins, i)
		}
		if strings.TrimSpace(l) == EndMark {
			ends = append(ends, i)
		}
	}
	if len(begins) == 0 && len(ends) == 0 {
		return "", false, nil
	}
	if len(begins) != 1 || len(ends) != 1 || begins[0] > ends[0] {
		return "", false, errf("受管区块的起止标记不配对")
	}
	for _, line := range lines[begins[0]+1 : ends[0]] {
		parts := strings.Fields(line)
		if len(parts) == 2 && strings.EqualFold(parts[1], domain) {
			return parts[0], true, nil
		}
	}
	return "", false, nil
}

// ReadManagedEntries returns all domain -> IPv4 entries inside the managed block.
func ReadManagedEntries(text string) (map[string]string, error) {
	lines := splitLines(text)
	_, block, err := stripBlockLines(lines)
	if err != nil {
		return nil, err
	}
	out := map[string]string{}
	for _, line := range block {
		s := strings.TrimSpace(line)
		if s == "" || strings.HasPrefix(s, "#") {
			continue
		}
		parts := strings.Fields(s)
		if len(parts) != 2 {
			return nil, errf("受管区块中的行不合法：%q", line)
		}
		ip := net.ParseIP(parts[0])
		if ip == nil || ip.To4() == nil {
			return nil, errf("受管区块中的 IPv4 不合法：%s", parts[0])
		}
		out[strings.ToLower(parts[1])] = parts[0]
	}
	return out, nil
}

func BackupHosts(hostsPath, backupPath string) error {
	if err := os.MkdirAll(filepath.Dir(backupPath), 0o755); err != nil {
		return err
	}
	raw, err := os.ReadFile(hostsPath)
	if errors.Is(err, os.ErrNotExist) {
		return os.WriteFile(backupPath, []byte{}, 0o600)
	}
	if err != nil {
		return err
	}
	return os.WriteFile(backupPath, raw, 0o600)
}

func atomicWrite(path string, data []byte, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(path), ".cdn-ip-pref-hosts.*")
	if err != nil {
		return err
	}
	name := tmp.Name()
	defer os.Remove(name)
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if mode != 0 {
		_ = os.Chmod(name, mode)
	}
	return os.Rename(name, path)
}

func WriteHosts(entries map[string]string, hostsPath, backupPath string, protectedDomains []string) error {
	if len(protectedDomains) == 0 {
		for d := range entries {
			protectedDomains = append(protectedDomains, d)
		}
	}
	raw, err := os.ReadFile(hostsPath)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return errf("无法读取 hosts %s：%v", hostsPath, err)
	}
	if err != nil {
		raw = nil
	}
	text, nl, err := DecodeHosts(raw)
	if err != nil {
		return errf("%v", err)
	}
	if raw != nil {
		if _, err := ValidateExisting(text, protectedDomains); err != nil {
			return err
		}
	}
	newText := ReplaceBlock(text, entries, nl)
	newRaw := []byte(newText)
	if bytes.HasPrefix(raw, []byte{0xef, 0xbb, 0xbf}) {
		newRaw = append([]byte{0xef, 0xbb, 0xbf}, newRaw...)
	}
	if bytes.Equal(newRaw, raw) {
		return nil
	}
	if err := BackupHosts(hostsPath, backupPath); err != nil {
		return errf("备份 hosts 失败：%v", err)
	}
	var mode os.FileMode
	if st, err := os.Stat(hostsPath); err == nil {
		mode = st.Mode().Perm()
	}
	if err := atomicWrite(hostsPath, newRaw, mode); err != nil {
		return errf("无法写入 hosts %s：%v（需要 root/管理员权限）", hostsPath, err)
	}
	check, err := os.ReadFile(hostsPath)
	if err != nil || !bytes.Equal(check, newRaw) {
		if len(raw) > 0 {
			_ = atomicWrite(hostsPath, raw, mode)
		}
		return errf("hosts 写回后校验失败")
	}
	return nil
}

func RollbackHosts(hostsPath, backupPath string) error {
	raw, err := os.ReadFile(backupPath)
	if errors.Is(err, os.ErrNotExist) {
		return errf("找不到 hosts 备份：%s", backupPath)
	}
	if err != nil {
		return err
	}
	if _, _, err := DecodeHosts(raw); err != nil {
		return errf("hosts 备份无效：%v", err)
	}
	var mode os.FileMode
	if st, err := os.Stat(hostsPath); err == nil {
		mode = st.Mode().Perm()
	}
	if err := atomicWrite(hostsPath, raw, mode); err != nil {
		return errf("无法回滚 hosts：%v", err)
	}
	check, err := os.ReadFile(hostsPath)
	if err != nil || !bytes.Equal(check, raw) {
		return errf("回滚后校验失败")
	}
	return nil
}

func FlushDNS() {
	if runtime.GOOS == "windows" {
		_ = exec.Command("ipconfig", "/flushdns").Run()
		return
	}
	if runtime.GOOS == "linux" {
		for _, args := range [][]string{{"resolvectl", "flush-caches"}, {"systemd-resolve", "--flush-caches"}} {
			if err := exec.Command(args[0], args[1:]...).Run(); err == nil {
				return
			}
		}
	}
}
