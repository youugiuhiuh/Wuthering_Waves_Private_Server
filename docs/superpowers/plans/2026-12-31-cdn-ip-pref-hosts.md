# CDN IP Pref (uv + 托盘 hosts 优选) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 跨平台 Python 工具：扫描 Cloudflare 官方 IPv4 边缘、TTFB/吞吐/逐域名校验后安全写系统 hosts 受管区块，带 uv 管理与可选托盘。

**Architecture:** `tools/cdn_ip_pref/` 独立 uv 项目，src 布局分包：`config`（JSON/校验）、`net`（原始 socket + ssl + 直连网卡绑定）、`select`（抽样/排序/机房分层/阈值/1034 识别）、`hosts`（受管区块/备份/原子写/回滚）、`service`（流水线编排与报告）、`cli`、`tray`（可选 pystray）。核心与测试不依赖托盘库，托盘为 optional extra。

**Tech Stack:** Python >=3.10、uv、stdlib(socket/ssl/json/argparse/ipaddress/concurrent.futures)、optional: pystray + Pillow、test: pytest（uv dev dependency）。

**Spec:** `docs/superpowers/specs/2026-12-31-cdn-ip-pref-hosts-design.md`

## Global Constraints

- 只用 uv 管理依赖：创建 `pyproject.toml`、`uv.lock`；`uv add`/`uv remove` 修改依赖；运行/测试用 `uv run ...`。
- 仅 Python 标准库用于核心/CLI；`pystray`/`Pillow` 放 `[project.optional-dependencies] tray`。
- 全程禁用代理环境变量与系统代理，不做 DNS 解析（除基线 DNS 回退需在 CF 网段内校验）；CF 官方 15 个 IPv4 段内置。
- `require_direct=true` fail-closed：Linux `SO_BINDTODEVICE`(SOL_SOCKET=25)；Windows `IP_UNICAST_IF`(IPPROTO_IP=31, 接口索引网络字节序 `struct.pack('!I', idx)`)；绑定失败不得回退未绑定。
- hosts 只改受管区块，必须备份 + 原子替换 + 读回校验；UTF-8/ASCII 才允许；冲突/标记异常中止且不写。
- 写 hosts 需管理员/root；`--dry-run`/`--plan`/`--rollback` 行为明确；默认只写 1 个 IP。
- 不做 IPv6 优选、不做 tracker 导入、首版不接 CFST、不改客户端配置。
- 每个模块一颗文件，测试文件与之对应；不得并发修改同一文件。

## File Structure

```
tools/cdn_ip_pref/
  pyproject.toml        # uv 项目/入口 cdn-ip-pref
  uv.lock
  README.md
  src/cdn_ip_pref/
    __init__.py
    config.py           # Config dataclass / load / save / init / 校验 / 默认段
    net.py              # Outbound 解析与绑定；direct_socket/tls_http/trace/download
    select.py           # 抽样、过滤、机房分层、吞吐排名、阈值、状态/1034/429
    hosts.py            # hosts 解析/校验/受管区块/备份/原子写/回滚
    service.py          # 流水线编排、逐域名决策、计划、报告、日志
    cli.py              # argparse 入口、--init/--dry-run/--plan/--rollback/--loop/--tray
    tray.py             # pystray 托盘（lazy import）
  tests/
    test_config.py
    test_net.py
    test_select.py
    test_hosts.py
    test_service.py
    test_tray_cli.py
```

## Review Focus

- 绑定失败/权限不足/未知网卡/非 Linux+Windows 平台必须明确报错且绝不降级为普通 socket。
- 非 CF 官方段 IP、非法域名、空 domains、端口越界、非法数值配置必须拒绝。
- 受管区块缺失 END、重复 BEGIN/END、孤立 END、区块外多别名行、已有 IPv6 映射、其他工具区块含受管域名必须中止不写。
- 403/503 响应体含 1034/1003 必须判不可用；连续 2 次 429 必须保留旧映射并跳过，不删除/不切换。
- hosts 写入中途失败/读回不一致不得留下半截文件；rollback 无备份要明确报错。

---

### Task 1: uv 项目脚手架 + config.py

**Files:**
- Create: `tools/cdn_ip_pref/pyproject.toml`, `tools/cdn_ip_pref/src/cdn_ip_pref/__init__.py`, `tools/cdn_ip_pref/src/cdn_ip_pref/config.py`, `tools/cdn_ip_pref/tests/test_config.py`

**Interfaces:**
- Produces:
  - `DEFAULT_IP_RANGES: tuple[str, ...]`（15 个 CF IPv4 段）
  - `@dataclass Config` 字段：`domains:list[str], port:int=443, ip_ranges:list[str]=[], max_candidates:int=256, attempts:int=2, max_workers:int=64, max_latency_ms:float=500.0, max_loss:float=0.05, throughput_top:int=32, candidates_per_domain:int=3, download_test:bool=True, download_bytes:int=1_000_000, final_bytes:int=2_000_000, final_rounds:int=3, outbound_interface:str="", require_direct:bool=True, min_improvement_pct:float=15.0, min_improvement_ms:float=30.0, auto_interval_hours:float=0.0`
  - `default_config_path() -> Path`, `load_config(path) -> Config`, `save_config(cfg, path)`, `init_config(path) -> Path`, `validate_domains(list[str]) -> list[str]`
- [ ] Step 1: 用 `uv init --package --name cdn-ip-pref --python '>=3.10' tools/cdn_ip_pref`（或等价手写 pyproject + uv lock），`uv add --dev pytest`，配置 `[project.optional-dependencies] tray = ["pystray>=0.19", "Pillow>=10"]` 与 script `cdn-ip-pref = "cdn_ip_pref.cli:main"`；生成 `uv.lock`。
- [ ] Step 2: 写 `tests/test_config.py` 失败测试：默认段数量 15 且可解析为 IPv4 网络；空 domains / 非 ASCII / 非法域名 / null 字节 / 越界端口 / 非法 loss / 非法 range 都抛 ValueError；`init_config` 写出后再 `load_config` 得到默认值；`save_config` 往返一致。
- [ ] Step 3: 运行 `cd tools/cdn_ip_pref && uv run pytest tests/test_config.py -v` 确认 RED。
- [ ] Step 4: 实现 `config.py`（含示例配置写盘、`domains` 大小写归一、去重、默认 `ip_ranges` 回填 DEFAULT）。
- [ ] Step 5: `uv run pytest tests/test_config.py -v` PASS，`uv run python -c "from cdn_ip_pref.config import Config; print(Config())"`。
- [ ] Step 6: commit。

### Task 2: select.py 纯逻辑

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/select.py`, `tools/cdn_ip_pref/tests/test_select.py`

**Interfaces:**
- Produces:
  - `@dataclass Candidate(ip:str, latency_ms:float, loss:float, colo:str)`
  - `@dataclass SpeedResult(ip:str, speed_mbps:float, valid:bool)`
  - `sample_candidates(ranges: list[str], max_candidates: int, rng: random.Random | None = None) -> list[str]`（每 /24 一个随机 IPv4 主机，去重，超限随机抽）
  - `filter_candidates(items: list[Candidate], max_latency_ms: float, max_loss: float) -> list[Candidate]`（过滤后按 latency 升序）
  - `stratified_by_colo(candidates: list[Candidate], top_n: int) -> list[Candidate]`（按 colo 分组、组内延迟排序、轮转）
  - `is_valid_download(status: int, received: int, expected: int, ratio: float = 0.95) -> bool`（仅 200/206 且 received>=expected*ratio）
  - `median_mbps(results: list[SpeedResult]) -> float`（只取 valid 非空，偶数取平均）
  - `detect_block_status(body: str) -> str | None`（含 1034/1003 返回对应码，优先 1034）
  - `head_status_acceptable(status: int) -> bool`（{200,204,301,302,303,307,308,401,403}）
  - `should_switch(baseline_ms: float | None, candidate_ms: float, pct: float = 15.0, min_ms: float = 30.0) -> bool`（baseline None/<=0 -> True；改善绝对值和百分比都达标才 True，边界用 1e-9 容差）
- [ ] Step 1: 写 `tests/test_select.py`：固定 seed 抽样只含 CF 段、不超限、数量正确；过滤边界 loss==max_loss 保留 / latency 超限剔除；机房轮转顺序；下载 206 且 95% 通过、200 但 94% 不过、302 不过；median 偶数/空；1034/1003 检测；HEAD 白名单；should_switch 恰好 15%/30ms 通过、差 0.01ms 或 14.96% 不通过、baseline 失败通过。
- [ ] Step 2: RED 确认。
- [ ] Step 3: 实现 `select.py`。
- [ ] Step 4: GREEN，commit。

### Task 3: hosts.py 安全写入

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/hosts.py`, `tools/cdn_ip_pref/tests/test_hosts.py`

**Interfaces:**
- Produces:
  - `BEGIN_MARK = "# >>> cdn-ip-pref begin"`, `END_MARK = "# <<< cdn-ip-pref end <<<"`
  - `HostsError(ValueError)`
  - `system_hosts_path() -> Path`
  - `decode_hosts(raw: bytes) -> tuple[str, str]`（返回 text, newline；UTF-16/其他编码抛 HostsError；支持 UTF-8 BOM/ASCII）
  - `validate_existing(text: str, managed_domains: list[str]) -> dict[str, str]`（检查标记配对/位置/冲突；返回受管区块当前 domain->ip）
  - `replace_block(text: str, entries: dict[str, str], newline: str | None = None) -> str`（保留区块外内容；按 domain 排序渲染受管区块；空 entries 则删除区块）
  - `read_managed_ip(text: str, domain: str) -> str | None`
  - `backup_hosts(hosts_path: Path, backup_path: Path) -> None`
  - `write_hosts(entries, hosts_path, backup_path) -> None`（validate→备份→临时同目录→os.replace→读回一致；失败恢复原文件）
  - `rollback_hosts(hosts_path, backup_path) -> None`（无备份 HostsError）
  - `flush_dns() -> None`（best effort，平台命令）
- [ ] Step 1: 写 `tests/test_hosts.py`：无标记→建块；已有正确区块→幂等替换；保留外部行与行尾/空白；缺 END/重复 BEGIN/孤立 END/嵌套→HostsError；区块外受影响域名多别名行→HostsError；受影响域名已有 IPv6 行→HostsError；其他工具 BEGIN/END 含域→HostsError；UTF-16→HostsError；BOM 保留；write_hosts 备份/读回/失败不改原文件（monkeypatch replace 抛错验证原内容未变）；rollback 恢复；空 entries 删块。
- [ ] Step 2: RED。
- [ ] Step 3: 实现 `hosts.py`。
- [ ] Step 4: GREEN，commit。

### Task 4: net.py 直连绑定与 HTTP 探测

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/net.py`, `tools/cdn_ip_pref/tests/test_net.py`

**Interfaces:**
- Produces:
  - `@dataclass Outbound(interface: str, index: int | None)`
  - `DirectBindError(RuntimeError)`
  - `HttpResult(status:int, headers:dict[str,str], body:bytes, ttfb_ms:float, total_ms:float)`
  - `TraceResult(ok:bool, latency_ms:float, colo:str, error:str)`
  - `linux_default_interface(route_text: str) -> str | None`（纯函数，解析 /proc/net/route，排除 tun/utun/wg/sing/tap/docker/veth/lo，取最小 metric）
  - `select_windows_interface(routes: list[tuple[int,str,int]]) -> Outbound | None`（纯函数，排除虚拟别名，最小 metric）
  - `resolve_outbound(configured: str, platform: str | None = None) -> Outbound`（Linux name；Windows 数字/if_nameindex/PowerShell 别名；自动探测；失败 raise DirectBindError）
  - `apply_outbound(sock: socket.socket, outbound: Outbound, platform: str | None = None) -> None`（Linux SO_BINDTODEVICE 25；Windows IP_UNICAST_IF 31 + `struct.pack('!I', index)`；其他平台/失败 raise DirectBindError）
  - `tls_http(ip, port, sni, host, method, path, outbound, timeout=6.0, headers=None, max_body=1024*1024) -> HttpResult`
  - `trace_probe(ip, port, domain, outbound, timeout=6.0) -> TraceResult`
  - `download_probe(ip, port, outbound, bytes_count, timeout=15.0) -> tuple[int,int]`（SNI/Host=speed.cloudflare.com，GET /__down?bytes=N，返回 status, 收到字节）
- [ ] Step 1: 写 `tests/test_net.py`（离线）：/proc/net/route 样例含 tun0/eth0/wg0 选 eth0；全 tun 返回 None；Windows route 样例选物理；`apply_outbound` monkeypatch socket 验证 Linux `setsockopt(SOL_SOCKET,25,b'eth0\0')`、Windows `setsockopt(IPPROTO_IP,31, b'\0\0\0\x0a')`、失败抛 DirectBindError、平台不支持抛错；启动本地 TLS 自签名? 用 monkeypatch ssl.socket 或本地明文? 用 `socket` 注入 fake SSLContext/连接测试 tls_http 解析响应、ttfb、不读代理 env（monkeypatch env 后结果不变）、trace 返回 colo/失败；下载要求 200/206 与字节读取。另建 `test_net_integration` 可选本地假 TLS? 首版用 fake 足够。
- [ ] Step 2: RED。
- [ ] Step 3: 实现 `net.py`（原始 socket+ssl，禁止 urllib/proxy；SSLContext `create_default_context` 校验证书；超时；HTTP/1.1 Host/Connection: close）。
- [ ] Step 4: GREEN，commit。

### Task 5: service.py 流水线与逐域名决策

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/service.py`, `tools/cdn_ip_pref/tests/test_service.py`

**Interfaces:**
- Produces:
  - `@dataclass Decision(domain:str, action:str, candidate_ip:str|None, baseline_ip:str|None, baseline_ms:float|None, candidate_ms:float, note:str)`
  - `@dataclass RunResult(ok:bool, dry_run:bool, decisions:list[Decision], entries:dict[str,str], error:str, started_at:str, duration_ms:float)`
  - `class Prober(Protocol)`: `trace(ip, port, domain) -> TraceResult`, `download(ip, port, bytes_count) -> tuple[int,int]`, `head(ip, port, domain) -> HttpResult`, `get_small(ip, port, domain, path="/") -> HttpResult`
  - `probe_all(...)` / `class Service(config, config_dir, hosts_path=None, prober_factory=...)` 方法：`run(dry_run=False, plan=False) -> RunResult`, `rollback() -> None`, `format_report(result) -> str`，`build_entries(result) -> dict[str,str]`
  - 流水线：解析 outbound（如失败 RunResult.ok=False）→ sample → 并发 trace attempts → filter → stratified → 初测下载（top32，1MB）→决赛（top6，3轮2MB取中位数）→逐域名 top3 HEAD + 403/503 小 GET detect 1034/1003 + 429 计数 → baseline（受管 IP 或系统 DNS 仅 CF 段有效）→ 复核 → should_switch → entries（受限且无候选删除=return_dns；429 跳过保留）→ dry_run/plan 不写；否则 write_hosts + flush_dns。
- [ ] Step 1: 写 `tests/test_service.py` 用 fake Prober：正常流程选最快候选写 hosts 并返回 decision；候选全 1034 -> return_dns 删除 entry；候选 403 但 body 无 1034 -> 接受或失败按状态；连续 2 次 429 -> skip 保留旧 IP；baseline 更快/未达阈值不切换；达到阈值切换前复核一次；dry_run/plan 不改 hosts；DirectBindError -> ok=False 不写 hosts；entries 写盘失败 -> ok=False 报告错误。
- [ ] Step 2: RED。
- [ ] Step 3: 实现 `service.py` + 日志设置 helper。
- [ ] Step 4: GREEN，commit。

### Task 6: cli.py

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/cli.py`, `tools/cdn_ip_pref/tests/test_service.py` 补 CLI 测试或新增 `tests/test_cli.py`

**Interfaces:**
- Produces `main(argv: list[str] | None = None) -> int`
- flags: `--config PATH`, `--init`, `--dry-run`, `--plan`, `--rollback`, `--loop SECONDS`, `--tray`, `--version`
- 行为：`--init` 写样例配置并退出 0；`--plan` 打印 JSON（RunResult 可序列化）；`--dry-run` 输出报告；普通运行写 hosts；`--loop` 循环执行直到 Ctrl-C；`--tray` lazy import tray，ImportError 返回非 0 并打印 `uv sync --extra tray` 提示；日志写 config_dir/cdn-ip-pref.log 同时 stdout；`--version` 读 `__version__`。
- [ ] Step 1: 写 `tests/test_cli.py` fake Service/monkeypatch：init 创建文件；dry-run 调用 run(dry_run=True)；plan 输 JSON；rollback 调用；tray ImportError 提示；`--loop` 可注入 sleep/counter 用 monkeypatch 限一轮；日志文件创建。
- [ ] Step 2: RED。
- [ ] Step 3: 实现 `cli.py`、`__init__.py` 版本。
- [ ] Step 4: GREEN，`uv run cdn-ip-pref --help`、`--init` 到临时目录验证。
- [ ] Step 5: commit。

### Task 7: tray.py 可选托盘

**Files:**
- Create: `tools/cdn_ip_pref/src/cdn_ip_pref/tray.py`, `tools/cdn_ip_pref/tests/test_tray_cli.py`

**Interfaces:**
- Produces:
  - `tray_available() -> bool`（导入 pystray/PIL）
  - `build_icon_image() -> object`（在 PIL 可用时生成 64x64 图标；不可用抛 RuntimeError）
  - `class TrayController(callbacks, interval_hours)` 或 `run_tray(config_path: Path, service_factory=...) -> None`：菜单项（状态/上次结果、立即优选并写入、仅测速、回滚、打开配置、打开日志、退出）；后台线程执行任务（防重入 running flag）；自动定时线程 interval_hours>0；任务完成 `icon.update_menu` + 支持时 `notify`；`open_path` 用 os.startfile/xdg-open；退出 stop icon + stop event。
  - 可测试纯函数 `menu_labels(running, last_summary) -> list[str]`、`next_run_delay_hours(interval, elapsed)` 等。
- [ ] Step 1: 写 `tests/test_tray_cli.py`（无显示环境）：mock pystray/PIL 模块验证 `tray_available` false 不炸；mock 菜单回调执行 apply/dry_run/rollback 调用注入 service 且 running 防重入；自动间隔 scheduler 计算；打开路径使用 mock；notify 仅 platform 支持时调用不异常。
- [ ] Step 2: RED。
- [ ] Step 3: 实现 `tray.py`（仅函数内 import pystray/PIL；Linux 后端不可用给明确提示）。
- [ ] Step 4: GREEN，commit。

### Task 8: README + 全量验证

**Files:**
- Create: `tools/cdn_ip_pref/README.md`
- Modify: `tools/cdn_ip_pref/tests/*` 如发现漏测
- [ ] Step 1: 写 README（uv 安装/初始化/CLI/托盘/自动定时/配置字段/平台绑定说明/回滚/安全边界/故障排查）。
- [ ] Step 2: 运行 `cd tools/cdn_ip_pref && uv sync --extra tray --group dev && uv run pytest -v` 全绿；`uv run cdn-ip-pref --version`；`uv run cdn-ip-pref --help`；`uv run cdn-ip-pref --init --config /tmp/opencode/cdn-test.json` 后检查 JSON；`uv run cdn-ip-pref --dry-run --config /tmp/opencode/cdn-empty.json` 空域名报错提示。
- [ ] Step 3: `uv lock --check`（或 `uv sync --locked`），检查 `git status`，commit。

## Self-Review

- Spec coverage：uv 管理(T1/T8)、config/初始化(T1)、抽样与排队(T2)、hosts 安全(T3)、直连+TUN(T4)、流水线与逐域名/1034/429/基线(T5)、CLI(T6)、托盘(T7)、README(T8) 均有归属。
- 类型一致性：`Candidate`/`SpeedResult`/`HttpResult`/`TraceResult`/`Decision`/`RunResult`/`Outbound`/`HostsError`/`DirectBindError` 在各任务保持一致。
- Review Focus 五项均有测试归属（T3/T4/T5/T1/T2）。
