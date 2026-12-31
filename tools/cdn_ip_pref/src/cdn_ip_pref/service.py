"""End-to-end preference pipeline and per-domain decision logic."""

from __future__ import annotations

import dataclasses
import ipaddress
import random
import socket
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable, Protocol

from cdn_ip_pref.config import Config
from cdn_ip_pref.hosts import (
    HostsError,
    decode_hosts,
    flush_dns,
    rollback_hosts,
    system_hosts_path,
    validate_existing,
    write_hosts,
)
from cdn_ip_pref.net import (
    DirectBindError,
    HttpResult,
    Outbound,
    TraceResult,
    download_probe,
    resolve_outbound,
    tls_http,
    trace_probe,
)
from cdn_ip_pref.select import (
    Candidate,
    SpeedResult,
    detect_block_status,
    filter_candidates,
    head_status_acceptable,
    is_valid_download,
    median_mbps,
    sample_candidates,
    should_switch,
    stratified_by_colo,
)


class Prober(Protocol):
    def trace(self, ip: str, port: int, domain: str) -> TraceResult: ...
    def download(self, ip: str, port: int, bytes_count: int) -> tuple[int, int, float]: ...
    def head(self, ip: str, port: int, domain: str) -> HttpResult: ...
    def get_small(self, ip: str, port: int, domain: str) -> HttpResult: ...


@dataclass
class Decision:
    domain: str
    action: str
    candidate_ip: str | None
    baseline_ip: str | None
    baseline_ms: float | None
    candidate_ms: float
    note: str = ""


@dataclass
class RunResult:
    ok: bool
    dry_run: bool
    decisions: list[Decision] = field(default_factory=list)
    entries: dict[str, str] = field(default_factory=dict)
    error: str = ""
    started_at: str = ""
    duration_ms: float = 0.0


class DirectProber:
    def __init__(self, outbound: Outbound | None, platform: str | None = None):
        self.outbound = outbound
        self.platform = platform

    def trace(self, ip: str, port: int, domain: str) -> TraceResult:
        return trace_probe(ip, port, domain, self.outbound, platform=self.platform)

    def download(self, ip: str, port: int, bytes_count: int) -> tuple[int, int, float]:
        t0 = time.perf_counter()
        status, received = download_probe(ip, port, self.outbound, bytes_count, platform=self.platform)
        return status, received, max(time.perf_counter() - t0, 1e-6)

    def head(self, ip: str, port: int, domain: str) -> HttpResult:
        return tls_http(
            ip,
            port,
            domain,
            domain,
            "HEAD",
            "/",
            self.outbound,
            timeout=8.0,
            max_body=0,
            platform=self.platform,
        )

    def get_small(self, ip: str, port: int, domain: str) -> HttpResult:
        return tls_http(
            ip,
            port,
            domain,
            domain,
            "GET",
            "/",
            self.outbound,
            timeout=8.0,
            headers={"Range": "bytes=0-16383"},
            max_body=16384,
            platform=self.platform,
        )


def _system_dns_ip(domain: str, ranges: list[str]) -> str | None:
    try:
        infos = socket.getaddrinfo(domain, None, socket.AF_INET, socket.SOCK_STREAM)
    except OSError:
        return None
    nets = [ipaddress.ip_network(r, strict=False) for r in ranges]
    for info in infos:
        ip = info[4][0]
        try:
            addr = ipaddress.ip_address(ip)
        except ValueError:
            continue
        if any(addr in n for n in nets):
            return str(addr)
    return None


class Service:
    def __init__(
        self,
        config: Config,
        config_dir: Path,
        *,
        hosts_path: Path | None = None,
        backup_path: Path | None = None,
        prober_factory: Callable[[Outbound | None], Prober] | None = None,
        outbound_resolver: Callable[[str], Outbound] | None = None,
        dns_resolver: Callable[[str, list[str]], str | None] | None = None,
        rng: random.Random | None = None,
    ):
        self.config = config
        self.config_dir = Path(config_dir)
        self.hosts_path = Path(hosts_path) if hosts_path else system_hosts_path()
        self.backup_path = Path(backup_path) if backup_path else self.config_dir / "hosts.backup"
        self.prober_factory = prober_factory or (lambda out: DirectProber(out))
        self.outbound_resolver = outbound_resolver or resolve_outbound
        self.dns_resolver = dns_resolver or _system_dns_ip
        self.rng = rng or random.Random()

    def _read_existing(self) -> tuple[str, str, dict[str, str]]:
        raw = self.hosts_path.read_bytes() if self.hosts_path.exists() else b""
        if not raw:
            return "", "\n", {}
        text, nl = decode_hosts(raw)
        entries = validate_existing(text, self.config.domains)
        return text, nl, entries

    def _probe_one(self, prober: Prober, ip: str) -> Candidate | None:
        latencies: list[float] = []
        colo = ""
        for _ in range(self.config.attempts):
            res = prober.trace(ip, self.config.port, self.config.domains[0])
            if res.ok:
                latencies.append(res.latency_ms)
                if res.colo:
                    colo = res.colo
        if not latencies:
            return None
        loss = (self.config.attempts - len(latencies)) / self.config.attempts
        return Candidate(ip=ip, latency_ms=sum(latencies) / len(latencies), loss=loss, colo=colo)

    def _download_result(
        self, prober: Prober, ip: str, bytes_count: int
    ) -> SpeedResult:
        try:
            status, received, elapsed = prober.download(ip, self.config.port, bytes_count)
        except DirectBindError:
            raise
        except Exception:
            return SpeedResult(ip, 0.0, False)
        valid = is_valid_download(status, received, bytes_count)
        speed = (received / 1_000_000.0 / elapsed) if valid and elapsed > 0 else 0.0
        return SpeedResult(ip, speed, valid and speed > 0)

    def _rank_candidates(
        self, prober: Prober, candidates: list[Candidate]
    ) -> list[tuple[Candidate, float]]:
        shortlist = stratified_by_colo(candidates, self.config.throughput_top)
        if not self.config.download_test:
            return [(c, 0.0) for c in sorted(candidates, key=lambda x: (x.latency_ms, x.ip))]
        with ThreadPoolExecutor(max_workers=min(8, len(shortlist) or 1)) as pool:
            initial = list(
                pool.map(
                    lambda c: (c, self._download_result(prober, c.ip, self.config.download_bytes)),
                    shortlist,
                )
            )
        valid_initial = [(c, s) for c, s in initial if s.valid]
        if not valid_initial:
            raise RuntimeError("throughput test failed for all candidates")
        valid_initial.sort(key=lambda cs: (-cs[1].speed_mbps, cs[0].latency_ms))
        finalists = valid_initial[: min(max(6, self.config.candidates_per_domain), len(valid_initial))]
        ranked: list[tuple[Candidate, float]] = []
        for cand, _initial in finalists:
            samples: list[SpeedResult] = []
            for _ in range(self.config.final_rounds):
                samples.append(self._download_result(prober, cand.ip, self.config.final_bytes))
            med = median_mbps(samples)
            if med > 0:
                ranked.append((cand, med))
        if not ranked:
            raise RuntimeError("throughput final failed for all candidates")
        ranked.sort(key=lambda cs: (-cs[1], cs[0].latency_ms))
        return ranked

    def _head(self, prober: Prober, ip: str, domain: str) -> HttpResult:
        return prober.head(ip, self.config.port, domain)

    def _verify(
        self, prober: Prober, ip: str, domain: str
    ) -> tuple[bool, float, str | None, int]:
        """Return (ok, ttfb_ms, block_code, status). status 429 is surfaced to caller."""
        try:
            head = self._head(prober, ip, domain)
        except DirectBindError:
            raise
        except Exception:
            return False, 0.0, None, 0
        if head.status == 429:
            return False, head.ttfb_ms, None, 429
        if head.status in (403, 503):
            try:
                small = prober.get_small(ip, self.config.port, domain)
                code = (
                    detect_block_status(small.body.decode("utf-8", errors="replace"))
                    if small.status in (200, 403, 503)
                    else None
                )
            except DirectBindError:
                raise
            except Exception:
                code = None
            if code:
                return False, head.ttfb_ms, code, head.status
            if head.status == 503:
                return False, head.ttfb_ms, None, 503
        if head_status_acceptable(head.status):
            return True, head.ttfb_ms, None, head.status
        return False, head.ttfb_ms, None, head.status

    def _decide_domain(
        self, prober: Prober, domain: str, ranked: list[tuple[Candidate, float]], old_ip: str | None
    ) -> tuple[Decision, bool, str | None]:
        """Return (decision, should_write, ip_or_None)."""
        top = ranked[: self.config.candidates_per_domain]
        usable: list[tuple[Candidate, float]] = []
        restricted_count = 0
        block_codes: list[str] = []
        consecutive_429 = 0
        for cand, _mfps in top:
            ok, ttfb, code, status = self._verify(prober, cand.ip, domain)
            if status == 429:
                consecutive_429 += 1
                if consecutive_429 >= 2:
                    return (
                        Decision(domain, "skip_429", None, old_ip, None, 0.0, "site rate limited (429 x2)"),
                        False,
                        None,
                    )
                continue
            consecutive_429 = 0
            if code:
                restricted_count += 1
                block_codes.append(code)
                continue
            if ok:
                usable.append((cand, ttfb))
        if not usable:
            if top and restricted_count == len(top):
                code = detect_block_status(" ".join(block_codes)) or block_codes[0]
                return (
                    Decision(domain, "return_dns", None, old_ip, None, 0.0, f"edge IP restricted ({code})"),
                    True,
                    None,
                )
            return (
                Decision(domain, "keep", None, old_ip, None, 0.0, "no usable candidate"),
                False,
                None,
            )
        usable.sort(key=lambda ct: (ct[1], ct[0].latency_ms, ct[0].ip))
        best, best_ms = usable[0]

        baseline_ip = old_ip
        baseline_ms: float | None = None
        baseline_rate_limited = False
        if baseline_ip:
            ok, ttfb, code, status = self._verify(prober, baseline_ip, domain)
            if ok:
                baseline_ms = ttfb
            elif code:
                baseline_ms = None
            elif status == 429:
                baseline_rate_limited = True
        else:
            dns_ip = self.dns_resolver(domain, self.config.ip_ranges)
            if dns_ip:
                baseline_ip = dns_ip
                ok, ttfb, _code, status = self._verify(prober, dns_ip, domain)
                if ok:
                    baseline_ms = ttfb
                elif status == 429:
                    baseline_rate_limited = True

        if old_ip and best.ip == old_ip:
            return (
                Decision(domain, "keep", best.ip, old_ip, baseline_ms, best_ms, "already best"),
                False,
                None,
            )

        if baseline_rate_limited:
            return (
                Decision(domain, "keep", best.ip, baseline_ip, baseline_ms, best_ms, "baseline 429; keep old"),
                False,
                None,
            )

        switch = should_switch(
            baseline_ms,
            best_ms,
            self.config.min_improvement_pct,
            self.config.min_improvement_ms,
        )
        if switch and baseline_ms is not None and baseline_ip:
            cand_ok, cand_ttfb, cand_code, cand_status = self._verify(prober, best.ip, domain)
            base_ok, base_ttfb, _base_code, base_status = self._verify(prober, baseline_ip, domain)
            if not cand_ok or cand_code or cand_status == 429 or base_status == 429:
                switch = False
            elif base_ok and not should_switch(
                base_ttfb,
                cand_ttfb,
                self.config.min_improvement_pct,
                self.config.min_improvement_ms,
            ):
                switch = False
            elif base_ok:
                best_ms = cand_ttfb
                baseline_ms = base_ttfb

        if switch:
            return (
                Decision(domain, "switch", best.ip, baseline_ip, baseline_ms, best_ms, ""),
                True,
                best.ip,
            )
        return (
            Decision(domain, "keep", best.ip, baseline_ip, baseline_ms, best_ms, "baseline not beaten by threshold"),
            False,
            None,
        )

    def run(self, dry_run: bool = False, plan: bool = False) -> RunResult:
        started = datetime.now(timezone.utc).isoformat()
        t0 = time.perf_counter()
        no_write = dry_run or plan
        try:
            text, _nl, existing = self._read_existing()
            outbound: Outbound | None
            if self.config.require_direct:
                outbound = self.outbound_resolver(self.config.outbound_interface)
            else:
                try:
                    outbound = self.outbound_resolver(self.config.outbound_interface)
                except DirectBindError:
                    outbound = None
            prober = self.prober_factory(outbound)
            sampled = sample_candidates(self.config.ip_ranges, self.config.max_candidates, self.rng)
            with ThreadPoolExecutor(max_workers=min(self.config.max_workers, len(sampled) or 1)) as pool:
                raw = list(pool.map(lambda ip: self._probe_one(prober, ip), sampled))
            candidates = filter_candidates(raw and [c for c in raw if c], self.config.max_latency_ms, self.config.max_loss)
            if not candidates:
                raise RuntimeError("no usable Cloudflare candidate IP found")
            ranked = self._rank_candidates(prober, candidates)
            entries = dict(existing)
            decisions: list[Decision] = []
            for domain in self.config.domains:
                old_ip = existing.get(domain)
                decision, should_write, new_ip = self._decide_domain(prober, domain, ranked, old_ip)
                decisions.append(decision)
                if should_write:
                    if new_ip is None:
                        entries.pop(domain, None)
                    else:
                        entries[domain] = new_ip
            if not no_write:
                protected = sorted(set(existing) | set(self.config.domains))
                try:
                    write_hosts(entries, self.hosts_path, self.backup_path, protected)
                except HostsError as exc:
                    raise OSError(str(exc)) from exc
                flush_dns()
            return RunResult(
                ok=True,
                dry_run=no_write,
                decisions=decisions,
                entries=entries,
                started_at=started,
                duration_ms=(time.perf_counter() - t0) * 1000.0,
            )
        except (DirectBindError, HostsError, OSError, RuntimeError, ValueError) as exc:
            return RunResult(
                ok=False,
                dry_run=no_write,
                error=str(exc),
                started_at=started,
                duration_ms=(time.perf_counter() - t0) * 1000.0,
            )

    def rollback(self) -> None:
        rollback_hosts(self.hosts_path, self.backup_path)
        flush_dns()

    def format_report(self, result: RunResult) -> str:
        lines = []
        if not result.ok:
            lines.append(f"FAILED: {result.error}")
            return "\n".join(lines)
        mode = "dry-run" if result.dry_run else "applied"
        lines.append(f"cdn-ip-pref {mode}: {len(result.entries)} hosts entries ({result.duration_ms:.0f} ms)")
        for d in result.decisions:
            base = f"{d.baseline_ms:.1f}ms" if d.baseline_ms is not None else "-"
            lines.append(
                f"  {d.domain}: {d.action} -> {d.candidate_ip or '-'} "
                f"(base {base}, cand {d.candidate_ms:.1f}ms, {d.note})"
            )
        if result.entries:
            lines.append("hosts plan:")
            for domain, ip in sorted(result.entries.items()):
                lines.append(f"  {ip} {domain}")
        return "\n".join(lines)

    def result_as_dict(self, result: RunResult) -> dict:
        return dataclasses.asdict(result)
