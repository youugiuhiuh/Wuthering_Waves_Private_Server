package netdirect

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

const route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n" +
	"tun0\t00000000\t00000000\t0001\t0\t0\t10\t00000000\t0\t0\t0\n" +
	"eth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n" +
	"wg0\t00000000\t00000000\t0003\t0\t0\t20\t00000000\t0\t0\t0\n" +
	"wlan0\t00000000\t0100A8C0\t0003\t0\t0\t200\t00000000\t0\t0\t0\n"

func TestLinuxDefaultInterface(t *testing.T) {
	if got, ok := LinuxDefaultInterface(route); !ok || got != "eth0" {
		t.Fatal(got, ok)
	}
	onlyTun := ""
	for _, l := range strings.Split(route, "\n") {
		if strings.Contains(l, "tun0") || strings.Contains(l, "wg0") {
			onlyTun += l + "\n"
		}
	}
	if _, ok := LinuxDefaultInterface(onlyTun); ok {
		t.Fatal("只有 tun 接口时应当报错")
	}
	tie := route + "eth1\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
	if _, ok := LinuxDefaultInterface(tie); ok {
		t.Fatal("并列时应当报错")
	}
}

func TestWindowsSelectionAndOption(t *testing.T) {
	out := SelectWindowsInterface([]WinRoute{{Index: 50, Alias: "Mihomo", Metric: 1}, {Index: 10, Alias: "Ethernet", Metric: 25}, {Index: 11, Alias: "Wintun", Metric: 0}})
	if out == nil || out.Index != 10 {
		t.Fatalf("%+v", out)
	}
	if WindowsUnicastIfValue(10) != 0x0A000000 {
		t.Fatalf("%x", uint32(WindowsUnicastIfValue(10)))
	}
}

func TestResolveOutbound(t *testing.T) {
	if runtime.GOOS == "linux" {
		if _, err := ResolveOutbound("lo", "linux"); err == nil {
			t.Fatal("loopback 不能被当作物理直连网卡")
		}
	}
	if _, err := ResolveOutbound("", "darwin"); err == nil {
		t.Fatal("darwin 平台应当报错")
	}
	if out, err := ResolveOutbound("42", "windows"); err != nil || out.Index != 42 {
		t.Fatal(out, err)
	}
}

func TestLinuxPhysicalInterfaceClassification(t *testing.T) {
	root := t.TempDir()
	put := func(name string, files map[string]string) {
		t.Helper()
		dir := filepath.Join(root, name)
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		for file, content := range files {
			p := filepath.Join(dir, file)
			if content == "" && (file == "device" || file == "tun_flags" || file == "bridge") {
				if err := os.MkdirAll(p, 0o755); err != nil {
					t.Fatal(err)
				}
				continue
			}
			if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
		}
	}
	put("enp7s0", map[string]string{"type": "1\n", "flags": "0x1003\n", "device": ""})
	put("ppp0", map[string]string{"type": "512\n", "flags": "0x1011\n"})
	put("singbox_tun", map[string]string{"type": "65534\n", "flags": "0x1091\n", "tun_flags": ""})
	put("wg0", map[string]string{"type": "65534\n", "flags": "0x1091\n"})
	put("lxcbr0", map[string]string{"type": "1\n", "flags": "0x1003\n", "bridge": ""})
	put("veth0", map[string]string{"type": "1\n", "flags": "0x1003\n"})
	put("lo", map[string]string{"type": "772\n", "flags": "0x9\n"})
	put("eth_down", map[string]string{"type": "1\n", "flags": "0x1002\n", "device": ""})
	put("p2p", map[string]string{"type": "1\n", "flags": "0x1013\n", "device": ""})

	cases := map[string]bool{
		"enp7s0": true, "ppp0": true, "singbox_tun": false, "wg0": false,
		"lxcbr0": false, "veth0": false, "lo": false, "eth_down": false, "p2p": false,
	}
	for name, want := range cases {
		if got := isPhysicalLinuxInterfaceAt(root, name); got != want {
			t.Errorf("%s: got %v, want %v", name, got, want)
		}
	}
	if isPhysicalLinuxInterfaceAt(root, "../enp7s0") {
		t.Fatal("路径名不能通过检查")
	}
}

func TestLinuxDefaultInterfaceSkipsTunnelByStructure(t *testing.T) {
	root := t.TempDir()
	for name, files := range map[string]map[string]string{
		"eth0":        {"type": "1\n", "flags": "0x1003\n", "device": ""},
		"singbox_tun": {"type": "65534\n", "flags": "0x1091\n", "tun_flags": ""},
	} {
		dir := filepath.Join(root, name)
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		for file, content := range files {
			p := filepath.Join(dir, file)
			if content == "" {
				if err := os.MkdirAll(p, 0o755); err != nil {
					t.Fatal(err)
				}
				continue
			}
			if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
		}
	}
	text := "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n" +
		"singbox_tun\t00000000\t00000000\t0003\t0\t0\t1\t00000000\t0\t0\t0\n" +
		"eth0\t00000000\t0102A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
	got, ok := linuxDefaultInterface(text, func(name string) bool {
		return !linuxNameExcluded(name) && isPhysicalLinuxInterfaceAt(root, name)
	})
	if !ok || got != "eth0" {
		t.Fatalf("got %q ok=%v, want eth0", got, ok)
	}
}

func TestInvalidInterfaceIsDirectBindError(t *testing.T) {
	out := Outbound{Interface: "definitely_not_a_real_iface0"}
	_, err := openTLS("203.0.113.10", 443, "example.com", &out, 500*time.Millisecond)
	if err == nil {
		t.Fatal("应当返回绑定错误")
	}
	var dbe *DirectBindError
	if !errors.As(err, &dbe) {
		t.Fatalf("应当返回 DirectBindError，实际 %T %v", err, err)
	}
}
