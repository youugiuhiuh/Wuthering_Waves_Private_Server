"""JSON config for cdn-ip-pref."""

from __future__ import annotations

import ipaddress
import json
import os
import re
import sys
from dataclasses import asdict, dataclass, field
from pathlib import Path

# Cloudflare official IPv4 ranges (https://www.cloudflare.com/ips-v4).
DEFAULT_IP_RANGES: tuple[str, ...] = (
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
)

_LABEL = re.compile(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$")


@dataclass
class Config:
    domains: list[str] = field(default_factory=list)
    port: int = 443
    ip_ranges: list[str] = field(default_factory=lambda: list(DEFAULT_IP_RANGES))
    max_candidates: int = 256
    attempts: int = 2
    max_workers: int = 64
    max_latency_ms: float = 500.0
    max_loss: float = 0.05
    throughput_top: int = 32
    candidates_per_domain: int = 3
    download_test: bool = True
    download_bytes: int = 1_000_000
    final_bytes: int = 2_000_000
    final_rounds: int = 3
    outbound_interface: str = ""
    require_direct: bool = True
    min_improvement_pct: float = 15.0
    min_improvement_ms: float = 30.0
    auto_interval_hours: float = 0.0
    probe_domain: str = "speed.cloudflare.com"

    def __post_init__(self) -> None:
        self.domains = validate_domains(self.domains)
        if not (1 <= int(self.port) <= 65535):
            raise ValueError("port must be 1..65535")
        ranges: list[str] = []
        for r in self.ip_ranges or DEFAULT_IP_RANGES:
            try:
                net = ipaddress.ip_network(r, strict=False)
            except ValueError as exc:
                raise ValueError(f"invalid IPv4 range: {r}") from exc
            if net.version != 4:
                raise ValueError(f"only IPv4 ranges are supported: {r}")
            ranges.append(str(net))
        self.ip_ranges = list(dict.fromkeys(ranges))
        for name, low in (
            ("max_candidates", 1),
            ("attempts", 1),
            ("max_workers", 1),
            ("throughput_top", 1),
            ("candidates_per_domain", 1),
            ("download_bytes", 1),
            ("final_bytes", 1),
            ("final_rounds", 1),
        ):
            if int(getattr(self, name)) < low:
                raise ValueError(f"{name} must be >= {low}")
        if not (0.0 <= float(self.max_loss) <= 1.0):
            raise ValueError("max_loss must be 0..1")
        if float(self.max_latency_ms) <= 0:
            raise ValueError("max_latency_ms must be > 0")
        if float(self.min_improvement_pct) < 0 or float(self.min_improvement_ms) < 0:
            raise ValueError("improvement thresholds must be >= 0")
        if float(self.auto_interval_hours) < 0:
            raise ValueError("auto_interval_hours must be >= 0")
        if not self.outbound_interface.isascii():
            raise ValueError("outbound_interface must be ASCII in config")
        self.port = int(self.port)
        self.max_candidates = int(self.max_candidates)
        self.attempts = int(self.attempts)
        self.max_workers = int(self.max_workers)
        self.throughput_top = int(self.throughput_top)
        self.candidates_per_domain = int(self.candidates_per_domain)
        self.download_bytes = int(self.download_bytes)
        self.final_bytes = int(self.final_bytes)
        self.final_rounds = int(self.final_rounds)
        self.max_latency_ms = float(self.max_latency_ms)
        self.max_loss = float(self.max_loss)
        self.min_improvement_pct = float(self.min_improvement_pct)
        self.min_improvement_ms = float(self.min_improvement_ms)
        self.auto_interval_hours = float(self.auto_interval_hours)

    def with_domains(self, domains: list[str]) -> "Config":
        d = asdict(self)
        d["domains"] = domains
        return Config(**d)


def validate_domains(domains: list[str]) -> list[str]:
    if not isinstance(domains, (list, tuple)):
        raise ValueError("domains must be a list")
    out: list[str] = []
    for item in domains:
        if not isinstance(item, str):
            raise ValueError("domain must be a string")
        if not item.isascii() or "\x00" in item:
            raise ValueError(f"invalid domain: {item!r}")
        d = item.strip().rstrip(".").lower()
        if not d or len(d) > 253 or "." not in d:
            raise ValueError(f"invalid domain: {item!r}")
        labels = d.split(".")
        if any(not _LABEL.match(label) for label in labels):
            raise ValueError(f"invalid domain: {item!r}")
        if d not in out:
            out.append(d)
    if not out:
        raise ValueError("domains must not be empty")
    return out


def default_config_path() -> Path:
    if sys.platform == "win32":
        base = Path(os.environ.get("APPDATA") or Path.home() / "AppData" / "Roaming")
        return base / "cdn-ip-pref" / "config.json"
    base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "cdn-ip-pref" / "config.json"


def _sample() -> dict:
    """Editable sample written by --init. Empty domains intentionally fails validation."""
    cfg = Config(domains=["example.com"])
    data = asdict(cfg)
    data["domains"] = []
    return data


def init_config(path: Path) -> Path:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(_sample(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return path


def load_config(path: Path) -> Config:
    path = Path(path)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise ValueError(f"cannot read config {path}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise ValueError(f"invalid JSON in {path}: {exc}") from exc
    if not isinstance(raw, dict):
        raise ValueError("config root must be a JSON object")
    known = {f for f in Config.__dataclass_fields__}
    unknown = set(raw) - known
    if unknown:
        raise ValueError(f"unknown config keys: {sorted(unknown)}")
    cfg = Config(**raw)
    if not cfg.domains:
        raise ValueError("domains must not be empty (edit the config and retry)")
    return cfg


def save_config(cfg: Config, path: Path) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(asdict(cfg), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
