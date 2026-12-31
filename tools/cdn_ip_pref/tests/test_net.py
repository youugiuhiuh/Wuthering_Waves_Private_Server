import socket
import struct

import pytest

from cdn_ip_pref.net import (
    DirectBindError,
    Outbound,
    apply_outbound,
    download_probe,
    linux_default_interface,
    resolve_outbound,
    select_windows_interface,
    tls_http,
    trace_probe,
)


ROUTE = """Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
tun0\t00000000\t00000000\t0001\t0\t0\t10\t00000000\t0\t0\t0
eth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
wg0\t00000000\t00000000\t0003\t0\t0\t20\t00000000\t0\t0\t0
wlan0\t00000000\t0100A8C0\t0003\t0\t0\t200\t00000000\t0\t0\t0
"""


def test_linux_default_interface_skips_tun_and_takes_lowest_physical():
    assert linux_default_interface(ROUTE) == "eth0"
    tie = ROUTE.replace("eth0\t00000000\t0100A8C0\t0003\t0\t0\t100", "eth0\t00000000\t0100A8C0\t0003\t0\t0\t100") + "eth1\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
    assert linux_default_interface(tie) is None
    only_tun = "\n".join(l for l in ROUTE.splitlines() if "tun0" in l or "wg0" in l)
    assert linux_default_interface(only_tun) is None


def test_windows_route_selection():
    routes = [(50, "Mihomo", 1), (10, "Ethernet", 25), (11, "Wintun", 0)]
    out = select_windows_interface(routes)
    assert out is not None and out.index == 10 and out.interface == "Ethernet"


def test_resolve_outbound_linux_explicit(monkeypatch):
    monkeypatch.setattr(socket, "if_nametoindex", lambda _name: 2)
    out = resolve_outbound("eth0", platform="linux")
    assert out == Outbound(interface="eth0", index=2)


def test_resolve_outbound_unsupported_platform():
    with pytest.raises(DirectBindError):
        resolve_outbound("eth0", platform="darwin")


class FakeSock:
    def __init__(self):
        self.opts = []
        self.connected = None

    def setsockopt(self, level, opt, value):
        self.opts.append((level, opt, value))

    def connect(self, addr):
        self.connected = addr


def test_apply_outbound_linux_sets_bindtodevice():
    s = FakeSock()
    apply_outbound(s, Outbound("eth0", 2), platform="linux")
    assert s.opts == [(socket.SOL_SOCKET, 25, b"eth0\x00")]


def test_apply_outbound_windows_sets_network_order_index():
    s = FakeSock()
    apply_outbound(s, Outbound("Ethernet", 10), platform="win32")
    assert s.opts == [(socket.IPPROTO_IP, 31, struct.pack("!I", 10))]


def test_apply_outbound_error_is_fatal():
    class Bad(FakeSock):
        def setsockopt(self, *_):
            raise PermissionError("no cap")

    with pytest.raises(DirectBindError):
        apply_outbound(Bad(), Outbound("eth0", 2), platform="linux")
    with pytest.raises(DirectBindError):
        apply_outbound(FakeSock(), Outbound("Ethernet", None), platform="win32")


class FakeTLS:
    def __init__(self, response: bytes):
        self.response = response
        self.sent = b""
        self.closed = False

    def sendall(self, data):
        self.sent += data

    def recv(self, n):
        out = self.response[:n]
        self.response = self.response[n:]
        return out

    def close(self):
        self.closed = True


def _fake_opener(response: bytes, calls: list):
    def opener(ip, port, sni, outbound, timeout, platform=None):
        calls.append((ip, port, sni, outbound.interface, timeout, platform))
        return FakeTLS(response)

    return opener


def test_tls_http_parses_response_and_uses_direct_opener(monkeypatch):
    calls = []
    body = b"colo=HKG\nhttp=https://example.com\n"
    resp = b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nX-Test: yes\r\n\r\n%s" % (len(body), body)
    monkeypatch.setattr("cdn_ip_pref.net._open_tls", _fake_opener(resp, calls))
    monkeypatch.setenv("HTTP_PROXY", "http://127.0.0.1:9")
    monkeypatch.setenv("HTTPS_PROXY", "http://127.0.0.1:9")
    out = Outbound("eth0", 2)
    res = tls_http("203.0.113.10", 443, "example.com", "example.com", "GET", "/cdn-cgi/trace", out)
    assert res.status == 200
    assert res.body == body
    assert res.headers["x-test"] == "yes"
    assert calls[0][0] == "203.0.113.10"
    assert calls[0][2] == "example.com"
    assert calls[0][3] == "eth0"


def test_trace_probe_ok_and_failure(monkeypatch):
    body = b"colo=HKG\n"
    resp = b"HTTP/1.1 200 OK\r\n\r\n" + body
    monkeypatch.setattr("cdn_ip_pref.net._open_tls", _fake_opener(resp, []))
    r = trace_probe("203.0.113.10", 443, "example.com", Outbound("eth0", 2))
    assert r.ok and r.colo == "HKG" and r.latency_ms >= 0
    resp2 = b"HTTP/1.1 404 Not Found\r\n\r\nno"
    monkeypatch.setattr("cdn_ip_pref.net._open_tls", _fake_opener(resp2, []))
    r2 = trace_probe("203.0.113.10", 443, "example.com", Outbound("eth0", 2))
    assert not r2.ok and r2.error


def test_trace_probe_propagates_bind_error(monkeypatch):
    def boom(*_a, **_k):
        raise DirectBindError("bind failed")

    monkeypatch.setattr("cdn_ip_pref.net._open_tls", boom)
    with pytest.raises(DirectBindError):
        trace_probe("203.0.113.10", 443, "example.com", Outbound("eth0", 2))


def test_download_probe(monkeypatch):
    body = b"x" * 1000
    resp = b"HTTP/1.1 206 Partial Content\r\n\r\n" + body
    monkeypatch.setattr("cdn_ip_pref.net._open_tls", _fake_opener(resp, []))
    status, received = download_probe("203.0.113.10", 443, Outbound("eth0", 2), 1000)
    assert status == 206 and received == 1000
