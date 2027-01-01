//go:build windows

package netdirect

import "golang.org/x/sys/windows"

const ipUnicastIf = 31

func applyOutboundFD(fd uintptr, out Outbound) error {
	if out.Index == 0 {
		return bindErrf("缺少 Windows 网卡索引")
	}
	if err := windows.SetsockoptInt(windows.Handle(fd), windows.IPPROTO_IP, ipUnicastIf, int(WindowsUnicastIfValue(out.Index))); err != nil {
		return bindErrf("为 %s（%d）设置 IP_UNICAST_IF 失败：%v", out.Interface, out.Index, err)
	}
	return nil
}
