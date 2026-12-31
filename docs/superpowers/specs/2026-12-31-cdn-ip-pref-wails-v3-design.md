# CDN IP 优选（Go + Wails v3 单二进制 GUI/托盘）设计

日期：2026-12-31（v3，替代 Python/uv 版）
状态：待用户确认

## 目标

用 Go + Wails v3 重写为跨平台单二进制桌面应用（Windows 优先，Linux 尽力）：
原生 GUI + 系统托盘，扫描 Cloudflare 官方 IPv4 段，延迟/丢包 → 机房分层 → 吞吐决赛 → 逐域名验证（含 1034/1003、429、基线），安全写入系统 hosts 受管区块，备份/回滚/定时自动更新。

## 技术选型（已选定）

- Go 1.27.5（仓库 mise 已固定）、Wails v3（Go 后端 + 内嵌前端资源 go:embed，单可执行文件）
- GUI：Wails 窗口（Windows WebView2 / Linux WebKitGTK / macOS WebKit），内嵌 vanilla HTML/CSS/JS（无需 Node 运行时/复杂前端构建）
- 托盘：Wails `app.SystemTray.New()`（菜单：打开窗口、立即优选并写入、仅测速、回滚、自动更新开关、退出；关闭窗口隐藏到托盘）
- 配置/状态/日志：配置目录 JSON（`%APPDATA%\cdn-ip-pref\config.json` / `~/.config/cdn-ip-pref/config.json`），日志 `cdn-ip-pref.log`
- 目录：`tools/cdn_ip_pref/`，Go module `github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref`（或仓库既有命名风格）；删除原 Python/uv 项目（已确认后）

## 核心模块（Go 包，纯标准库 + golang.org/x/sys，可单独 `go test`）

```
tools/cdn_ip_pref/
  go.mod
  main.go                 # Wails app 启动、单实例、托盘、窗口
  internal/config/        # Config struct、JSON 读写、校验、默认 CF 15 段
  internal/netdirect/     # Outbound 探测/绑定、原始 TLS HTTP、trace、download
  internal/select/        # 候选采样、过滤、机房分层、吞吐、阈值、1034/429
  internal/hosts/         # hosts 解析/受管区块/冲突/备份/原子写/回滚
  internal/service/       # 流水线编排、逐域名决策、计划/报告
  frontend/               # embed HTML/CSS/JS：配置编辑、运行/停止、结果表、日志、回滚
  build/                  # Wails 平台构建配置/图标/manifest（Windows requireAdministrator 待定）
```

## 关键行为（沿用已验证的 Python 版语义）

- 内置 Cloudflare 官方 15 个 IPv4 段；默认每个 /24 随机 1 个候选，最多 `max_candidates`（256）；不联网抓 ips 页面、不做 DNS、不读代理环境变量/系统代理（后续刷新官方段也只能走直连绑定 socket）。
- 直连 fail-closed：Linux `SO_BINDTODEVICE`(25)，Windows `IP_UNICAST_IF`(31，接口索引网络字节序 `htonl`)，`net.Dialer.Control` 在 connect 前设置；自动探测 Linux `/proc/net/route` 默认路由（同 metric 歧义失败）/Windows PowerShell `Get-NetRoute` 按 RouteMetric+InterfaceMetric 排除虚拟网卡；`require_direct=false` 才允许显式降级；绑定失败整轮失败不写 hosts。
- 探测/吞吐/逐域名决策、1034/1003 交还 DNS（仅全部候选受限时删除受管条目）、小 GET 状态码限制 200/403/503、连续 2 次 429 跳过保留旧条目、基线 429 保留旧条目、基线改善 ≥15% 且 ≥30ms 才切换并复核、吞吐决赛全失败淘汰、download_test=false 全局延迟排序。
- hosts：只改 `# >>> cdn-ip-pref begin` / `# <<< cdn-ip-pref end <<<`；UTF-8/ASCII(含 BOM)；区块外受管域名任何已有映射（单别名/多别名/IPv6）及其他工具区块冲突都中止；备份 `hosts.backup`、临时文件+原子替换+读回校验、失败恢复原内容、`--rollback`/GUI 回滚；写后 Windows `ipconfig /flushdns`，Linux 尽力 `resolvectl flush-caches`；写 hosts 需要管理员/root。
- 托盘/定时：配置 `auto_interval_hours` 热重载生效；运行中防重入；关闭窗口隐藏到托盘；退出可配置。

## GUI 页面（单页）

- 顶部状态：上次运行时间/耗时/结果/错误、当前 outbound 接口。
- 配置区：域名多行编辑、port、max_candidates、延迟/丢包阈值、下载测速开关、outbound_interface、require_direct、改善阈值、auto_interval_hours（保存即写配置并热更新定时器；保存前校验）。
- 操作区：仅测速（dry-run）、立即优选并写入（需权限；失败明确提示管理员/root）、回滚、打开日志。
- 结果区：每域名决策表（action、baseline IP/ms、candidate IP/ms、note）与最终 hosts 映射预览；运行中禁用重复操作。
- 前端调用 Go 通过 Wails bindings；只监听 Wails 自身通道，不额外监听端口。

## 权限与平台约束

- 写 hosts/回滚需管理员（Windows）或 root（Linux）；应用默认不整体提权：检测权限不足时错误提示并说明需以管理员/root 重新启动（Windows 可提供 manifest 选项，首版不做 UAC 自重启）。Linux 绑定 SO_BINDTODEVICE 同样需要 root/CAP_NET_RAW。
- Windows 首版目标：单 exe（`-H=windowsgui` + 图标/manifest），WebView2 系统自带。
- Linux 构建/运行依赖 GTK4 + WebKitGTK 6.0（Ubuntu 24.04+/Debian 13+）；系统无 WebKitGTK 时无法显示窗口，只保证核心 `go test`。
- 当前开发机（Linux）缺少 `libgtk-4-dev`/`libwebkitgtk-6.0-dev` 且无 sudo 权限，Wails GUI 编译需要在补依赖的环境/Docker/CI/Windows 机器完成；本机先验证核心 Go 包和 `go test`，并在能力范围内验证 Wails 生成代码编译。

## 验证

- `go test ./...` 覆盖：配置校验、候选采样(/31/32,/12 限制)、直连绑定参数纯函数与 fake 连接、hosts 全部冲突/原子写/回滚、service 全部决策分支（1034、429、基线、吞吐失败、绑定错误 fail-closed）。
- Wails 构建/启动验证：在安装 GTK4+WebKitGTK6 或 Windows 环境执行 `wails3 build`，检查 exe 产物；本机若缺依赖则明确报告未验证项。
- 实测 TUN 绕过：在现有 `xray_tun` 默认路由环境下，自动选中 `enp7s0`，trace 直连成功。
