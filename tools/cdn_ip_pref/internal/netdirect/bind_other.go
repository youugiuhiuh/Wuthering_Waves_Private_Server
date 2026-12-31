//go:build !linux && !windows

package netdirect

func applyOutboundFD(_ uintptr, out Outbound) error {
	return bindErrf("outbound bind unsupported on this platform (%s)", out.Interface)
}
