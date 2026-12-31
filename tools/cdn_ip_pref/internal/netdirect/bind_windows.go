//go:build windows

package netdirect

import "golang.org/x/sys/windows"

const ipUnicastIf = 31

func applyOutboundFD(fd uintptr, out Outbound) error {
	if out.Index == 0 {
		return bindErrf("missing Windows interface index")
	}
	if err := windows.SetsockoptInt(windows.Handle(fd), windows.IPPROTO_IP, ipUnicastIf, int(WindowsUnicastIfValue(out.Index))); err != nil {
		return bindErrf("failed to set IP_UNICAST_IF for %s (%d): %v", out.Interface, out.Index, err)
	}
	return nil
}
