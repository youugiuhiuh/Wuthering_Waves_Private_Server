# cdn-ip-pref

跨平台（Linux / Windows）Cloudflare 边缘 IP 优选工具：扫描官方 IPv4 段 → 延迟/丢包筛选 → 机房分层 → 吞吐决赛 → 逐域名校验 → 安全写入系统 `hosts` 受管区块（可备份/回滚），可选系统托盘。

设计：`docs/superpowers/specs/2026-12-31-cdn-ip-pref-hosts-design.md`

## 前置

- Python >= 3.10（由 uv 管理）
- 安装 [uv](https://docs.astral.sh/uv/)
- 写 hosts 需要管理员（Windows）/ root（Linux）
- Linux 直连绑定需要 root 或 `CAP_NET_RAW`（`SO_BINDTODEVICE`）；Windows 使用 `IP_UNICAST_IF`
- 域名必须已走 Cloudflare 橙云（Proxied），灰云直连域名不要用本工具

## 安装

```bash
cd tools/cdn_ip_pref
uv sync --group dev              # 核心 + 测试，无托盘依赖
uv sync --extra tray --group dev # 含 pystray + Pillow 托盘
```

## 使用

```bash
# 1. 生成示例配置（默认在 ~/.config/cdn-ip-pref/config.json / %APPDATA%\cdn-ip-pref\config.json）
uv run cdn-ip-pref --init   # 已有配置时需加 --force 才覆盖

# 2. 编辑 domains 等字段后
uv run cdn-ip-pref --dry-run    # 只扫描并打印决策，不写 hosts
uv run cdn-ip-pref --plan       # 输出 JSON 计划，不写 hosts
sudo uv run cdn-ip-pref         # 正式写入 hosts（Windows 用管理员终端）
sudo uv run cdn-ip-pref --rollback   # 恢复上次 hosts 备份（不需要 domains 配置有效）
uv run cdn-ip-pref --loop 3600  # 常驻循环
uv run cdn-ip-pref --tray       # 托盘模式（Linux 需 AppIndicator/GTK 或 Xorg）
uv run cdn-ip-pref --once       # 显式只跑一次（默认）；--no-tray 强制无托盘
```

托盘菜单：状态/上次结果、立即优选并写入、仅测速（不写入）、回滚上次备份、打开配置、打开日志、退出。配置里的 `auto_interval_hours > 0` 时托盘会自动定时执行。

核心与 CLI 只依赖标准库；托盘模式才懒加载 `pystray`/`Pillow`，缺失时提示 `uv sync --extra tray`。

## 配置字段

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `domains` | `[]`（必填） | 需要写入 hosts 的橙云域名列表 |
| `port` | `443` | Cloudflare 支持端口（当前项目常用 443） |
| `ip_ranges` | 内置 CF 官方 15 个 IPv4 段 | 也可自定义；只接受 IPv4 |
| `max_candidates` | `256` | 从每个 `/24` 随机抽一个候选后的抽样上限 |
| `attempts` | `2` | 每个候选的 trace 探测次数 |
| `max_workers` | `64` | 并发线程 |
| `max_latency_ms` / `max_loss` | `500` / `0.05` | 延迟、丢包过滤 |
| `throughput_top` | `32` | 进入吞吐初测的候选数 |
| `candidates_per_domain` | `3` | 每域名验证候选数 |
| `download_test` | `true` | 是否做吞吐测速；关闭则按延迟排序 |
| `download_bytes` / `final_bytes` / `final_rounds` | 1MB / 2MB / 3 | 吞吐初测与决赛 |
| `outbound_interface` | 自动探测 | Linux 网卡名（如 `eth0`）；Windows 接口别名或索引 |
| `require_direct` | `true` | 直连绑定失败即中止，不降级 |
| `min_improvement_pct` / `min_improvement_ms` | `15` / `30` | 切换 hosts 相对基线的最小改善 |
| `auto_interval_hours` | `0`（关闭） | 托盘自动执行间隔 |
| `probe_domain` | `speed.cloudflare.com` | 保留字段 |

## 安全与直连说明

- **不读代理环境变量 / 系统代理**，不做 DNS 解析（候选为 IP 字面量；CF 官方段内置）；因此测速结果不会被 TUN fake-ip 或代理污染。
- **TUN 隔离**：Linux 用 `SO_BINDTODEVICE` 强制物理网卡；Windows 用 `IP_UNICAST_IF`（接口索引网络字节序）。自动探测失败或绑定失败直接退出，绝不退回未绑定直连。
- **hosts 安全**：只写 `# >>> cdn-ip-pref begin` / `# <<< cdn-ip-pref end <<<` 区块；不支持 UTF-16；区块外受管域名多别名行、IPv6 映射、其他工具区块冲突都会中止；写前备份 `hosts.backup`，临时文件原子替换并读回校验；`--rollback` 恢复。
- **1034/1003 与 429**：403/503 会补小 GET 识别 1034/1003（受限则交还 DNS、删除受管条目）；连续 2 次 HEAD 429 跳过该域名并保留旧映射。
- 默认只写 1 个 IP（hosts 多行不是故障转移）。

## 开发

```bash
cd tools/cdn_ip_pref
uv run pytest -v
uv lock --check
```

依赖变更请用 `uv add` / `uv remove`，不要手改 `uv.lock`。
