"""Safe system hosts rewriting with a managed block, backup and rollback."""

from __future__ import annotations

import ipaddress
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

BEGIN_MARK = "# >>> cdn-ip-pref begin"
END_MARK = "# <<< cdn-ip-pref end <<<"
_OTHER_BEGIN = re.compile(r"^\s*#.*\bbegin\b", re.IGNORECASE)
_OTHER_END = re.compile(r"^\s*#.*\bend\b", re.IGNORECASE)


class HostsError(ValueError):
    pass


def system_hosts_path() -> Path:
    if sys.platform == "win32":
        root = os.environ.get("SystemRoot") or r"C:\Windows"
        return Path(root) / "System32" / "drivers" / "etc" / "hosts"
    return Path("/etc/hosts")


def decode_hosts(raw: bytes) -> tuple[str, str]:
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        raise HostsError("UTF-16 hosts file is not supported")
    if raw.startswith(b"\xef\xbb\xbf"):
        body = raw[3:]
        try:
            text = body.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise HostsError("hosts file is not valid UTF-8") from exc
        try:
            text_bom = raw.decode("utf-8-sig")
        except UnicodeDecodeError as exc:
            raise HostsError("hosts file is not valid UTF-8") from exc
        text = text_bom
    else:
        if b"\x00" in raw:
            raise HostsError("hosts file looks binary/UTF-16, refusing to edit")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise HostsError("hosts file is not UTF-8/ASCII") from exc
    newline = "\r\n" if "\r\n" in text else "\n"
    return text, newline


def _strip_block_lines(lines: list[str]) -> tuple[list[str], list[str]]:
    begins = [i for i, l in enumerate(lines) if l.strip() == BEGIN_MARK]
    ends = [i for i, l in enumerate(lines) if l.strip() == END_MARK]
    if not begins and not ends:
        return lines, []
    if len(begins) != 1 or len(ends) != 1:
        raise HostsError("managed hosts block markers are unbalanced")
    b, e = begins[0], ends[0]
    if b > e:
        raise HostsError("managed hosts block END precedes BEGIN")
    if any(line.strip() for line in lines[e + 1 :]):
        raise HostsError("managed hosts block must be at the end of hosts file")
    return lines[:b] + lines[e + 1 :], lines[b + 1 : e]


def validate_existing(text: str, managed_domains: list[str]) -> dict[str, str]:
    lines = text.splitlines()
    outside, block = _strip_block_lines(lines)
    managed: dict[str, str] = {}
    for line in block:
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        parts = s.split()
        if len(parts) != 2:
            raise HostsError(f"invalid managed hosts line: {line!r}")
        try:
            ip = ipaddress.ip_address(parts[0])
        except ValueError as exc:
            raise HostsError(f"invalid IP in managed block: {parts[0]}") from exc
        if ip.version != 4:
            raise HostsError("managed block only allows IPv4")
        managed[parts[1].lower()] = parts[0]

    domains = {d.lower() for d in managed_domains}
    in_other = False
    for lineno, line in enumerate(outside, 1):
        s = line.strip()
        if _OTHER_BEGIN.match(s) and BEGIN_MARK not in s and "cdn-ip-pref" not in s:
            in_other = True
            continue
        if _OTHER_END.match(s) and END_MARK not in s and "cdn-ip-pref" not in s:
            in_other = False
            continue
        if not s or s.startswith("#"):
            continue
        body = s.split("#", 1)[0].strip()
        if not body:
            continue
        parts = body.split()
        if len(parts) < 2:
            continue
        ip_token = parts[0]
        host_tokens = [p.lower() for p in parts[1:]]
        if not domains.intersection(host_tokens):
            continue
        if in_other:
            raise HostsError(f"another tool block at line {lineno} manages a protected domain")
        if ":" in ip_token:
            raise HostsError(f"IPv6 mapping for protected domain at line {lineno}")
        if len(parts) > 2:
            raise HostsError(f"multi-alias line for protected domain at line {lineno}")
        raise HostsError(f"existing mapping outside managed block for protected domain at line {lineno}")
    return managed


def replace_block(text: str, entries: dict[str, str], newline: str | None = None) -> str:
    nl = newline or ("\r\n" if "\r\n" in text else "\n")
    lines = text.splitlines()
    outside, _ = _strip_block_lines(lines)
    # drop trailing empty lines from outside; normalize to a single newline before block
    while outside and outside[-1].strip() == "":
        outside.pop()
    out = nl.join(outside)
    if out:
        out += nl
    if entries:
        out += BEGIN_MARK + nl
        for domain in sorted(entries):
            out += f"{entries[domain]} {domain}" + nl
        out += END_MARK + nl
    return out


def read_managed_ip(text: str, domain: str) -> str | None:
    lines = text.splitlines()
    begins = [i for i, l in enumerate(lines) if l.strip() == BEGIN_MARK]
    ends = [i for i, l in enumerate(lines) if l.strip() == END_MARK]
    if not begins and not ends:
        return None
    if len(begins) != 1 or len(ends) != 1 or begins[0] > ends[0]:
        raise HostsError("managed hosts block markers are unbalanced")
    block = lines[begins[0] + 1 : ends[0]]
    for line in block:
        parts = line.split()
        if len(parts) == 2 and parts[1].lower() == domain.lower():
            return parts[0]
    return None


def backup_hosts(hosts_path: Path, backup_path: Path) -> None:
    backup_path = Path(backup_path)
    backup_path.parent.mkdir(parents=True, exist_ok=True)
    if hosts_path.exists():
        shutil.copy2(hosts_path, backup_path)
    else:
        backup_path.write_bytes(b"")


def _atomic_write(path: Path, data: bytes, mode: int | None = None) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".cdn-ip-pref.", dir=str(path.parent))
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        if mode is not None:
            try:
                os.chmod(tmp, mode)
            except OSError:
                pass
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            try:
                tmp.unlink()
            except OSError:
                pass


def write_hosts(
    entries: dict[str, str],
    hosts_path: Path,
    backup_path: Path,
    protected_domains: list[str] | None = None,
) -> None:
    hosts_path = Path(hosts_path)
    raw = hosts_path.read_bytes() if hosts_path.exists() else b""
    text, nl = decode_hosts(raw) if raw else ("", "\n")
    validate_existing(text, list(protected_domains or entries.keys()))
    new_text = replace_block(text, entries, nl)
    new_raw = (b"\xef\xbb\xbf" if raw.startswith(b"\xef\xbb\xbf") else b"") + new_text.encode("utf-8")
    if new_raw == raw:
        return
    backup_hosts(hosts_path, backup_path)
    mode = hosts_path.stat().st_mode & 0o7777 if hosts_path.exists() else None
    try:
        _atomic_write(hosts_path, new_raw, mode)
        check = hosts_path.read_bytes()
        if check != new_raw:
            raise HostsError("hosts read-back verification failed")
    except HostsError:
        if hosts_path.exists() and hosts_path.read_bytes() != raw:
            _atomic_write(hosts_path, raw, mode)
        raise
    except OSError as exc:
        if hosts_path.exists() and hosts_path.read_bytes() != raw:
            try:
                _atomic_write(hosts_path, raw, mode)
            except OSError:
                pass
        raise HostsError(
            f"cannot write hosts {hosts_path}: {exc} (run as administrator/root)"
        ) from exc


def rollback_hosts(hosts_path: Path, backup_path: Path) -> None:
    backup_path = Path(backup_path)
    if not backup_path.exists():
        raise HostsError(f"backup not found: {backup_path}")
    raw = backup_path.read_bytes()
    try:
        decode_hosts(raw)
    except HostsError as exc:
        raise HostsError(f"invalid hosts backup: {exc}") from exc
    hosts_path = Path(hosts_path)
    mode = hosts_path.stat().st_mode & 0o7777 if hosts_path.exists() else None
    try:
        _atomic_write(hosts_path, raw, mode)
        if hosts_path.read_bytes() != raw:
            raise HostsError("rollback verification failed")
    except HostsError:
        raise
    except OSError as exc:
        raise HostsError(f"cannot rollback hosts: {exc}") from exc


def flush_dns() -> None:
    try:
        if sys.platform == "win32":
            subprocess.run(
                ["ipconfig", "/flushdns"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
                check=False,
            )
        elif sys.platform.startswith("linux"):
            for cmd in (["resolvectl", "flush-caches"], ["systemd-resolve", "--flush-caches"]):
                try:
                    subprocess.run(
                        cmd,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=5,
                        check=False,
                    )
                    break
                except (OSError, subprocess.TimeoutExpired):
                    continue
    except (OSError, subprocess.TimeoutExpired):
        pass
