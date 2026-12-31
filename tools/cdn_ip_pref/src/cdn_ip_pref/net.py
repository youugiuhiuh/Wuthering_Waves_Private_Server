"""Direct (TUN/proxy-bypassing) networking helpers."""

from __future__ import annotations

import socket
import ssl
import struct
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

SO_BINDTODEVICE = 25
IP_UNICAST_IF = 31
_EXCLUDED_PREFIXES = (
    "lo",
    "tun",
    "utun",
    "wg",
    "sing",
    "tap",
    "docker",
    "veth",
    "br-",
    "zt",
)
_WIN_EXCLUDED = (
    "tun",
    "utun",
    "wireguard",
    "wg",
    "sing",
    "mihomo",
    "clash",
    "v2ray",
    "tailscale",
    "warp",
    "loopback",
    "openvpn",
    "tap",
    "zerotier",
    "oray",
)


class DirectBindError(RuntimeError):
    pass


@dataclass(frozen=True)
class Outbound:
    interface: str
    index: int | None = None


@dataclass(frozen=True)
class HttpResult:
    status: int
    headers: dict[str, str]
    body: bytes
    ttfb_ms: float
    total_ms: float


@dataclass(frozen=True)
class TraceResult:
    ok: bool
    latency_ms: float
    colo: str
    error: str


def linux_default_interface(route_text: str) -> str | None:
    best_metric: int | None = None
    best_iface: str | None = None
    tie = False
    for line in route_text.splitlines():
        cols = line.split()
        if len(cols) < 8 or cols[0] == "Iface":
            continue
        iface, dest, _gw, flags, _ref, _use, metric = cols[:7]
        try:
            flags_i = int(flags, 16)
            metric_i = int(metric)
        except ValueError:
            continue
        if dest != "00000000" or not (flags_i & 0x2):
            continue
        low = iface.lower()
        if low == "lo" or any(low.startswith(p) for p in _EXCLUDED_PREFIXES):
            continue
        if best_metric is None or metric_i < best_metric:
            best_metric = metric_i
            best_iface = iface
            tie = False
        elif metric_i == best_metric and iface != best_iface:
            tie = True
    if tie:
        return None
    return best_iface


def select_windows_interface(routes: list[tuple[int, str, int]]) -> Outbound | None:
    filtered = [
        (metric, idx, alias)
        for idx, alias, metric in routes
        if not any(x in alias.lower() for x in _WIN_EXCLUDED)
    ]
    if not filtered:
        return None
    _metric, idx, alias = min(filtered)
    return Outbound(interface=alias, index=idx)


def _windows_interface_index_by_name(name: str) -> int | None:
    try:
        return int(socket.if_nametoindex(name))
    except (OSError, AttributeError):
        pass
    try:
        safe = name.replace("'", "''")
        cmd = f"(Get-NetAdapter -Name '{safe}').ifIndex"
        out = subprocess.run(
            ["powershell", "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=8,
            check=False,
        )
        text = out.stdout.strip()
        return int(text) if text.isdigit() else None
    except (OSError, subprocess.TimeoutExpired, ValueError):
        return None


def _windows_auto_interface() -> Outbound | None:
    cmd = (
        "Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | "
        "Sort-Object RouteMetric, InterfaceMetric | "
        "ForEach-Object { \"$($_.InterfaceIndex)|$($_.InterfaceAlias)|$($_.RouteMetric)|$($_.InterfaceMetric)\" }"
    )
    try:
        out = subprocess.run(
            ["powershell", "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    routes: list[tuple[int, str, int]] = []
    for line in out.stdout.splitlines():
        parts = line.strip().split("|")
        if len(parts) == 4 and all(p.strip().isdigit() for p in (parts[0], parts[2], parts[3])):
            routes.append((int(parts[0]), parts[1], int(parts[2]) + int(parts[3])))
    return select_windows_interface(routes)


def resolve_outbound(configured: str, platform: str | None = None) -> Outbound:
    plat = platform or sys.platform
    configured = (configured or "").strip()
    if plat.startswith("linux"):
        if configured:
            try:
                idx = int(socket.if_nametoindex(configured))
            except (OSError, AttributeError) as exc:
                raise DirectBindError(f"unknown network interface: {configured}") from exc
            return Outbound(interface=configured, index=idx)
        try:
            route_text = Path("/proc/net/route").read_text(encoding="ascii", errors="replace")
        except OSError as exc:
            raise DirectBindError(f"cannot read /proc/net/route: {exc}") from exc
        iface = linux_default_interface(route_text)
        if not iface:
            raise DirectBindError(
                "cannot auto-detect a physical default-route interface (TUN only?); "
                "set outbound_interface in config"
            )
        return Outbound(interface=iface, index=socket.if_nametoindex(iface))
    if plat == "win32":
        if configured:
            if configured.isdigit():
                return Outbound(interface=configured, index=int(configured))
            idx = _windows_interface_index_by_name(configured)
            if idx is None:
                raise DirectBindError(f"cannot resolve Windows interface: {configured}")
            return Outbound(interface=configured, index=idx)
        out = _windows_auto_interface()
        if out is None:
            raise DirectBindError(
                "cannot auto-detect a physical Windows interface; set outbound_interface in config"
            )
        return out
    raise DirectBindError(f"outbound interface binding is unsupported on platform {plat}")


def apply_outbound(sock: socket.socket, outbound: Outbound, platform: str | None = None) -> None:
    plat = platform or sys.platform
    try:
        if plat.startswith("linux"):
            if not outbound.interface:
                raise DirectBindError("missing Linux interface name")
            sock.setsockopt(socket.SOL_SOCKET, SO_BINDTODEVICE, outbound.interface.encode() + b"\x00")
        elif plat == "win32":
            if outbound.index is None:
                raise DirectBindError("missing Windows interface index")
            sock.setsockopt(socket.IPPROTO_IP, IP_UNICAST_IF, struct.pack("!I", outbound.index))
        else:
            raise DirectBindError(f"outbound bind unsupported on {plat}")
    except DirectBindError:
        raise
    except OSError as exc:
        raise DirectBindError(
            f"failed to bind outbound socket to {outbound.interface} "
            f"(Linux needs root/CAP_NET_RAW; Windows needs a valid interface index): {exc}"
        ) from exc


def _open_tls(
    ip: str,
    port: int,
    sni: str,
    outbound: Outbound | None,
    timeout: float,
    platform: str | None = None,
) -> ssl.SSLSocket:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    if outbound is not None:
        apply_outbound(sock, outbound, platform)
    try:
        sock.connect((ip, port))
    except OSError:
        sock.close()
        raise
    ctx = ssl.create_default_context()
    try:
        tls = ctx.wrap_socket(sock, server_hostname=sni)
    except (OSError, ssl.SSLError):
        sock.close()
        raise
    tls.settimeout(timeout)
    return tls


def tls_http(
    ip: str,
    port: int,
    sni: str,
    host: str,
    method: str,
    path: str,
    outbound: Outbound | None,
    timeout: float = 6.0,
    headers: dict[str, str] | None = None,
    max_body: int = 1024 * 1024,
    platform: str | None = None,
) -> HttpResult:
    start = time.perf_counter()
    tls = _open_tls(ip, port, sni, outbound, timeout, platform)
    try:
        req_headers = {
            "Host": host,
            "Connection": "close",
            "Accept-Encoding": "identity",
            "User-Agent": "cdn-ip-pref/0.1",
        }
        if headers:
            req_headers.update(headers)
        lines = [f"{method} {path} HTTP/1.1"] + [f"{k}: {v}" for k, v in req_headers.items()]
        payload = ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1")
        tls.sendall(payload)
        buf = b""
        ttfb_ms = -1.0
        while b"\r\n\r\n" not in buf and len(buf) < 65536 + max_body:
            chunk = tls.recv(16384)
            if not chunk:
                break
            if ttfb_ms < 0:
                ttfb_ms = (time.perf_counter() - start) * 1000.0
            buf += chunk
        head, _, rest = buf.partition(b"\r\n\r\n")
        head_lines = head.decode("latin-1", errors="replace").split("\r\n")
        if not head_lines or not head_lines[0].startswith("HTTP/"):
            raise OSError("malformed HTTP response")
        status = int(head_lines[0].split()[1])
        resp_headers: dict[str, str] = {}
        for line in head_lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                resp_headers[k.strip().lower()] = v.strip()
        body = rest if method != "HEAD" else b""
        if method != "HEAD":
            while len(body) < max_body:
                chunk = tls.recv(min(65536, max_body - len(body)))
                if not chunk:
                    break
                body += chunk
            body = body[:max_body]
        if ttfb_ms < 0:
            ttfb_ms = (time.perf_counter() - start) * 1000.0
        total_ms = (time.perf_counter() - start) * 1000.0
        return HttpResult(status, resp_headers, body, ttfb_ms, total_ms)
    finally:
        try:
            tls.close()
        except OSError:
            pass


def trace_probe(
    ip: str,
    port: int,
    domain: str,
    outbound: Outbound | None,
    timeout: float = 6.0,
    platform: str | None = None,
) -> TraceResult:
    try:
        res = tls_http(
            ip, port, domain, domain, "GET", "/cdn-cgi/trace", outbound, timeout, max_body=4096, platform=platform
        )
    except DirectBindError:
        raise
    except Exception as exc:
        return TraceResult(False, 0.0, "", str(exc))
    text = res.body.decode("utf-8", errors="replace")
    colo = ""
    for line in text.splitlines():
        if line.startswith("colo="):
            colo = line.split("=", 1)[1].strip()
            break
    if res.status != 200 or not colo:
        return TraceResult(False, res.ttfb_ms, colo, f"unexpected trace response HTTP {res.status}")
    return TraceResult(True, res.ttfb_ms, colo, "")


def download_probe(
    ip: str,
    port: int,
    outbound: Outbound | None,
    bytes_count: int,
    timeout: float = 15.0,
    platform: str | None = None,
) -> tuple[int, int]:
    res = tls_http(
        ip,
        port,
        "speed.cloudflare.com",
        "speed.cloudflare.com",
        "GET",
        f"/__down?bytes={int(bytes_count)}",
        outbound,
        timeout,
        max_body=int(bytes_count) + 65536,
        platform=platform,
    )
    return res.status, len(res.body)
