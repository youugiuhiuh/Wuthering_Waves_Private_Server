//go:build linux

package netdirect

import (
	"net"
	"testing"

	"golang.org/x/sys/unix"
)

func TestApplyOutboundFDUsesInterfaceIndex(t *testing.T) {
	iface, err := net.InterfaceByName("lo")
	if err != nil {
		t.Fatal(err)
	}
	fd, err := unix.Socket(unix.AF_INET, unix.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Close(fd)
	if err := applyOutboundFD(uintptr(fd), Outbound{Interface: "lo", Index: iface.Index}); err != nil {
		t.Fatalf("applyOutboundFD: %v", err)
	}
	got, err := unix.GetsockoptInt(fd, unix.SOL_SOCKET, 62)
	if err != nil {
		t.Fatal(err)
	}
	if got != iface.Index {
		t.Fatalf("SO_BINDTOIFINDEX=%d, want %d", got, iface.Index)
	}
}
