# CDN IP Pref

跨平台（Windows 优先，Linux / macOS 尽力）Cloudflare 边缘 IP 优选工具：Go + Wails v3 单二进制应用，原生 GUI + 系统托盘。

流程：内置 Cloudflare 官方 15 个 IPv4 段 → 每 /24 随机抽样 → 直连 `/cdn-cgi/trace` 延迟/丢包筛选 → 机房 `colo` 分层 → 吞吐初赛/决赛 → 逐域名 HEAD + 403/503 小 GET 检测 `1034/1003` → 基线对比 → 安全写入系统 hosts 受管区块（备份/回滚/定时自动更新）。

## 设计

- 设计文档：`docs/superpowers/specs/2026-12-31-cdn-ip-pref-wails-v3-design.md`
- Windows 实机测试清单：`WINDOWS_TEST.md`
- 实施计划：`docs/superpowers/plans/2026-12-31-cdn-ip-pref-wails.md`

## 环境

- Go 1.27+、Wails CLI v3（`go install github.com/wailsapp/wails/v3/cmd/wails3@latest`）
- Node.js + npm（前端 Vite/TS 构建）
- Linux：`sudo apt install build-essential pkg-config libgtk-4-dev libwebkitgtk-6.0-dev`
- 写 hosts：GUI 以普通用户运行即可；点「立即优选并写入/回滚」时会通过 Linux `pkexec` / Windows UAC 仅提权执行写 hosts 辅助进程。`SO_BINDTODEVICE` 若普通用户无权限，仍建议 root 或 `CAP_NET_RAW` 运行（或设置 `require_direct=false` 显式降级）。

## 构建与运行

```bash
cd /home/ub/Dark/Wuthering_Waves_Private_Server/tools/cdn_ip_pref
wails3 build          # 首次必须先构建：生成 frontend/bindings + frontend/dist + bin 可执行文件
wails3 run            # 启动 GUI（构建后运行；或直接 ./bin/cdn-ip-pref）
go test ./internal/...  # 核心包离线单测（不依赖 Wails/显示环境）
go test ./...         # 需要先构建过 frontend/dist
```

Wails 生成的 bindings 位于 `frontend/bindings`（构建时自动生成，已忽略）。首次启动会在配置目录生成示例配置（`~/.config/cdn-ip-pref/config.json` 或 `%APPDATA%\cdn-ip-pref\config.json`）；GUI 里填写自己的橙云域名保存后即可运行。

Windows 单文件：`wails3 build GOOS=windows`（WebView2 系统自带）；Linux 依赖 GTK4 + WebKitGTK 6.0 运行时。

## GUI / 托盘

- 窗口：配置编辑（域名、阈值、并发、吞吐、出站网卡、强制直连、自动间隔、IP 段），保存校验，仅测速（dry-run）、立即优选并写入、回滚、结果表/报告、日志。
- 关闭窗口隐藏到托盘；托盘菜单：显示窗口、立即优选并写入、仅测速、回滚、退出。
- 配置 `auto_interval_hours > 0` 时托盘后台定时执行，每 5 秒重载配置以响应间隔修改。

## 安全边界

- **直连 fail-closed**：不读代理环境变量/系统代理、不做 DNS 解析（候选为 IP 字面量）；Linux 用 `SO_BINDTODEVICE`（25，需 root/CAP_NET_RAW），Windows 用 `IP_UNICAST_IF`（31，接口索引网络字节序）。自动探测失败或绑定失败整轮失败，绝不降级（除非显式 `require_direct=false`）。
- **hosts**：只改 `# >>> cdn-ip-pref begin` / `# <<< cdn-ip-pref end <<<` 区块；仅 UTF-8/ASCII（含 BOM）；区块外受管域名任何已有映射/多别名/IPv6、其他工具区块冲突、标记异常或不在末尾都会中止；备份 `hosts.backup`，同目录临时文件+rename+读回校验，失败恢复原内容；回滚校验备份编码。
- **测速域名**：初筛（`/cdn-cgi/trace`，拿延迟与 colo）直接用 `domains` 里的第一个域名，不需要额外配置——实测同一批 IP 对 `speed.cloudflare.com` 的 TTFB 整齐落在 670~810ms，对业务域名却是 711~10747ms（Spearman 仅 0.36），用通用域名初筛等于盲筛。`download_domain` 用于 `/__down` 吞吐测速，默认 `speed.cloudflare.com`（业务域名一般没有 `/__down`）。多域名时每个域名在决策阶段各自 verify（`decideDomain`），可以拿到不同的最优 IP。
- **排序**：候选圈定与最终选择都以目标域名 TTFB 为主键，吞吐只在 TTFB 相同时作 tiebreak（实测 TTFB 差异 15 倍，吞吐差异仅 18%）。
- **筛选**：对齐参考项目：延迟上限默认 9999ms（仅排序、不筛除），丢包按 `max_loss`（默认 0.05，参考项目同为 0.05）；吞吐初赛 32/决赛 6×3 轮 2MB；误差/无效响应淘汰。
- **决策**：全部候选 1034/1003 受限才交还 DNS（删除受管条目）；部分受限+失败保留旧映射；连续 2 次 429 跳过保留；基线 429 保留旧映射；仅当候选比基线快 ≥15% 且 ≥30ms 才切换并复核；但受管区块中缺少该域名映射（hosts 被清空/首次运行/条目丢失）时直接写入最佳候选，不因阈值遗漏；吞吐决赛全失败淘汰。
- 仅 IPv4，不做 tracker 导入，不改客户端 `address`/`server`（客户端保持域名 + SNI/Host）。
- 需要刷新官方 IP 段时改配置 `ip_ranges`（内置常量，不联网抓取页面；后续刷新也只能走直连绑定 socket）。

## 依赖与调试

```bash
wails3 doctor         # 检查 GTK/WebKit/Node/Go 等
wails3 generate bindings -clean -ts -i   # 改了绑定方法后手动生成
```
