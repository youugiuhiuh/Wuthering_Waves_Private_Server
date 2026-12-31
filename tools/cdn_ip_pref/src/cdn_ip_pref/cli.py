"""CLI entry point for cdn-ip-pref."""

from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

from cdn_ip_pref import __version__
from cdn_ip_pref.config import default_config_path, init_config, load_config
from cdn_ip_pref.hosts import HostsError, flush_dns, rollback_hosts, system_hosts_path
from cdn_ip_pref.service import Service


def _build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="cdn-ip-pref", description="Cloudflare edge IP preference -> hosts")
    p.add_argument("--config", type=Path, default=None, help="path to JSON config")
    p.add_argument("--init", action="store_true", help="write an editable sample config and exit")
    p.add_argument("--force", action="store_true", help="with --init: overwrite existing config")
    p.add_argument("--once", action="store_true", help="run one apply pass (default)")
    p.add_argument("--dry-run", action="store_true", help="scan and print decisions without writing hosts")
    p.add_argument("--plan", action="store_true", help="scan and print JSON plan without writing hosts")
    p.add_argument("--rollback", action="store_true", help="restore hosts from the last backup")
    p.add_argument("--loop", type=float, metavar="SECONDS", default=0.0, help="run repeatedly every N seconds")
    p.add_argument("--tray", action="store_true", help="run system tray app (requires tray extra)")
    p.add_argument("--no-tray", action="store_true", help="force headless CLI mode")
    p.add_argument("--version", action="store_true", help="print version")
    return p


def _log_line(config_dir: Path, text: str) -> None:
    try:
        config_dir.mkdir(parents=True, exist_ok=True)
        path = config_dir / "cdn-ip-pref.log"
        stamp = time.strftime("%Y-%m-%d %H:%M:%S")
        with path.open("a", encoding="utf-8") as fh:
            fh.write(f"[{stamp}] {text}\n")
    except OSError:
        pass


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    if args.version:
        print(__version__)
        return 0
    config_path = Path(args.config) if args.config else default_config_path()
    config_dir = config_path.parent

    if args.init:
        if config_path.exists() and not args.force:
            print(f"config already exists: {config_path} (use --force to overwrite)", file=sys.stderr)
            return 2
        try:
            init_config(config_path)
        except OSError as exc:
            print(f"cannot write config: {exc}", file=sys.stderr)
            return 2
        print(f"wrote sample config: {config_path}")
        print("edit domains, then run: uv run cdn-ip-pref --dry-run")
        return 0

    if args.tray and not args.no_tray:
        try:
            from cdn_ip_pref.tray import run_tray

            run_tray(config_path)
            return 0
        except ImportError as exc:
            print(
                f"tray dependency missing ({exc}); install with: uv sync --extra tray",
                file=sys.stderr,
            )
            return 2
        except Exception as exc:
            print(f"tray failed: {exc}", file=sys.stderr)
            return 2

    if args.rollback:
        backup_path = config_dir / "hosts.backup"
        try:
            rollback_hosts(system_hosts_path(), backup_path)
            flush_dns()
        except HostsError as exc:
            print(f"rollback failed: {exc}", file=sys.stderr)
            return 1
        print("hosts rolled back from backup")
        _log_line(config_dir, "hosts rolled back from backup")
        return 0

    try:
        cfg = load_config(config_path)
    except ValueError as exc:
        print(f"config error: {exc}", file=sys.stderr)
        return 2

    svc = Service(cfg, config_dir)

    def run_once(dry: bool, plan: bool) -> int:
        res = svc.run(dry_run=dry, plan=plan)
        if plan:
            print(json.dumps(svc.result_as_dict(res), ensure_ascii=False, indent=2))
        else:
            report = svc.format_report(res)
            print(report)
            _log_line(config_dir, report)
        return 0 if res.ok else 1

    try:
        if args.plan:
            return run_once(dry=False, plan=True)
        if args.dry_run:
            return run_once(dry=True, plan=False)
        if args.loop > 0:
            while True:
                run_once(dry=False, plan=False)
                time.sleep(args.loop)
        return run_once(dry=False, plan=False)
    except KeyboardInterrupt:
        return 130
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
