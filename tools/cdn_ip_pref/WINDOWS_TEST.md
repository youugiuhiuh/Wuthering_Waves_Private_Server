# Windows 实机测试清单（待验证）

日期：2026-12-31
对应代码：`tools/cdn_ip_pref`（Go + Wails v3，commit `9a7c6cf` 之后）

> 背景：目前只在 Linux（Ubuntu 26.10 + GTK4/WebKitGTK 6.0 + Wayland）做过实机运行、核心包 `go test ./...`、Linux 辅助提权 helper（临时 hosts）验证；Windows 分支仅做过 `GOOS=windows CGO_ENABLED=0 go build` 交叉编译通过，**未在实体 Windows 运行**。

## 1. 环境与构建

- [ ] Windows 10/11 x64，已安装 Go 1.27+、Node.js/npm、Wails CLI v3.2+：
  ```powershell
  go version
  node --version
  npm --version
  go install github.com/wailsapp/wails/v3/cmd/wails3@latest
  wails3 doctor
  ```
- [ ] 确认 WebView2 Runtime 存在（Win10/11 一般自带；`wails3 doctor` 会提示）。
- [ ] 在项目目录执行原生 Windows 构建：
  ```powershell
  cd <repo>\tools\cdn_ip_pref
  wails3 build
  ```
  预期输出 `bin\cdn-ip-pref.exe`（带图标/版本资源，`-H windowsgui` 无控制台窗口）。
- [ ] 检查 exe 文件属性：产品名 `CDN IP Pref`、版本 `0.1.0`、图标存在（来自 `build/config.yml` / `build/windows/`）。
- [ ] 启动 `wails3 run` 或双击 `bin\cdn-ip-pref.exe`；确认没有命令行黑窗常驻。
- [ ] 可选：在 Linux 上交叉编译产物（已验证可编译，18MB）在 Windows 上直接运行，检查是否缺少资源/图标（正式版以原生 Windows 构建为准）。

## 2. 启动 / GUI / 托盘

- [ ] 首次启动生成 `%APPDATA%\cdn-ip-pref\config.json`（示例配置，domains 为空），界面顶部显示红色 `domains must not be empty` 提示；配置文件路径、hosts 路径 `C:\Windows\System32\drivers\etc\hosts`、备份路径显示正确。
- [ ] 暗色主题正常：`style.css` 加载，文字/表单/进度条可读；窗口缩放（1920/1080/小窗口）布局正常（窄屏 <980px 单列）。
- [ ] 填入一个橙云 XHTTP 域名保存；刷新状态后配置路径、出站接口、hosts/备份路径、日志路径都正确。
- [ ] 关闭窗口（右上角 X）：窗口隐藏，**进程仍在托盘**，不退出应用。
- [ ] 托盘图标可见（注意 Win11 默认可能在溢出区）；单击托盘图标显示窗口并聚焦；右键菜单显示：显示窗口 / 立即优选并写入 / 仅测速（不写入） / 回滚上次备份 / 退出。
- [ ] 托盘「立即优选并写入 / 仅测速 / 回滚」与 GUI 按钮行为一致；点击后窗口状态/进度/结果更新（或可从托盘重新打开窗口看到）。
- [ ] 「退出」真正结束进程并移除托盘图标。
- [ ] `auto_interval_hours > 0`（可临时设 0.01 小时或 0.1）运行一段时间后自动触发，且修改配置保存后无需重启即生效；设 0 后停止自动触发。
- [ ] 运行期间重复点击按钮被 `running` 互斥拒绝（显示已在进行）。
- [ ] 日志写入 `%APPDATA%\cdn-ip-pref\cdn-ip-pref.log`，中文/长路径正常。

## 3. 直连 / TUN 绕过 / 代理无关（重点）

- [ ] 左侧「出站接口」显示物理网卡（而非 Wintun/TUN），如 `Ethernet (index 10)`；核对 PowerShell：
  ```powershell
  Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' |
    Sort-Object RouteMetric, InterfaceMetric |
    Format-Table InterfaceIndex, InterfaceAlias, RouteMetric, InterfaceMetric
  ```
- [ ] **中文系统网卡名**（如 `以太网`、`以太网 2`）解析正常：`outbound_interface` 留空自动探测，以及显式填别名/接口索引两种方式。注意观察 PowerShell 输出编码是否导致中文别名乱码（`windowsAutoInterface` / `windowsInterfaceIndexByName` 目前用默认 stdout 解码，若失败需要修 UTF-8 编码）；失败时可填数字索引作为兜底。
- [ ] 显式填不存在的别名 → 报错明确（不能静默回退）；填非法数字/空索引行为检查。
- [ ] 开启 TUN/全局代理（v2rayN / Clash / mihomo Wintun 全流量接管）后运行「仅测速」：
  - 候选探测仍能成功（`trace-ok` 数量正常），证明 `IP_UNICAST_IF`(opt 31, 网络字节序索引) 生效；
  - 若 `trace-ok 0` 或全部超时，记录网卡/路由/日志，确认是否 Windows 转发/弱主机/其他驱动影响（参考 mihomo #3186 风险）。
- [ ] 关闭所有代理/TUN 再测一次，结果正常。
- [ ] 设置 `HTTP_PROXY`/`HTTPS_PROXY` 环境变量 + Windows 系统代理（设置→网络→代理）后运行「仅测速」，行为应与未设置完全相同（脚本不读代理、用原始 socket）。
- [ ] `require_direct=false`：临时填一个不存在的网卡并勾选取消强制直连，应允许不绑定继续（仅作显式降级）；`require_direct=true` 时必须直接失败、不扫描、不写 hosts。
- [ ] 用 1034/受限域名或受限候选（若有）验证逐域名 403/503 小 GET 识别 1034/1003；XHTTP 域名根路径 404 但 `/cdn-cgi/trace` 200 时应正常 `switch`。
- [ ] 排除域名（DNS 不存在，如截图里的 `umeme.tekkam.dpdns.org`）单独保留时应显示 `keep / no usable candidate`，不写 hosts。
- [ ] 连续 429 场景可用限流测试站/临时故障模拟（可选），应 `skip_429` 保留旧映射。

## 4. 权限提升 / hosts 写入（重点）

- [ ] 普通用户（非管理员）启动 GUI，填写有效橙云域名，点「立即优选并写入」：
  - 扫描到 98% 时显示「提权 / 请求管理员权限写入 hosts」；
  - 弹出 Windows UAC 对话框（`ShellExecuteW` verb `runas`）；
  - 点「是」后正常完成到 100% 并显示结果（**不能卡在 98%**）；
  - 检查 `C:\Windows\System32\drivers\etc\hosts` 出现受管区块：
    ```
    # >>> cdn-ip-pref begin
    <优选IP> <域名>
    # <<< cdn-ip-pref end <<<
    ```
    原有内容保留、行尾/BOM 不破坏；`%APPDATA%\cdn-ip-pref\hosts.backup` 生成；`ipconfig /flushdns` 已执行（可用 `ipconfig /displaydns` 或立即解析验证）。
- [ ] 点 UAC「否」/取消：GUI 显示取消/失败错误，hosts 不变、备份不被覆盖、进度条红色失败态。
- [ ] 提权 helper 结果文件权限：普通用户 GUI 能读取 result JSON（Linux 之前因 root 0600 卡住，Windows 也需确认 ACL/可读）；临时 `%APPDATA%\cdn-ip-pref\.hosts-elevate-*.json*` 文件成功后清理，取消/失败也清理。
- [ ] **路径含空格/中文**：把 exe 放到 `C:\Test Folder\cdn-ip-pref.exe`、配置放到含空格路径并用 `CDN_IP_PREF_CONFIG` 指定；检查 `ShellExecuteW` 的 `--elevated-apply "<payload>" "<result>"` 参数引号解析、UAC 后 helper 正确定位文件和写 hosts。
- [ ] 以管理员身份直接启动 GUI：检测到已提权，不应再弹 UAC；Apply/Rollback 直接成功。
- [ ] 「回滚上次备份」普通用户启动 → UAC 提权 → 恢复 hosts 且校验；无备份时明确报错；备份编码错误（手动改成 UTF-16）时报错不覆盖。
- [ ] hosts 冲突保护：
  - 手动在 hosts 区块外给配置域名写一行映射 → 应中止且不修改；
  - 已有 IPv6 映射、多别名行、其他工具 `# XXX BEGIN/END` 块含配置域名、缺失 END/重复 BEGIN → 都应错误中止且 hosts 不变。
- [ ] `hosts.backup` 被提权 helper 写成管理员所有；普通用户 GUI 是否能读/下一次提权覆盖正常；Rollback 是否正常。
- [ ] `ipconfig /flushdns` 超时/失败不应把成功写入报告失败（当前实现忽略错误，确认行为）。
- [ ] 写 hosts 失败（如 hosts 只读/被占用）时原 hosts 不被破坏（临时用权限/占位模拟）。

## 5. 业务功能回归

- [ ] 默认配置：延迟上限 `9999`、丢包 `0.05`、候选 256、探测 2 次、并发 64、吞吐 32/6/3×2MB；对照 CFST/Hosts-Optimizer 行为，确认 `trace-ok` 有值时不会因延迟全部被筛掉。
- [ ] 「仅测速」完整跑完显示进度条各阶段（准备/采样/探测/筛选/吞吐初测/吞吐决赛/逐域名验证/写入/完成），结果表出现 `switch`/`keep` 等动作和候选 IP；不写 hosts。
- [ ] 实际写入后再跑「仅测速」：基线 IP/延迟显示、未达 15%/30ms 阈值时保持 `keep`，不重复切换。
- [ ] 禁用吞吐测速（取消「启用吞吐测速」）：应只按延迟排序，仍能完成。
- [ ] 配置校验：非法域名/空域名/过宽 CIDR(/8)/非法数字/未知字段被 GUI 拒绝；保存后路径正确。
- [ ] 「高级：Cloudflare IPv4 段」展开可编辑，默认 15 段；保存后生效。
- [ ] 日志页实时刷新（`cdn:progress`/`cdn:report` 事件在 WebView2 正常）。

## 6. 需要记录/带回的信息

- [ ] `%APPDATA%\cdn-ip-pref\cdn-ip-pref.log`、截图（成功与失败各一份）
- [ ] `Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | fl` 输出、网卡别名/索引、是否开启 TUN
- [ ] `ipconfig /all`（可脱敏）与测试时是否开代理/TUN
- [ ] UAC 取消时是否卡在 98% 或正常报错
- [ ] 任何失败步骤的 stderr/弹窗文字；本清单勾选结果

## 7. 已知高风险代码点（Windows 分支）

| 位置 | 风险点 | 实机验证方式 |
| --- | --- | --- |
| `internal/netdirect/bind_windows.go` | `IP_UNICAST_IF=31` 索引网络字节序 `bits.ReverseBytes32`；`windows.SetsockoptInt` 行为 | TUN 全接管下 scan 仍成功；对照 Wireshark/连接日志 |
| `internal/netdirect/netdirect.go` `windowsAutoInterface` / `windowsInterfaceIndexByName` | PowerShell 中文别名编码、Get-NetRoute 输出解析、Get-NetAdapter 回退 | 中文 Windows、别名含空格/中文、数字索引兜底 |
| `elevate_windows.go` | `ShellExecuteW` 参数、`runas` 取消返回值、路径带空格/中文 | 普通权限点击 Apply，UAC 接受/取消 × 路径含空格 |
| `elevation.go` | 结果文件轮询、权限、临时文件清理、5 分钟超时 | Apply 成功/取消后是否正常结束；检查 `.hosts-elevate-*` 残留 |
| `internal/hosts/hosts.go` | Windows `os.Rename` 替换正在使用/只读 hosts、备份权限、`ipconfig /flushdns` | 实际写/回滚 + 重复运行；只读 hosts 测试 |
| `main.go` / `build/windows` | Wails `WindowsWindow`/托盘菜单、`-H windowsgui`、无控制台、图标/manifest | 双击启动、关窗到托盘、托盘菜单全操作、退出 |
| `frontend` | WebView2 下 CSS/JS/事件渲染与 Linux WebKit 差异 | 暗色布局、进度条动画、日志/结果表 |
