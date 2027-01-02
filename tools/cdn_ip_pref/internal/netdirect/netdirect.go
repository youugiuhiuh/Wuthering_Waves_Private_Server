package netdirect

import (
	"bufio"
	"crypto/tls"
	"errors"
	"fmt"
	"io"
	"math/bits"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"
)

type DirectBindError struct{ Msg string }

func (e *DirectBindError) Error() string { return e.Msg }

func bindErrf(format string, args ...any) error {
	return &DirectBindError{Msg: fmt.Sprintf(format, args...)}
}

type Outbound struct {
	Interface string
	Index     int
}

type HttpResult struct {
	Status  int
	Headers map[string]string
	Body    []byte
	TTFBMs  float64
	TotalMs float64
}

type TraceResult struct {
	OK        bool
	LatencyMs float64
	Colo      string
	Error     string
}

type WinRoute struct {
	Index    int
	Alias    string
	Metric   int
	IfType   int
	Virtual  bool
	Hardware bool
	HasInfo  bool
}

var excludedPrefixes = []string{"lo", "tun", "utun", "wg", "sing", "tap", "docker", "veth", "br-", "zt"}
var winExcluded = []string{"tun", "utun", "wireguard", "wg", "sing", "mihomo", "clash", "v2ray", "tailscale", "warp", "loopback", "openvpn", "tap", "zerotier", "oray"}

func LinuxDefaultInterface(routeText string) (string, bool) {
	return linuxDefaultInterface(routeText, func(name string) bool {
		return !linuxNameExcluded(name)
	})
}

func linuxNameExcluded(name string) bool {
	low := strings.ToLower(name)
	for _, p := range excludedPrefixes {
		if strings.HasPrefix(low, p) {
			return true
		}
	}
	return false
}

func linuxDefaultInterface(routeText string, accept func(string) bool) (string, bool) {
	bestMetric := -1
	bestIface := ""
	tie := false
	for _, line := range strings.Split(routeText, "\n") {
		cols := strings.Fields(line)
		if len(cols) < 8 || cols[0] == "Iface" {
			continue
		}
		flags, err1 := strconv.ParseInt(cols[3], 16, 64)
		metric, err2 := strconv.Atoi(cols[6])
		if err1 != nil || err2 != nil {
			continue
		}
		if cols[1] != "00000000" || flags&0x2 == 0 {
			continue
		}
		if accept != nil && !accept(cols[0]) {
			continue
		}
		if bestMetric == -1 || metric < bestMetric {
			bestMetric = metric
			bestIface = cols[0]
			tie = false
		} else if metric == bestMetric && cols[0] != bestIface {
			tie = true
		}
	}
	if bestIface == "" || tie {
		return "", false
	}
	return bestIface, true
}

// isPhysicalLinuxInterfaceAt filters by sysfs device type rather than interface
// name, so any TUN/VPN/bridge/veth adapter is excluded even when its name is arbitrary.
func isPhysicalLinuxInterfaceAt(root, name string) bool {
	if name == "" || name == "." || name == ".." || strings.ContainsAny(name, `/\`) {
		return false
	}
	base := filepath.Join(root, name)
	rawType, err := os.ReadFile(filepath.Join(base, "type"))
	if err != nil {
		return false
	}
	ifType, err := strconv.Atoi(strings.TrimSpace(string(rawType)))
	if err != nil || ifType == 65534 || ifType == 772 { // ARPHRD_NONE, ARPHRD_LOOPBACK
		return false
	}
	if _, err := os.Stat(filepath.Join(base, "tun_flags")); err == nil {
		return false
	}
	if _, err := os.Stat(filepath.Join(base, "bridge")); err == nil {
		return false
	}
	rawFlags, err := os.ReadFile(filepath.Join(base, "flags"))
	if err != nil {
		return false
	}
	flags, err := strconv.ParseUint(strings.TrimSpace(string(rawFlags)), 0, 32)
	if err != nil || flags&0x1 == 0 || flags&0x8 != 0 { // IFF_UP, IFF_LOOPBACK
		return false
	}
	if ifType == 512 { // ARPHRD_PPP (PPPoE has no device symlink)
		return true
	}
	if flags&0x10 != 0 { // IFF_POINTOPOINT: tunnel unless physical PPP
		return false
	}
	if _, err := os.Stat(filepath.Join(base, "device")); err != nil {
		return false
	}
	return true
}

func SelectWindowsInterface(routes []WinRoute) *Outbound {
	var best *WinRoute
	for i := range routes {
		r := routes[i]
		if !windowsRouteAllowed(r) {
			continue
		}
		if best == nil || r.Metric < best.Metric {
			b := r
			best = &b
		}
	}
	if best == nil {
		return nil
	}
	return &Outbound{Interface: best.Alias, Index: best.Index}
}

func windowsRouteAllowed(r WinRoute) bool {
	low := strings.ToLower(r.Alias)
	for _, x := range winExcluded {
		if strings.Contains(low, x) {
			return false
		}
	}
	if !r.HasInfo {
		return true
	}
	if r.Virtual || !r.Hardware {
		return false
	}
	switch r.IfType {
	case 24, 53, 131: // loopback, propVirtual (Wintun/TAP), tunnel
		return false
	}
	return true
}

// powershell prefers PowerShell 7 (pwsh) and falls back to Windows PowerShell.
// The UTF-8 output encoding prefix keeps Chinese interface aliases readable on
// legacy Windows PowerShell 5.1, whose default stdout code page is GBK.
func powershell(cmd string) (string, error) {
	bin, err := exec.LookPath("pwsh")
	if err != nil {
		bin = "powershell"
	}
	full := "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; " + cmd
	out, err := exec.Command(bin, "-NoProfile", "-NonInteractive", "-Command", full).Output()
	if err != nil {
		return "", err
	}
	return strings.TrimSpace(string(out)), nil
}

func parseWindowsRoutes(out string) []WinRoute {
	var routes []WinRoute
	for _, line := range strings.Split(out, "\n") {
		parts := strings.Split(strings.TrimSpace(line), "|")
		if len(parts) != 7 {
			continue
		}
		idx, e1 := strconv.Atoi(strings.TrimSpace(parts[0]))
		rm, e2 := strconv.Atoi(strings.TrimSpace(parts[2]))
		im, e3 := strconv.Atoi(strings.TrimSpace(parts[3]))
		ifType, e4 := strconv.Atoi(strings.TrimSpace(parts[4]))
		virtual, e5 := strconv.ParseBool(strings.TrimSpace(parts[5]))
		hardware, e6 := strconv.ParseBool(strings.TrimSpace(parts[6]))
		if e1 != nil || e2 != nil || e3 != nil || e4 != nil || e5 != nil || e6 != nil {
			continue
		}
		routes = append(routes, WinRoute{
			Index: idx, Alias: strings.TrimSpace(parts[1]), Metric: rm + im,
			IfType: ifType, Virtual: virtual, Hardware: hardware, HasInfo: true,
		})
	}
	return routes
}

func windowsAutoInterface() *Outbound {
	cmd := `$adapters = @{}
Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetAdapter | ForEach-Object { $adapters[[int]$_.InterfaceIndex] = $_ }
Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | Sort-Object RouteMetric, InterfaceMetric | ForEach-Object {
  $idx = [int]$_.InterfaceIndex
  $a = $adapters[$idx]
  if ($a) { "$idx|$($_.InterfaceAlias)|$($_.RouteMetric)|$($_.InterfaceMetric)|$($a.InterfaceType)|$($a.Virtual)|$($a.HardwareInterface)" }
}`
	out, err := powershell(cmd)
	if err != nil {
		return nil
	}
	return SelectWindowsInterface(parseWindowsRoutes(out))
}

func windowsInterfaceInfo(index int) (WinRoute, error) {
	cmd := fmt.Sprintf(`$a = Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetAdapter | Where-Object { [int]$_.InterfaceIndex -eq %d } | Select-Object -First 1
if ($a) { "$([int]$a.InterfaceIndex)|$($a.Name)|0|0|$($a.InterfaceType)|$($a.Virtual)|$($a.HardwareInterface)" }`, index)
	out, err := powershell(cmd)
	if err != nil {
		return WinRoute{}, bindErrf("无法读取 Windows 网卡索引 %d 的信息：%v", index, err)
	}
	routes := parseWindowsRoutes(out)
	if len(routes) == 0 {
		return WinRoute{}, bindErrf("未知的 Windows 网卡索引：%d", index)
	}
	return routes[0], nil
}

func windowsInterfaceIndexByName(alias string) (int, error) {
	safe := strings.ReplaceAll(alias, "'", "''")
	out, err := powershell(fmt.Sprintf("(Get-NetAdapter -Name '%s').ifIndex", safe))
	if err != nil {
		return 0, bindErrf("无法解析 Windows 网卡 %s：%v", alias, err)
	}
	idx, err := strconv.Atoi(strings.TrimSpace(out))
	if err != nil {
		return 0, bindErrf("无法解析 Windows 网卡 %s", alias)
	}
	return idx, nil
}

func WindowsUnicastIfValue(index int) int32 {
	return int32(bits.ReverseBytes32(uint32(index)))
}

func ResolveOutbound(configured, platform string) (Outbound, error) {
	if platform == "" {
		platform = runtime.GOOS
	}
	configured = strings.TrimSpace(configured)
	switch {
	case strings.HasPrefix(platform, "linux"):
		if configured != "" {
			iface, err := net.InterfaceByName(configured)
			if err != nil {
				return Outbound{}, bindErrf("未知的网卡：%s", configured)
			}
			if !isPhysicalLinuxInterfaceAt("/sys/class/net", configured) {
				return Outbound{}, bindErrf("网卡 %s 是 TUN/虚拟网卡，不能作为直连出站", configured)
			}
			return Outbound{Interface: configured, Index: iface.Index}, nil
		}
		raw, err := os.ReadFile("/proc/net/route")
		if err != nil {
			return Outbound{}, bindErrf("无法读取 /proc/net/route：%v", err)
		}
		name, ok := linuxDefaultInterface(string(raw), func(name string) bool {
			return !linuxNameExcluded(name) && isPhysicalLinuxInterfaceAt("/sys/class/net", name)
		})
		if !ok {
			return Outbound{}, bindErrf("无法自动探测物理默认路由网卡（只有 TUN 或存在歧义？），请在配置里指定 outbound_interface")
		}
		iface, err := net.InterfaceByName(name)
		if err != nil {
			return Outbound{}, bindErrf("网卡 %s 已消失：%v", name, err)
		}
		return Outbound{Interface: name, Index: iface.Index}, nil
	case platform == "windows":
		if configured != "" {
			var idx int
			var err error
			if n, aerr := strconv.Atoi(configured); aerr == nil {
				idx = n
			} else if iface, ierr := net.InterfaceByName(configured); ierr == nil {
				idx = iface.Index
			} else {
				idx, err = windowsInterfaceIndexByName(configured)
				if err != nil {
					return Outbound{}, err
				}
			}
			if runtime.GOOS == "windows" {
				info, err := windowsInterfaceInfo(idx)
				if err != nil {
					return Outbound{}, err
				}
				if !windowsRouteAllowed(info) {
					return Outbound{}, bindErrf("Windows 网卡 %s（索引 %d）是 TUN/虚拟网卡，不能作为直连出站", info.Alias, idx)
				}
			}
			return Outbound{Interface: configured, Index: idx}, nil
		}
		out := windowsAutoInterface()
		if out == nil {
			return Outbound{}, bindErrf("无法自动探测物理 Windows 网卡，请在配置里指定 outbound_interface")
		}
		return *out, nil
	default:
		return Outbound{}, bindErrf("平台 %s 不支持出站网卡绑定", platform)
	}
}

func openTLS(ip string, port int, sni string, outbound *Outbound, timeout time.Duration) (*tls.Conn, error) {
	d := &net.Dialer{Timeout: timeout}
	if outbound != nil {
		out := *outbound
		d.Control = func(network, address string, c syscall.RawConn) error {
			var bindErr error
			if err := c.Control(func(fd uintptr) {
				bindErr = applyOutboundFD(fd, out)
			}); err != nil {
				return err
			}
			return bindErr
		}
	}
	conn, err := d.Dial("tcp4", net.JoinHostPort(ip, strconv.Itoa(port)))
	if err != nil {
		if isDirectBindError(err) {
			return nil, err
		}
		return nil, err
	}
	cfg := &tls.Config{ServerName: sni, MinVersion: tls.VersionTLS12}
	tlsConn := tls.Client(conn, cfg)
	if err := tlsConn.Handshake(); err != nil {
		conn.Close()
		return nil, err
	}
	return tlsConn, nil
}

func isDirectBindError(err error) bool {
	var dbe *DirectBindError
	return errors.As(err, &dbe)
}

func HTTPTLS(ip string, port int, sni, host, method, path string, outbound *Outbound, timeout time.Duration, headers map[string]string, maxBody int) (HttpResult, error) {
	start := time.Now()
	conn, err := openTLS(ip, port, sni, outbound, timeout)
	if err != nil {
		return HttpResult{}, err
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(timeout))
	reqHeaders := map[string]string{
		"Host":            host,
		"Connection":      "close",
		"Accept-Encoding": "identity",
		"User-Agent":      "cdn-ip-pref/0.1",
	}
	for k, v := range headers {
		reqHeaders[k] = v
	}
	var req strings.Builder
	req.WriteString(method + " " + path + " HTTP/1.1\r\n")
	for k, v := range reqHeaders {
		req.WriteString(k + ": " + v + "\r\n")
	}
	req.WriteString("\r\n")
	if _, err := conn.Write([]byte(req.String())); err != nil {
		return HttpResult{}, err
	}
	br := bufio.NewReaderSize(conn, 64*1024)
	statusLine, err := br.ReadString('\n')
	if err != nil {
		return HttpResult{}, err
	}
	ttfb := float64(time.Since(start).Microseconds()) / 1000.0
	parts := strings.Fields(statusLine)
	if len(parts) < 2 || !strings.HasPrefix(parts[0], "HTTP/") {
		return HttpResult{}, fmt.Errorf("HTTP 响应格式异常")
	}
	status, err := strconv.Atoi(parts[1])
	if err != nil {
		return HttpResult{}, err
	}
	respHeaders := map[string]string{}
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			return HttpResult{}, err
		}
		line = strings.TrimRight(line, "\r\n")
		if line == "" {
			break
		}
		if k, v, ok := strings.Cut(line, ":"); ok {
			respHeaders[strings.ToLower(strings.TrimSpace(k))] = strings.TrimSpace(v)
		}
	}
	var body []byte
	if method != "HEAD" && maxBody > 0 {
		limited := io.LimitReader(br, int64(maxBody))
		body, err = io.ReadAll(limited)
		if err != nil {
			return HttpResult{}, err
		}
	}
	total := float64(time.Since(start).Microseconds()) / 1000.0
	return HttpResult{Status: status, Headers: respHeaders, Body: body, TTFBMs: ttfb, TotalMs: total}, nil
}

func TraceProbe(ip string, port int, domain string, outbound *Outbound, timeout time.Duration) (TraceResult, error) {
	res, err := HTTPTLS(ip, port, domain, domain, "GET", "/cdn-cgi/trace", outbound, timeout, nil, 4096)
	if err != nil {
		return TraceResult{}, err
	}
	colo := ""
	for _, line := range strings.Split(string(res.Body), "\n") {
		if strings.HasPrefix(line, "colo=") {
			colo = strings.TrimSpace(strings.TrimPrefix(line, "colo="))
			break
		}
	}
	if res.Status != 200 || colo == "" {
		return TraceResult{LatencyMs: res.TTFBMs, Colo: colo, Error: fmt.Sprintf("unexpected trace response HTTP %d", res.Status)}, nil
	}
	return TraceResult{OK: true, LatencyMs: res.TTFBMs, Colo: colo}, nil
}

func DownloadProbe(ip string, port int, domain string, outbound *Outbound, bytesCount int, timeout time.Duration) (int, int, error) {
	path := fmt.Sprintf("/__down?bytes=%d", bytesCount)
	if domain == "" {
		domain = "speed.cloudflare.com"
	}
	res, err := HTTPTLS(ip, port, domain, domain, "GET", path, outbound, timeout, nil, bytesCount+65536)
	if err != nil {
		return 0, 0, err
	}
	return res.Status, len(res.Body), nil
}
