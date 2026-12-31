import ipaddress
import random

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


def test_sample_candidates_respects_ranges_and_limit():
    rng = random.Random(7)
    ips = sample_candidates(["198.18.0.0/20", "203.0.113.0/24"], 10, rng)
    assert len(ips) == 10
    assert len(set(ips)) == 10
    for ip in ips:
        assert any(ipaddress.ip_address(ip) in ipaddress.ip_network(r) for r in ("198.18.0.0/20", "203.0.113.0/24"))


def test_sample_candidates_handles_slash31_and_slash32():
    assert len(sample_candidates(["198.18.0.0/31"], 4, random.Random(1))) == 1
    assert sample_candidates(["198.18.0.7/32"], 4, random.Random(1)) == ["198.18.0.7"]


def test_sample_candidates_bounded_by_slash24_count():
    ips = sample_candidates(["198.18.0.0/24"], 5, random.Random(1))
    assert len(ips) == 1
    assert ips[0].startswith("198.18.0.")


def _c(ip, lat, colo="HKG", loss=0.0):
    return Candidate(ip=ip, latency_ms=lat, loss=loss, colo=colo)


def test_filter_and_sort_boundaries():
    items = [
        _c("a", 100, loss=0.05),
        _c("b", 50, loss=0.051),
        _c("c", 400, loss=0.0),
        _c("d", 500, loss=0.0),
        _c("e", 501, loss=0.0),
    ]
    out = filter_candidates(items, max_latency_ms=500, max_loss=0.05)
    assert [x.ip for x in out] == ["a", "c", "d"]


def test_stratified_round_robin():
    items = [
        _c("h1", 10, "HKG"),
        _c("h2", 20, "HKG"),
        _c("l1", 15, "LAX"),
        _c("s1", 12, "SJC"),
    ]
    out = stratified_by_colo(items, 4)
    assert [x.ip for x in out] == ["h1", "s1", "l1", "h2"]


def test_download_validation():
    assert is_valid_download(200, 950, 1000)
    assert is_valid_download(206, 1000, 1000)
    assert not is_valid_download(200, 949, 1000)
    assert not is_valid_download(302, 1000, 1000)


def test_median_mbps_ignores_invalid():
    assert median_mbps([]) == 0.0
    assert median_mbps([SpeedResult("a", 1.0, True), SpeedResult("b", 3.0, True)]) == 2.0
    assert median_mbps(
        [SpeedResult("a", 1.0, True), SpeedResult("b", 99.0, False), SpeedResult("c", 5.0, True), SpeedResult("d", 7.0, True)]
    ) == 5.0


def test_detect_block_status():
    assert detect_block_status("Error 1034 Edge IP Restricted") == "1034"
    assert detect_block_status("error code: 1003") == "1003"
    assert detect_block_status("1034 and 1003") == "1034"
    assert detect_block_status("ok") is None
    assert detect_block_status("serial 10345") is None


def test_head_status_whitelist():
    for s in (200, 204, 301, 302, 303, 307, 308, 401, 403):
        assert head_status_acceptable(s)
    for s in (400, 404, 429, 500, 503):
        assert not head_status_acceptable(s)


def test_should_switch_thresholds():
    assert should_switch(None, 100)
    assert should_switch(0, 100)
    assert should_switch(100, 70)  # exactly 30ms and 30%
    assert not should_switch(100, 70.01)
    assert should_switch(200, 140)  # 30% > 15%, 60ms
    assert not should_switch(1000, 850.1)  # 14.99%
    assert not should_switch(200, 185)  # 7.5% < 15% despite 15ms
