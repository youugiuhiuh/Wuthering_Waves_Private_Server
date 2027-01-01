//go:build linux

package netdirect

import "golang.org/x/sys/unix"

const soBindToDevice = 25

func applyOutboundFD(fd uintptr, out Outbound) error {
	if out.Interface == "" {
		return bindErrf("缺少 Linux 网卡名")
	}
	if err := unix.SetsockoptString(int(fd), unix.SOL_SOCKET, soBindToDevice, out.Interface); err != nil {
		return bindErrf("出站 socket 绑定到 %s 失败（Linux 需要 root/CAP_NET_RAW）：%v", out.Interface, err)
	}
	return nil
}
