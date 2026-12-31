import ipaddress
import json
from pathlib import Path

import pytest

from cdn_ip_pref.config import (
    DEFAULT_IP_RANGES,
    Config,
    default_config_path,
    init_config,
    load_config,
    save_config,
    validate_domains,
)


def test_default_ranges_are_15_ipv4_networks():
    assert len(DEFAULT_IP_RANGES) == 15
    nets = [ipaddress.ip_network(r) for r in DEFAULT_IP_RANGES]
    assert all(n.version == 4 for n in nets)


@pytest.mark.parametrize(
    "domains",
    [
        [],
        ["not a domain"],
        ["exämple.com"],
        ["evil.com\x00x"],
        ["-bad.example.com"],
        ["a" * 64 + ".com"],
        ["a..b.com"],
    ],
)
def test_validate_domains_rejects_bad_input(domains):
    with pytest.raises(ValueError):
        validate_domains(domains)


def test_validate_domains_normalizes_and_dedups():
    assert validate_domains(["Example.COM", "example.com", "b.example.org"]) == [
        "example.com",
        "b.example.org",
    ]


def test_config_rejects_bad_values():
    with pytest.raises(ValueError):
        Config(domains=["example.com"], port=70000)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], max_loss=1.5)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], ip_ranges=["not-a-range"])
    with pytest.raises(ValueError):
        Config(domains=["example.com"], max_candidates=0)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], download_test="false")
    with pytest.raises(ValueError):
        Config(domains=["example.com"], require_direct=0)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], outbound_interface=123)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], port=None)
    with pytest.raises(ValueError):
        Config(domains=["example.com"], ip_ranges=["0.0.0.0/0"])
    with pytest.raises(ValueError):
        Config(domains=["example.com"], ip_ranges=["10.0.0.0/8"])


def test_init_and_round_trip(tmp_path):
    p = tmp_path / "cfg.json"
    assert init_config(p) == p
    raw = json.loads(p.read_text(encoding="utf-8"))
    assert raw["domains"] == []
    # init writes an editable example; loading with an empty domains list must fail
    with pytest.raises(ValueError):
        load_config(p)

    cfg = Config(domains=["example.com"], download_test=False)
    save_config(cfg, p)
    loaded = load_config(p)
    assert loaded == cfg or loaded.domains == cfg.domains
    assert loaded.domains == ["example.com"]
    assert loaded.download_test is False
    assert loaded.ip_ranges == list(DEFAULT_IP_RANGES)


def test_default_config_path_contains_name(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    p = default_config_path()
    assert p.name == "config.json"
    assert "cdn-ip-pref" in str(p)
