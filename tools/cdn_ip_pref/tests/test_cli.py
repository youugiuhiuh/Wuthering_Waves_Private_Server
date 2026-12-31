import json
import time

import pytest

from cdn_ip_pref import cli
from cdn_ip_pref.config import Config, load_config, save_config
from cdn_ip_pref.service import RunResult


class FakeService:
    instances = []
    run_result = RunResult(ok=True, dry_run=False, decisions=[], entries={}, duration_ms=1.0)

    def __init__(self, cfg, config_dir):
        self.cfg = cfg
        self.config_dir = config_dir
        self.calls = []
        FakeService.instances.append(self)

    def run(self, dry_run=False, plan=False):
        self.calls.append(("run", dry_run, plan))
        res = RunResult(
            ok=self.run_result.ok,
            dry_run=dry_run or plan,
            decisions=self.run_result.decisions,
            entries=self.run_result.entries,
            error=self.run_result.error,
            duration_ms=1.0,
        )
        return res

    def rollback(self):
        self.calls.append(("rollback",))

    def format_report(self, res):
        return "ok report"

    def result_as_dict(self, res):
        return {"ok": res.ok, "dry_run": res.dry_run, "entries": res.entries}


def _cfg_file(tmp_path):
    p = tmp_path / "config.json"
    save_config(Config(domains=["a.example.com"]), p)
    return p


def test_init_writes_sample(tmp_path):
    p = tmp_path / "sub" / "config.json"
    assert cli.main(["--init", "--config", str(p)]) == 0
    assert p.exists()
    raw = json.loads(p.read_text(encoding="utf-8"))
    assert raw["domains"] == []


def test_version(capsys):
    assert cli.main(["--version"]) == 0
    assert capsys.readouterr().out.strip()


def test_dry_run_calls_service(tmp_path, monkeypatch):
    p = _cfg_file(tmp_path)
    FakeService.instances.clear()
    monkeypatch.setattr(cli, "Service", FakeService)
    assert cli.main(["--config", str(p), "--dry-run"]) == 0
    svc = FakeService.instances[0]
    assert ("run", True, False) in svc.calls
    assert (tmp_path / "cdn-ip-pref.log").exists()


def test_plan_prints_json(tmp_path, monkeypatch, capsys):
    p = _cfg_file(tmp_path)
    FakeService.instances.clear()
    monkeypatch.setattr(cli, "Service", FakeService)
    assert cli.main(["--config", str(p), "--plan"]) == 0
    data = json.loads(capsys.readouterr().out)
    assert data["ok"] is True


def test_rollback_works_without_valid_config(tmp_path, monkeypatch):
    p = tmp_path / "missing.json"
    called = []
    monkeypatch.setattr(cli, "rollback_hosts", lambda h, b: called.append((h, b)))
    monkeypatch.setattr(cli, "system_hosts_path", lambda: tmp_path / "hosts")
    monkeypatch.setattr(cli, "flush_dns", lambda: None)
    assert cli.main(["--config", str(p), "--rollback"]) == 0
    assert called and called[0][1] == tmp_path / "hosts.backup"


def test_init_refuses_overwrite_without_force(tmp_path, capsys):
    p = _cfg_file(tmp_path)
    assert cli.main(["--init", "--config", str(p)]) == 2
    assert "already exists" in capsys.readouterr().err
    assert cli.main(["--init", "--force", "--config", str(p)]) == 0


def test_bad_config_returns_2(tmp_path, capsys):
    p = tmp_path / "bad.json"
    p.write_text(json.dumps({"domains": []}), encoding="utf-8")
    assert cli.main(["--config", str(p)]) == 2
    assert "config error" in capsys.readouterr().err


def test_tray_missing_dependency_hint(tmp_path, monkeypatch, capsys):
    p = _cfg_file(tmp_path)

    def boom(_path):
        raise ImportError("pystray and Pillow are required")

    monkeypatch.setattr("cdn_ip_pref.tray.run_tray", boom)
    assert cli.main(["--config", str(p), "--tray"]) == 2
    assert "uv sync --extra tray" in capsys.readouterr().err


def test_loop_stops_on_keyboard_interrupt(tmp_path, monkeypatch):
    p = _cfg_file(tmp_path)
    FakeService.instances.clear()
    monkeypatch.setattr(cli, "Service", FakeService)
    monkeypatch.setattr(cli.time, "sleep", lambda _s: (_ for _ in ()).throw(KeyboardInterrupt()))
    assert cli.main(["--config", str(p), "--loop", "1"]) == 130
    assert len([c for c in FakeService.instances[0].calls if c[0] == "run"]) == 1
