"""Pure selection/ranking helpers."""

from __future__ import annotations

import ipaddress
import random
import re
from dataclasses import dataclass


@dataclass(frozen=True)
class Candidate:
    ip: str
    latency_ms: float
    loss: float
    colo: str


@dataclass(frozen=True)
class SpeedResult:
    ip: str
    speed_mbps: float
    valid: bool


def _usable_host(net: ipaddress.IPv4Network, rng: random.Random) -> str:
    if net.prefixlen >= 31:
        return str(ipaddress.IPv4Address(int(net.network_address) + rng.randrange(net.num_addresses)))
    first = int(net.network_address) + 1
    last = int(net.broadcast_address) - 1
    return str(ipaddress.IPv4Address(rng.randint(first, last)))


def sample_candidates(
    ranges: list[str] | tuple[str, ...], max_candidates: int, rng: random.Random | None = None
) -> list[str]:
    """Pick up to one usable host per /24 across all ranges, then sample max_candidates."""
    rng = rng or random.Random()
    slash24: list[ipaddress.IPv4Network] = []
    seen: set[str] = set()
    for raw in ranges:
        net = ipaddress.ip_network(raw, strict=False)
        if net.version != 4:
            raise ValueError(f"only IPv4 supported: {raw}")
        for sub in net.subnets(new_prefix=24) if net.prefixlen < 24 else [net]:
            key = str(sub)
            if key not in seen:
                seen.add(key)
                slash24.append(sub)
    rng.shuffle(slash24)
    chosen = slash24[: max(0, max_candidates)]
    return [_usable_host(n, rng) for n in chosen]


def filter_candidates(items: list[Candidate], max_latency_ms: float, max_loss: float) -> list[Candidate]:
    kept = [
        c
        for c in items
        if c.latency_ms <= max_latency_ms and c.loss <= max_loss and c.latency_ms > 0
    ]
    return sorted(kept, key=lambda c: (c.latency_ms, c.loss, c.ip))


def stratified_by_colo(candidates: list[Candidate], top_n: int) -> list[Candidate]:
    groups: dict[str, list[Candidate]] = {}
    for c in sorted(candidates, key=lambda x: (x.latency_ms, x.ip)):
        groups.setdefault(c.colo or "???", []).append(c)
    order = sorted(groups, key=lambda k: (groups[k][0].latency_ms, k))
    out: list[Candidate] = []
    idx = 0
    while len(out) < top_n:
        added = False
        for colo in order:
            bucket = groups[colo]
            if idx < len(bucket):
                out.append(bucket[idx])
                added = True
                if len(out) >= top_n:
                    break
        if not added:
            break
        idx += 1
    return out


def is_valid_download(status: int, received: int, expected: int, ratio: float = 0.95) -> bool:
    return status in (200, 206) and received >= int(expected * ratio)


def median_mbps(results: list[SpeedResult]) -> float:
    vals = sorted(r.speed_mbps for r in results if r.valid)
    if not vals:
        return 0.0
    mid = len(vals) // 2
    if len(vals) % 2:
        return vals[mid]
    return (vals[mid - 1] + vals[mid]) / 2.0


def detect_block_status(body: str) -> str | None:
    if re.search(r"\b1034\b", body):
        return "1034"
    if re.search(r"\b1003\b", body):
        return "1003"
    return None


_HEAD_OK = {200, 204, 301, 302, 303, 307, 308, 401, 403}


def head_status_acceptable(status: int) -> bool:
    return status in _HEAD_OK


def should_switch(
    baseline_ms: float | None,
    candidate_ms: float,
    pct: float = 15.0,
    min_ms: float = 30.0,
) -> bool:
    if baseline_ms is None or baseline_ms <= 0:
        return True
    improvement = baseline_ms - candidate_ms
    eps = 1e-9
    return improvement + eps >= min_ms and (improvement / baseline_ms * 100.0) + eps >= pct
