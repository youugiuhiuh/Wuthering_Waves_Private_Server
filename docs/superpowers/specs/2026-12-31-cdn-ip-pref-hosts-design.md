# CDN IP 优选 hosts 自动化工具（设计，短版）

日期：2026-12-31（v2，加入托盘）
状态：待用户确认
参考：chenfangshuo/Cloudflare-Hosts-Optimizer（仅 Windows PowerShell；本工具取其安全流程，重写为跨平台 Python）

## 目标

跨平台（Linux / Windows，macOS 尽力兼容）的桌面托盘 + CLI 工具：
自动扫描 Cloudflare 官方边缘 IP，按「延迟/丢包 → 机房分层 → 吞吐决赛 → 逐域名验证」选出最优 IP，安全写入系统 hosts 的受管区块，支持备份/回滚/定时自动更新。客户端（v2rayN / Xray 等，address 保持域名）无需改配置即可生效。

## 非目标

- 不做代理客户端配置改写；不改 `address` / `server`。
- 不支持灰云直连域名（验证失败/1034 即中止或交还 DNS，绝不写坏 hosts）。
- 不实现 Windows 服务安装器、WFP 驱动、PAC 识别。
- 只支持 IPv4 + Cloudflare 官方段；不做 IPv6 优选。

## 方案选择

- hosts 模式（A，已确认）：客户端保持 address=域名，SNI / Host 不变。
- GUI/托盘：**uv 管理的 Python 项目**，位于 `tools/cdn_ip_pref/`；托盘可选依赖 `pystray` + `Pillow`（extra `tray`），配置窗口用 Tkinter；核心/CLI 只用标准库，仍通过 uv 安装/运行（`uv sync`、`uv run cdn-ip-pref`、`uv run pytest`）。
  - 备选 PySide6：体积大、无必要；Tkinter 无法独立做托盘。
  - Linux 托盘需要 AppIndicator/GTK 或 Xorg；不可用时明确提示并允许退回 `--once/--loop` CLI。
- 项目布局：`pyproject.toml` + `uv.lock` + `src/cdn_ip_pref/{__init__,config,net,select,hosts,service,tray,cli}.py` + `tests/` + `README.md`；`[project.scripts] cdn-ip-pref = "cdn_ip_pref.cli:main"`；`requires-python >=3.10`；依赖新增/变更只用 `uv add` / `uv remove`，测试用 `uv run pytest`。
- 扫描：**纯 Python 标准库原始 socket + ssl**，不依赖 CloudflareSpeedTest；可选 `cfst_path` 只做延迟预筛（后续留接口，不在首版实现）。

## 核心流程（参考 Cloudflare-Hosts-Optimizer）

1. **配置**：JSON，默认路径 Windows `%APPDATA%\cdn-ip-pref\config.json` / Linux `~/.config/cdn-ip-pref/config.json`；`--config` 可覆盖，`--init` 生成示例。字段包含 `domains`、`port`、`max_candidates`、`attempts`、`max_workers`、`max_latency_ms`、`max_loss`、`download_test`、`download_bytes`、`outbound_interface`、`require_direct`、`min_improvement_pct/ms`、`auto_interval_hours` 等。
2. **候选**：内置 CF 官方 15 个 IPv4 段（可配置 `ip_ranges`），每个 /24 随机抽 1 个，随机抽取不超过 `max_candidates`（默认 256）；不做 DNS/网络拉取。
3. **直连 HTTPing**：对候选 IP:443 用配置域名做 SNI/Host，发 `GET /cdn-cgi/trace`；要求 200 且含 `colo=`；重复 `attempts`（默认 2）统计延迟/丢包，过滤 `max_loss`（默认 0.05）与 `max_latency_ms`（默认 500）。
4. **机房分层**：按 `colo=` 分组，组内按延迟排序，轮转取前 `throughput_top`（默认 32）个，避免全落在单一机房。
5. **吞吐初赛/决赛**：连接候选 IP、SNI/Host=`speed.cloudflare.com`，默认 `GET /__down?bytes=...` 初测 1MB，前 6 名串行 3×2MB 取中位数；校验 HTTP 200/206、字节数 ≥95%、无重定向；失败的淘汰。
6. **逐域名验证与基线对比**：全局排名只取前 `candidates_per_domain`（默认 3）；每个域名对各候选发根路径 HEAD（可接受状态码白名单）；403/503 时补一次小 GET（Range 0-16383）识别 `1034/1003`，命中即判该候选不可用，全部受限则该域名「交还 DNS」（删除托管条目）；连续 2 次 429 则本轮跳过该域名。基线 = 当前受管 hosts 条目 IP（或系统 DNS 解析 IP）；仅当候选比基线快 ≥15% 且 ≥30ms，或基线失败时才切换；切换前基线与候选各复核一次。
7. **写 hosts**：受管区块 `# >>> cdn-ip-pref begin` / `# <<< cdn-ip-pref end <<<`；只接受无标记或恰好一对标记；保留区块外内容；UTF-8/ASCII（含 BOM），非 UTF-8 拒绝；写前备份到配置目录 `hosts.backup`，临时文件 + 原子替换 + 读回校验；写后 Windows `ipconfig /flushdns`，Linux 尽力 `resolvectl flush-caches`。支持 `--rollback` 恢复最近备份。
8. **日志/输出**：配置目录 `cdn-ip-pref.log`；CLI 输出每阶段进度与最终决策表；`--dry-run` 不写 hosts（仍真实请求一轮）；`--plan` 输出 JSON。

## 托盘与自动化

- `--tray`：pystray 图标 + 菜单（状态/上次结果、立即优选并写入、仅测速、回滚、打开配置、打开日志、退出）；任务在工作线程执行，完成后更新菜单标题/通知（平台支持时）；`--no-tray` 或托盘依赖缺失时用 CLI。
- 自动更新：配置 `auto_interval_hours`（0 关闭，默认 24）；托盘启动后台定时线程定时执行同一流程；无桌面环境用 `--loop <秒>` 或 cron / Windows Task Scheduler。
- 首次 `--init` 生成配置并把空 `domains` 提示给用户；托盘模式下点「打开配置」后可编辑再保存立即生效（重新加载配置）。

## 直连：不被 TUN 和代理接管

- **禁用代理与 DNS**：不读 `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` 与系统代理；所有请求用原始 `socket` + `ssl` 直连 IPv4 字面量，不做域名解析；CF IP 段内置常量，避免 TUN fake-ip DNS 污染。
- **TUN 隔离**（按网络检索修正）：
  - Linux：`SO_BINDTODEVICE`（`SOL_SOCKET=1, opt=25, ifname`）强制网卡；需 root 或 `CAP_NET_RAW`；`bind(ip)` 不能控制路由，不再使用。
  - Windows：`IP_UNICAST_IF`（`IPPROTO_IP`, opt=31，接口索引**网络字节序** `struct.pack('!I', idx)`）；`bind(ip)` 不可靠，不再使用。接口索引由 `socket.if_nameindex()`/`if_nametoindex()` 或配置数字解析，别名回退 PowerShell `Get-NetAdapter`。
  - 自动探测：Linux 解析 `/proc/net/route` 默认路由并排除 `tun*`/`utun*`/`wg*`/`sing*`；Windows 用 `Get-NetRoute 0.0.0.0/0` 按 metric 排除虚拟/隧道别名。探测失败或歧义 fail-closed。
  - 默认 `require_direct=true`：未配置且自动探测失败、或 setsockopt 失败，报错退出、不扫描、不写 hosts，绝不回退未绑定直连。
- 扫描与写前复核都必须经绑定 socket 成功，确保 hosts 里的 IP 是真实物理出口的优选结果。

## 约束与安全

- 写 hosts 需管理员（Windows）/ root（Linux）；无权限明确报错、不写半截。
- 绑定冲突（区块外多别名行、已有 IPv6 映射、其他工具区块含受管域名）中止并报行号。
- 仅依赖 Python 3.10+；托盘模式额外 `pip install pystray pillow`（Linux 可能还需 AppIndicator/GTK 系统库）。
- 跳过 tracker 等汇报子域名（用户自行只填网页域名）。

## 验证

- 离线单测：配置校验、候选采样（域内随机、CF 网段校验）、排序过滤/机房分层/吞吐排名、HEAD 状态判断 + 1034/1003 识别、429 跳过、基线阈值、hosts 解析/区块替换/冲突中止/备份恢复/行尾/BOM、直连绑定参数构造（Linux/Windows 纯函数）、托盘菜单状态机（无显示环境用 headless 测试）。
- 本机烟雾：真实橙云域名 `--dry-run`；无橙云域名时用本地 TLS 假服务器验证探测/直连绑定逻辑。
- 验证 `--init`、`--once`、`--dry-run`、`--rollback`、权限错误、托盘启动（有桌面环境时）。
