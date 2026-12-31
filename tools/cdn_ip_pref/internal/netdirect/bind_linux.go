//go:build linux

package netdirect

import "golang.org/x/sys/unix"

const soBindToDevice = 25

func applyOutboundFD(fd uintptr, out Outbound) error {
	if out.Interface == "" {
		return bindErrf("missing Linux interface name")
	}
	if err := unix.SetsockoptString(int(fd), unix.SOL_SOCKET, soBindToDevice, out.Interface); err != nil {
		return bindErrf("failed to bind outbound socket to %s (Linux needs root/CAP_NET_RAW): %v", out.Interface, err)
	}
	return nil
}
