//go:build !linux && !windows

package netdirect

func applyOutboundFD(_ uintptr, out Outbound) error {
	return bindErrf("当前平台不支持出站绑定（%s）", out.Interface)
}
