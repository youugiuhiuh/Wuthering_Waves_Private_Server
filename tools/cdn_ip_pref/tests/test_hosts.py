from pathlib import Path

import pytest

from cdn_ip_pref.hosts import (
    BEGIN_MARK,
    END_MARK,
    HostsError,
    backup_hosts,
    decode_hosts,
    read_managed_ip,
    replace_block,
    rollback_hosts,
    validate_existing,
    write_hosts,
)


def test_decode_hosts_utf8_bom_and_reject_utf16():
    text, nl = decode_hosts("127.0.0.1 localhost\r\n".encode("utf-8"))
    assert "localhost" in text and nl == "\r\n"
    with pytest.raises(HostsError):
        decode_hosts("x".encode("utf-16"))


def test_replace_block_builds_and_is_idempotent():
    base = "127.0.0.1 localhost\n::1 localhost\n"
    out = replace_block(base, {"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"})
    assert out.startswith(base)
    assert out.count(BEGIN_MARK) == 1 and out.count(END_MARK) == 1
    assert out.index("203.0.113.1 a.example.com") < out.index("203.0.113.2 b.example.com")
    assert replace_block(out, {"b.example.com": "203.0.113.2", "a.example.com": "203.0.113.1"}) == out
    assert read_managed_ip(out, "a.example.com") == "203.0.113.1"


def test_replace_block_empty_removes_block():
    base = "127.0.0.1 localhost\n"
    out = replace_block(base, {"a.example.com": "203.0.113.1"})
    assert replace_block(out, {}) == base


def test_replace_block_preserves_crlf():
    base = "127.0.0.1 localhost\r\n"
    out = replace_block(base, {"a.example.com": "203.0.113.1"}, newline="\r\n")
    assert "\r\n" in out and "\n" not in out.replace("\r\n", "")


@pytest.mark.parametrize(
    "bad",
    [
        f"{BEGIN_MARK}\n1.2.3.4 a.example.com\n",
        f"{END_MARK}\n",
        f"{BEGIN_MARK}\n{BEGIN_MARK}\n{END_MARK}\n",
        f"{BEGIN_MARK}\n1.2.3.4 a.example.com\n{END_MARK}\n{END_MARK}\n",
    ],
)
def test_validate_existing_rejects_bad_markers(bad):
    with pytest.raises(HostsError):
        validate_existing(bad, ["a.example.com"])


def test_validate_existing_block_not_at_end_rejected():
    text = f"{BEGIN_MARK}\n203.0.113.1 a.example.com\n{END_MARK}\n127.0.0.1 localhost\n"
    with pytest.raises(HostsError):
        validate_existing(text, ["a.example.com"])
    assert read_managed_ip(text, "a.example.com") == "203.0.113.1"


def test_validate_existing_conflicts():
    with pytest.raises(HostsError):
        validate_existing("203.0.113.1 a.example.com b.example.com\n", ["a.example.com"])
    with pytest.raises(HostsError):
        validate_existing("203.0.113.1 a.example.com\n", ["a.example.com"])
    with pytest.raises(HostsError):
        validate_existing("2001:db8::1 a.example.com\n", ["a.example.com"])
    with pytest.raises(HostsError):
        validate_existing(
            "# OtherTool BEGIN\n203.0.113.1 a.example.com\n# OtherTool END\n", ["a.example.com"]
        )


def test_validate_existing_returns_managed():
    text = "127.0.0.1 localhost\n" + replace_block("", {"a.example.com": "203.0.113.1"})
    assert validate_existing(text, ["a.example.com"]) == {"a.example.com": "203.0.113.1"}


def test_write_hosts_backup_readback_and_rollback(tmp_path):
    hosts = tmp_path / "hosts"
    backup = tmp_path / "hosts.backup"
    original = "127.0.0.1 localhost\n"
    hosts.write_text(original, encoding="utf-8")
    write_hosts({"a.example.com": "203.0.113.1"}, hosts, backup, ["a.example.com"])
    assert read_managed_ip(hosts.read_text(encoding="utf-8"), "a.example.com") == "203.0.113.1"
    assert backup.read_text(encoding="utf-8") == original
    rollback_hosts(hosts, backup)
    assert hosts.read_text(encoding="utf-8") == original


def test_rollback_without_backup_errors(tmp_path):
    with pytest.raises(HostsError):
        rollback_hosts(tmp_path / "hosts", tmp_path / "missing")


def test_write_hosts_failure_keeps_original(tmp_path, monkeypatch):
    hosts = tmp_path / "hosts"
    backup = tmp_path / "hosts.backup"
    original = "127.0.0.1 localhost\n"
    hosts.write_text(original, encoding="utf-8")

    def boom(_src, _dst):
        raise OSError("disk full")

    monkeypatch.setattr("cdn_ip_pref.hosts.os.replace", boom)
    with pytest.raises(HostsError):
        write_hosts({"a.example.com": "203.0.113.1"}, hosts, backup, ["a.example.com"])
    assert hosts.read_text(encoding="utf-8") == original


def test_write_hosts_roundtrip_bom(tmp_path):
    hosts = tmp_path / "hosts"
    backup = tmp_path / "hosts.backup"
    hosts.write_bytes(b"\xef\xbb\xbf127.0.0.1 localhost\n")
    write_hosts({"a.example.com": "203.0.113.1"}, hosts, backup, ["a.example.com"])
    raw = hosts.read_bytes()
    assert raw.startswith(b"\xef\xbb\xbf")
    assert read_managed_ip(decode_hosts(raw)[0], "a.example.com") == "203.0.113.1"
