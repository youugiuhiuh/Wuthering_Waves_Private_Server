from __future__ import annotations

import random
from pathlib import Path
from typing import Protocol

import pytest

from cdn_ip_pref.config import Config
from cdn_ip_pref.hosts import BEGIN_MARK, END_MARK, read_managed_ip, replace_block
from cdn_ip_pref.net import DirectBindError, HttpResult, Outbound, TraceResult
from cdn_ip_pref.service import Decision, RunResult, Service


class FakeProber:
    def __init__(self, trace_latency=100.0, head_map=None, small_body="", download_speed=2.0):
        self.trace_latency = trace_latency
        self.head_map = head_map or {}
        self.small_body = small_body
        self.download_speed = download_speed
        self.calls = []

    def trace(self, ip, port, domain):
        self.calls.append(("trace", ip))
        return TraceResult(True, self.trace_latency, "HKG", "")

    def download(self, ip, port, bytes_count):
        self.calls.append(("download", ip, bytes_count))
        return 200, bytes_count, 1.0

    def head(self, ip, port, domain):
        self.calls.append(("head", ip, domain))
        spec = self.head_map.get(ip, {})
        status = spec.get("status", 200)
        ttfb = spec.get("ttfb", 100.0)
        return HttpResult(status, {}, b"", ttfb, ttfb)

    def get_small(self, ip, port, domain):
        self.calls.append(("get_small", ip, domain))
        return HttpResult(403, {}, self.small_body.encode(), 50.0, 50.0)


def _cfg(**overrides):
    base = dict(
        domains=["a.example.com"],
        port=443,
        ip_ranges=["198.18.0.0/20"],
        max_candidates=3,
        attempts=1,
        max_workers=2,
        throughput_top=3,
        candidates_per_domain=3,
        download_test=True,
        download_bytes=1000,
        final_bytes=1000,
        final_rounds=1,
        require_direct=True,
    )
    base.update(overrides)
    return Config(**base)


def _service(tmp_path, cfg, prober, outbound=Outbound("eth0", 2), hosts=None):
    hosts_path = tmp_path / "hosts"
    if hosts is not None:
        hosts_path.write_text(hosts, encoding="utf-8")
    return Service(
        cfg,
        tmp_path,
        hosts_path=hosts_path,
        prober_factory=lambda _out: prober,
        outbound_resolver=lambda _configured: outbound,
        dns_resolver=lambda _domain, _ranges: None,
        rng=random.Random(1),
    )


def test_normal_flow_writes_hosts(tmp_path):
    prober = FakeProber()
    svc = _service(
        tmp_path,
        _cfg(),
        prober,
        hosts="127.0.0.1 localhost\n",
    )
    res = svc.run()
    assert res.ok
    assert res.entries and "a.example.com" in res.entries
    assert res.decisions[0].action == "switch"
    text = svc.hosts_path.read_text(encoding="utf-8")
    assert BEGIN_MARK in text and END_MARK in text
    assert read_managed_ip(text, "a.example.com") == res.entries["a.example.com"]


def test_1034_returns_dns_and_removes_entry(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})
    prober = FakeProber(head_map={}, small_body="Error 1034 Edge IP Restricted")
    prober.head_map = {}  # default 200; override below
    class P(FakeProber):
        def head(self, ip, port, domain):
            self.calls.append(("head", ip, domain))
            return HttpResult(403, {}, b"Error 1034", 50.0, 50.0)
    svc = _service(tmp_path, _cfg(download_test=False), P(small_body="Error 1034 Edge IP Restricted"), hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "return_dns"
    assert "a.example.com" not in res.entries
    assert "a.example.com" not in svc.hosts_path.read_text(encoding="utf-8")


def test_429_twice_skips_and_keeps_old(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})

    class P(FakeProber):
        def head(self, ip, port, domain):
            self.calls.append(("head", ip, domain))
            return HttpResult(429, {}, b"", 50.0, 50.0)

    svc = _service(tmp_path, _cfg(), P(), hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "skip_429"
    assert res.entries["a.example.com"] == "203.0.113.9"
    assert read_managed_ip(svc.hosts_path.read_text(encoding="utf-8"), "a.example.com") == "203.0.113.9"


def test_baseline_not_switched_when_not_better(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})
    prober = FakeProber(head_map={"203.0.113.9": {"status": 200, "ttfb": 50.0}})
    svc = _service(tmp_path, _cfg(download_test=False), prober, hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "keep"
    assert res.entries["a.example.com"] == "203.0.113.9"


def test_baseline_switched_when_better_and_rechecked(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})
    prober = FakeProber(head_map={"203.0.113.9": {"status": 200, "ttfb": 200.0}})
    svc = _service(tmp_path, _cfg(download_test=False), prober, hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "switch"
    assert res.entries["a.example.com"] != "203.0.113.9"
    heads_old = [c for c in prober.calls if c[0] == "head" and c[2] == "a.example.com"]
    assert len(heads_old) >= 2


def test_dry_run_does_not_touch_hosts(tmp_path):
    prober = FakeProber()
    svc = _service(tmp_path, _cfg(), prober, hosts="127.0.0.1 localhost\n")
    before = svc.hosts_path.read_text(encoding="utf-8")
    res = svc.run(dry_run=True)
    assert res.ok and res.dry_run
    assert svc.hosts_path.read_text(encoding="utf-8") == before


def test_bind_failure_is_fail_closed(tmp_path):
    prober = FakeProber()
    svc = _service(tmp_path, _cfg(), prober, hosts="127.0.0.1 localhost\n")
    svc.outbound_resolver = lambda _c: (_ for _ in ()).throw(DirectBindError("no cap"))
    before = svc.hosts_path.read_text(encoding="utf-8")
    res = svc.run()
    assert not res.ok
    assert "no cap" in res.error
    assert svc.hosts_path.read_text(encoding="utf-8") == before


def test_write_failure_reports_error(tmp_path, monkeypatch):
    prober = FakeProber()
    svc = _service(tmp_path, _cfg(), prober, hosts="127.0.0.1 localhost\n")

    def boom(*_a, **_k):
        raise OSError("denied")

    monkeypatch.setattr("cdn_ip_pref.service.write_hosts", boom)
    res = svc.run()
    assert not res.ok
    assert "denied" in res.error


def test_rollback_delegates(tmp_path, monkeypatch):
    prober = FakeProber()
    svc = _service(tmp_path, _cfg(), prober)
    called = []
    monkeypatch.setattr("cdn_ip_pref.service.rollback_hosts", lambda h, b: called.append((h, b)))
    svc.rollback()
    assert called and called[0][0] == svc.hosts_path


def test_single_429_on_baseline_keeps_old(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})
    prober = FakeProber(head_map={"203.0.113.9": {"status": 429, "ttfb": 50.0}})
    svc = _service(tmp_path, _cfg(download_test=False), prober, hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "keep"
    assert res.entries["a.example.com"] == "203.0.113.9"


def test_partial_restricted_with_other_failures_keeps_old(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})
    seen = []

    class P(FakeProber):
        def head(self, ip, port, domain):
            seen.append(ip)
            if len(seen) == 1:
                return HttpResult(403, {}, b"Error 1034", 50.0, 50.0)
            return HttpResult(500, {}, b"", 50.0, 50.0)

        def get_small(self, ip, port, domain):
            return HttpResult(403, {}, b"Error 1034", 50.0, 50.0)

    svc = _service(tmp_path, _cfg(download_test=False, candidates_per_domain=2), P(), hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "keep"
    assert res.entries["a.example.com"] == "203.0.113.9"


def test_bind_error_from_prober_is_fatal(tmp_path):
    class P(FakeProber):
        def trace(self, ip, port, domain):
            raise DirectBindError("bind failed")

    svc = _service(tmp_path, _cfg(download_test=False), P(), hosts="127.0.0.1 localhost\n")
    before = svc.hosts_path.read_text(encoding="utf-8")
    res = svc.run()
    assert not res.ok
    assert "bind failed" in res.error
    assert svc.hosts_path.read_text(encoding="utf-8") == before


def test_require_direct_false_allows_unbound_fallback(tmp_path):
    prober = FakeProber()
    svc = _service(tmp_path, _cfg(download_test=False, require_direct=False), prober, hosts="127.0.0.1 localhost\n")
    svc.outbound_resolver = lambda _c: (_ for _ in ()).throw(DirectBindError("no cap"))
    res = svc.run()
    assert res.ok
    assert res.entries


def test_small_get_500_is_not_1034(tmp_path):
    old = replace_block("127.0.0.1 localhost\n", {"a.example.com": "203.0.113.9"})

    class P(FakeProber):
        def head(self, ip, port, domain):
            return HttpResult(503, {}, b"", 50.0, 50.0)

        def get_small(self, ip, port, domain):
            return HttpResult(500, {}, b"Error 1034", 50.0, 50.0)

    svc = _service(tmp_path, _cfg(download_test=False), P(), hosts=old)
    res = svc.run()
    assert res.ok
    assert res.decisions[0].action == "keep"
    assert res.entries["a.example.com"] == "203.0.113.9"
