//go:build linux

package netdirect

import (
	"errors"
	"fmt"

	"golang.org/x/sys/unix"
)

const (
	soBindToDevice  = 25
	soBindToIfindex = 62
)

func applyOutboundFD(fd uintptr, out Outbound) error {
	label := out.Interface
	if label == "" {
		label = fmt.Sprintf("index %d", out.Index)
	}
	if out.Index > 0 {
		err := unix.SetsockoptInt(int(fd), unix.SOL_SOCKET, soBindToIfindex, out.Index)
		if err == nil {
			return nil
		}
		if !errors.Is(err, unix.ENOPROTOOPT) && !errors.Is(err, unix.EINVAL) {
			return bindErrf("出站 socket 绑定到 %s（索引 %d）失败：%v", label, out.Index, err)
		}
	}
	if out.Interface == "" {
		return bindErrf("缺少 Linux 网卡名")
	}
	if err := unix.BindToDevice(int(fd), out.Interface); err != nil {
		return bindErrf("出站 socket 绑定到 %s 失败（Linux 需要 root/CAP_NET_RAW）：%v", out.Interface, err)
	}
	return nil
}
