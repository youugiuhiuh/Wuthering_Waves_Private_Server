package netdirect

import (
	"errors"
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
		t.Fatal("only tun should fail")
	}
	tie := route + "eth1\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
	if _, ok := LinuxDefaultInterface(tie); ok {
		t.Fatal("tie should fail")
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
		if _, err := ResolveOutbound("lo", "linux"); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := ResolveOutbound("", "darwin"); err == nil {
		t.Fatal("darwin should error")
	}
	if out, err := ResolveOutbound("42", "windows"); err != nil || out.Index != 42 {
		t.Fatal(out, err)
	}
}

func TestInvalidInterfaceIsDirectBindError(t *testing.T) {
	out := Outbound{Interface: "definitely_not_a_real_iface0"}
	_, err := openTLS("203.0.113.10", 443, "example.com", &out, 500*time.Millisecond)
	if err == nil {
		t.Fatal("expected bind error")
	}
	var dbe *DirectBindError
	if !errors.As(err, &dbe) {
		t.Fatalf("expected DirectBindError, got %T %v", err, err)
	}
}
