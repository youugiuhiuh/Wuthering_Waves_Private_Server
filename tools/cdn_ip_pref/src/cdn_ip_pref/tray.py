"""Optional pystray system tray UI (imports pystray/Pillow lazily)."""

from __future__ import annotations

import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Callable

from cdn_ip_pref.config import load_config
from cdn_ip_pref.service import Service


def tray_available() -> bool:
    try:
        import PIL  # noqa: F401
        import pystray  # noqa: F401
    except ImportError:
        return False
    return True


def status_label(running: bool, last_summary: str) -> str:
    if running:
        return "正在优选...（后台运行）"
    return last_summary or "尚未运行"


def next_run_seconds(interval_hours: float) -> float | None:
    if interval_hours <= 0:
        return None
    return interval_hours * 3600.0


def build_icon_image():
    from PIL import Image, ImageDraw

    img = Image.new("RGBA", (64, 64), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)
    draw.ellipse((4, 4, 60, 60), fill=(24, 90, 157, 255))
    draw.ellipse((16, 16, 48, 48), fill=(255, 255, 255, 255))
    draw.ellipse((24, 24, 40, 40), fill=(24, 90, 157, 255))
    return img


def open_path(path: Path) -> None:
    if not path.exists() and path.suffix == ".log":
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
    if sys.platform == "win32":
        os.startfile(str(path))  # type: ignore[attr-defined]
    elif sys.platform == "darwin":
        subprocess.Popen(["open", str(path)])
    else:
        subprocess.Popen(["xdg-open", str(path)])


def run_task_once(
    service_factory: Callable[[Path], Service],
    config_path: Path,
    dry_run: bool,
) -> str:
    """Run one service task; return human summary. Raises on config/write errors."""
    cfg = load_config(config_path)
    service = service_factory(config_path)
    # service_factory normally reads config itself; prefer service's config if already built
    if getattr(service, "config", None) is None:
        service = Service(cfg, config_path.parent)
    res = service.run(dry_run=dry_run)
    report = service.format_report(res)
    log = config_path.parent / "cdn-ip-pref.log"
    try:
        log.parent.mkdir(parents=True, exist_ok=True)
        with log.open("a", encoding="utf-8") as fh:
            fh.write(report + "\n")
    except OSError:
        pass
    if not res.ok:
        raise RuntimeError(res.error or "run failed")
    return report.splitlines()[0] if report else "完成"


def _open_default(config_path: Path, service_factory) -> str:
    """Open config file; kept separate to be mockable in tests."""
    open_path(config_path)
    return "config"


def run_tray(config_path: Path, service_factory: Callable[[Path], Service] | None = None) -> None:
    try:
        import pystray
        from PIL import Image  # noqa: F401
    except ImportError as exc:
        raise ImportError("pystray and Pillow are required") from exc

    config_path = Path(config_path)
    config_dir = config_path.parent
    if service_factory is None:

        def service_factory(path: Path) -> Service:
            cfg = load_config(path)
            return Service(cfg, path.parent)

    state = {"running": False, "summary": "尚未运行"}
    stop_event = threading.Event()
    lock = threading.Lock()

    def snapshot_running() -> bool:
        with lock:
            return bool(state["running"])

    def update_ui(icon) -> None:
        try:
            icon.update_menu()
            icon.title = status_label(snapshot_running(), state["summary"])
        except Exception:
            pass

    def notify(icon, text: str) -> None:
        if not getattr(icon, "HAS_NOTIFICATION", False):
            return
        try:
            icon.notify(text, "cdn-ip-pref")
        except Exception:
            pass

    def worker(icon, task: Callable[[], str]) -> None:
        with lock:
            if state["running"]:
                return
            state["running"] = True
        update_ui(icon)
        try:
            summary = task()
            state["summary"] = summary
            notify(icon, summary)
        except Exception as exc:
            state["summary"] = f"失败: {exc}"
            notify(icon, state["summary"])
        finally:
            with lock:
                state["running"] = False
            update_ui(icon)

    def do_apply(icon, _item) -> None:
        threading.Thread(
            target=worker,
            args=(icon, lambda: run_task_once(service_factory, config_path, dry_run=False)),
            daemon=True,
        ).start()

    def do_dry(icon, _item) -> None:
        threading.Thread(
            target=worker,
            args=(icon, lambda: run_task_once(service_factory, config_path, dry_run=True)),
            daemon=True,
        ).start()

    def do_rollback(icon, _item) -> None:
        def task() -> str:
            svc = service_factory(config_path)
            svc.rollback()
            return "已回滚 hosts 备份"

        threading.Thread(target=worker, args=(icon, task), daemon=True).start()

    def do_open_config(icon, _item) -> None:
        _open_default(config_path, service_factory)

    def do_open_log(icon, _item) -> None:
        open_path(config_dir / "cdn-ip-pref.log")

    def do_exit(icon, _item) -> None:
        stop_event.set()
        icon.stop()

    menu = pystray.Menu(
        pystray.MenuItem(lambda _item: status_label(snapshot_running(), state["summary"]), None, enabled=False),
        pystray.Menu.SEPARATOR,
        pystray.MenuItem("立即优选并写入", do_apply),
        pystray.MenuItem("仅测速（不写入）", do_dry),
        pystray.MenuItem("回滚上次备份", do_rollback),
        pystray.Menu.SEPARATOR,
        pystray.MenuItem("打开配置", do_open_config),
        pystray.MenuItem("打开日志", do_open_log),
        pystray.MenuItem("退出", do_exit),
    )
    icon = pystray.Icon("cdn-ip-pref", build_icon_image(), "cdn-ip-pref", menu)

    def scheduler() -> None:
        last_run = 0.0
        while not stop_event.is_set():
            try:
                cfg = load_config(config_path)
                wait = next_run_seconds(cfg.auto_interval_hours)
            except Exception:
                wait = 60.0
            if wait is None:
                last_run = 0.0
                if stop_event.wait(5.0):
                    return
                continue
            if last_run == 0.0:
                last_run = time.monotonic()
            remaining = last_run + wait - time.monotonic()
            if remaining > 0:
                if stop_event.wait(min(5.0, remaining)):
                    return
                continue
            with lock:
                if state["running"]:
                    last_run = time.monotonic()
                    continue
                state["running"] = True
            update_ui(icon)
            try:
                state["summary"] = run_task_once(service_factory, config_path, dry_run=False)
            except Exception as exc:
                state["summary"] = f"失败: {exc}"
            finally:
                with lock:
                    state["running"] = False
                last_run = time.monotonic()
            update_ui(icon)

    def setup(ic) -> None:
        ic.visible = True
        threading.Thread(target=scheduler, daemon=True).start()

    icon.run(setup=setup)
    stop_event.set()
