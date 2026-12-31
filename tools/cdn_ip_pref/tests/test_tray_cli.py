from pathlib import Path

import pytest

from cdn_ip_pref.config import Config, save_config
from cdn_ip_pref.service import RunResult
from cdn_ip_pref import tray


def test_status_label_and_interval():
    assert tray.status_label(True, "x").startswith("正在优选")
    assert tray.status_label(False, "上次成功") == "上次成功"
    assert tray.next_run_seconds(0) is None
    assert tray.next_run_seconds(1.5) == 5400.0


def test_build_icon_image_and_available():
    try:
        import pystray  # noqa: F401
        from PIL import Image  # noqa: F401
    except ImportError:
        pytest.skip("tray extra not installed")
    assert tray.tray_available()
    img = tray.build_icon_image()
    assert img.size == (64, 64)


def test_open_path_uses_platform_launcher(tmp_path, monkeypatch):
    target = tmp_path / "x.log"
    calls = []
    monkeypatch.setattr(tray.subprocess, "Popen", lambda args: calls.append(args))
    tray.open_path(target)
    assert target.exists()
    assert calls and calls[0][0] in ("xdg-open", "open")


class FakeService:
    def __init__(self, config_path):
        self.config_path = config_path
        self.config = object()
        self.calls = []

    def run(self, dry_run=False):
        self.calls.append(("run", dry_run))
        return RunResult(ok=True, dry_run=dry_run, decisions=[], entries={}, duration_ms=1.0)

    def format_report(self, res):
        return "summary line\nsecond line"

    def rollback(self):
        self.calls.append(("rollback",))


def test_run_task_once_writes_log_and_reports(tmp_path, monkeypatch):
    p = tmp_path / "config.json"
    save_config(Config(domains=["a.example.com"]), p)
    holder = {}

    def factory(_path):
        holder["svc"] = FakeService(_path)
        return holder["svc"]

    summary = tray.run_task_once(factory, p, dry_run=True)
    assert summary == "summary line"
    assert ("run", True) in holder["svc"].calls
    assert "summary line" in (tmp_path / "cdn-ip-pref.log").read_text(encoding="utf-8")
