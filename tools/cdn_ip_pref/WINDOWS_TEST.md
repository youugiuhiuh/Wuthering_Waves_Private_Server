# Windows 实机测试清单（待验证）

日期：2026-12-31
对应代码：`tools/cdn_ip_pref`（Go + Wails v3，commit `9a7c6cf` 之后）

> 背景：目前只在 Linux（Ubuntu 26.10 + GTK4/WebKitGTK 6.0 + Wayland）做过实机运行、核心包 `go test ./...`、Linux 辅助提权 helper（临时 hosts）验证；Windows 分支仅做过 `GOOS=windows CGO_ENABLED=0 go build` 交叉编译通过，**未在实体 Windows 运行**。

## 1. 环境与构建

- [x] Windows 10/11 x64，已安装 Go 1.27+、Node.js/npm、Wails CLI v3.2+：
  ```powershell
  go version
  node --version
  npm --version
  go install github.com/wailsapp/wails/v3/cmd/wails3@latest
  wails3 doctor
  ```
  > 实测：Windows 10 19045 x64、Go 1.27.5、Node v26.15.1、npm 11.21.3、wails3 v3.2.0（`go install` 安装）。
- [x] 确认 WebView2 Runtime 存在（Win10/11 一般自带；`wails3 doctor` 会提示）。
  > 实测：WebView2 Runtime 159.0.4402.78（`C:\Program Files (x86)\Microsoft\EdgeWebView\Application`）。
- [x] 在项目目录执行原生 Windows 构建：
  ```powershell
  cd <repo>\tools\cdn_ip_pref
  wails3 build
  ```
  预期输出 `bin\cdn-ip-pref.exe`（带图标/版本资源，`-H windowsgui` 无控制台窗口）。
  > 实测：生成 `bin\cdn-ip-pref.exe`（约 11.7 MB），`-H windowsgui`。
- [x] 检查 exe 文件属性：产品名 `CDN IP Pref`、版本 `0.1.0`、图标存在（来自 `build/config.yml` / `build/windows/`）。
  > 实测：ProductName `CDN IP Pref`，FileVersion/ProductVersion `0.1.0`，FileDescription `Cloudflare edge IP preference for hosts`，图标可提取。
- [x] 启动 `wails3 run` 或双击 `bin\cdn-ip-pref.exe`；确认没有命令行黑窗常驻。
  > 实测：启动 `bin\cdn-ip-pref.exe`，仅有 GUI 窗口，无控制台窗口。
- [ ] 可选：在 Linux 上交叉编译产物（已验证可编译，18MB）在 Windows 上直接运行，检查是否缺少资源/图标（正式版以原生 Windows 构建为准）。
  > 未测（可选）。

## 2. 启动 / GUI / 托盘

- [x] 首次启动生成 `%APPDATA%\cdn-ip-pref\config.json`（示例配置，domains 为空），界面顶部显示红色 `domains must not be empty` 提示；配置文件路径、hosts 路径 `C:\Windows\System32\drivers\etc\hosts`、备份路径显示正确。
  > 实测（隔离配置 `CDN_IP_PREF_CONFIG` 指向含中文/空格路径）：生成 domains 为空的 config.json，顶部红色 `domains must not be empty (edit the config and retry)`，路径显示正确。
- [x] 暗色主题正常：`style.css` 加载，文字/表单/进度条可读；窗口缩放（1920/1080/小窗口）布局正常（窄屏 <980px 单列）。
  > 实测：1920×1080、1080×760、900×700（单列布局）截图检查正常。
- [x] 填入一个橙云 XHTTP 域名保存；刷新状态后配置路径、出站接口、hosts/备份路径、日志路径都正确。
  > 实测：保存后状态刷新，出站接口显示 `以太网 (index 19)`，各路径正确。
- [x] 关闭窗口（右上角 X）：窗口隐藏，**进程仍在托盘**，不退出应用。
  > 实测：WM_CLOSE/X 关闭后窗口句柄消失，进程存活。
- [x] 托盘图标可见（注意 Win11 默认可能在溢出区）；单击托盘图标显示窗口并聚焦；右键菜单显示：显示窗口 / 立即优选并写入 / 仅测速（不写入） / 回滚上次备份 / 退出。
  > 实测：托盘图标（W）可见；左键单击显示窗口；右键菜单五项全部存在。
- [ ] 托盘「立即优选并写入 / 仅测速 / 回滚」与 GUI 按钮行为一致；点击后窗口状态/进度/结果更新（或可从托盘重新打开窗口看到）。
  > 实测仅测速（不写入）、显示窗口、退出；立即优选/回滚依赖真实 UAC 提权，未完成实机点击。修复了托盘/自动运行后 GUI 按钮一直 disabled、结果不刷新的问题（见文末记录）。
- [x] 「退出」真正结束进程并移除托盘图标。
  > 实测：托盘菜单「退出」后进程结束，托盘图标消失。
- [x] `auto_interval_hours > 0`（可临时设 0.01 小时或 0.1）运行一段时间后自动触发，且修改配置保存后无需重启即生效；设 0 后停止自动触发。
  > 实测：0.01h 配置自动触发（约 44s 后写入 FAILED 日志）；通过 GUI 保存改为 0 后 50s 内不再触发；无需重启。
- [x] 运行期间重复点击按钮被 `running` 互斥拒绝（显示已在进行）。
  > 实测：运行中三按钮 disabled、状态显示「正在运行…」；服务端 `run()` 亦有 `a run is already in progress` 互斥保护。
- [x] 日志写入 `%APPDATA%\cdn-ip-pref\cdn-ip-pref.log`，中文/长路径正常。
  > 实测：日志生成并写入 dry-run 报告；`C:\Windows\Temp\opencode\配置 测试` 等中文/空格路径正常。

## 3. 直连 / TUN 绕过 / 代理无关（重点）

- [x] 左侧「出站接口」显示物理网卡（而非 Wintun/TUN），如 `Ethernet (index 10)`；核对 PowerShell：
  ```powershell
  Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' |
    Sort-Object RouteMetric, InterfaceMetric |
    Format-Table InterfaceIndex, InterfaceAlias, RouteMetric, InterfaceMetric
  ```
  > 实测：机器存在 `xray_tun`（Wintun，index 14，RouteMetric 0）与物理网卡 `以太网`（index 19，RouteMetric 0 / InterfaceMetric 25）；应用选中 `以太网 (index 19)`，正确排除 TUN。
- [x] **中文系统网卡名**（如 `以太网`、`以太网 2`）解析正常：`outbound_interface` 留空自动探测，以及显式填别名/接口索引两种方式。注意观察 PowerShell 输出编码是否导致中文别名乱码（`windowsAutoInterface` / `windowsInterfaceIndexByName` 目前用默认 stdout 解码，若失败需要修 UTF-8 编码）；失败时可填数字索引作为兜底。
  > 实测前修复：优先使用 PowerShell 7（pwsh）并强制 UTF-8，回退 powershell 时也强制 UTF-8。中文别名自动探测 `以太网 index=19`，显式别名 `以太网`/索引 `19` 均解析为 index 19；`不存在的网卡`、`abc` 明确报 `cannot resolve Windows interface ...`；纯数字 `0`/`9999` 在解析阶段接受（后续绑定失败）。
- [x] 显式填不存在的别名 → 报错明确（不能静默回退）；填非法数字/空索引行为检查。
  > 实测：显式不存在别名 / 非数字别名均报错；空值走自动探测；数字 0/9999 接受并在绑定阶段失败，符合当前实现。
- [x] 开启 TUN/全局代理（v2rayN / Clash / mihomo Wintun 全流量接管）后运行「仅测速」：
  - 候选探测仍能成功（`trace-ok` 数量正常），证明 `IP_UNICAST_IF`(opt 31, 网络字节序索引) 生效；
  - 若 `trace-ok 0` 或全部超时，记录网卡/路由/日志，确认是否 Windows 转发/弱主机/其他驱动影响（参考 mihomo #3186 风险）。
  > 实测：`xray_tun`（Wintun）启用期间主实例 dry-run 成功，256 候选完成探测/吞吐/验证，3 个域名均产生 `switch` 计划；说明物理网卡索引绑定生效。
- [ ] 关闭所有代理/TUN 再测一次，结果正常。
  > 未测（测试环境中 `xray_tun` 为用户网络代理，未关闭以免影响当前网络）。
- [x] 设置 `HTTP_PROXY`/`HTTPS_PROXY` 环境变量 + Windows 系统代理（设置→网络→代理）后运行「仅测速」，行为应与未设置完全相同（脚本不读代理、用原始 socket）。
  > 实测：临时将系统代理与环境变量都设为不可用 `127.0.0.1:1`，dry-run 仍成功 `switch`（候选 724.9ms）；已恢复原系统代理设置（ProxyEnable=0, ProxyServer=127.0.0.1:10808）。
- [x] `require_direct=false`：临时填一个不存在的网卡并勾选取消强制直连，应允许不绑定继续（仅作显式降级）；`require_direct=true` 时必须直接失败、不扫描、不写 hosts。
  > 实测：无效接口 `no_such_iface_xyz` + `require_direct=false` 时 dry-run 正常跑完（keep）；`require_direct=true` 时直接 `FAILED: cannot resolve Windows interface no_such_iface_xyz`，未扫描、未写 hosts。
- [x] 用 1034/受限域名或受限候选（若有）验证逐域名 403/503 小 GET 识别 1034/1003；XHTTP 域名根路径 404 但 `/cdn-cgi/trace` 200 时应正常 `switch`。
  > 实测：`go test ./...` 中 `TestAllRestrictedReturnsDNS`、`TestPartialRestrictedKeepsOld`、`TestXHTTPDomainValidatedByTraceEvenIfRoot404` 通过；真实 XHTTP 域名 dry-run 均正常 `switch`。
- [ ] 排除域名（DNS 不存在，如截图里的 `umeme.tekkam.dpdns.org`）单独保留时应显示 `keep / no usable candidate`，不写 hosts。
  > **实测未通过**：隔离配置只保留 `umeme.tekkam.dpdns.org`（系统 DNS 返回 NXDOMAIN）时 dry-run 结果为 `switch -> 104.16.94.142`，并生成 1 条 hosts plan（dry-run 本身未写 hosts）。原因：`/cdn-cgi/trace` 对未配置域名仍返回 200 + colo，`verify()` 判定可用；与清单预期不一致，待修/确认产品语义。
- [x] 连续 429 场景可用限流测试站/临时故障模拟（可选），应 `skip_429` 保留旧映射。
  > 实测：单元测试 `Test429TwiceKeepsOld` 通过（可选场景未做实网故障注入）。

## 4. 权限提升 / hosts 写入（重点）

- [x] 普通用户（非管理员）启动 GUI，填写有效橙云域名，点「立即优选并写入」：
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
  > 实测（用户手动通过 UAC 提权）：UAC 批准后正常完成，日志 `[2027-01-01 10:35:09] cdn-ip-pref applied: 3 hosts entries (222872 ms)`；hosts 末尾生成 3 条受管区块，原 hosts 前缀逐字节等于 `hosts.backup`（857 bytes，CRLF 保留、无 BOM 破坏）；`hosts.backup` 已生成；无 `.hosts-elevate-*` 残留；`Resolve-DnsName` 立即解析到优选 IP（flushdns 生效）。
- [x] 点 UAC「否」/取消：GUI 显示取消/失败错误，hosts 不变、备份不被覆盖、进度条红色失败态。
  > 实测（用户手动取消 UAC）：顶部与进度区显示 `上次失败: UAC elevation failed or cancelled: The operation was canceled by the user.`，进度条红色 100% 失败态，未卡在 98%；日志 `[2027-01-01 10:45:49] FAILED: UAC elevation failed or cancelled: The operation was canceled by the user.`；hosts 与 hosts.backup 的修改时间仍为 10:35:09（未被修改），且无 `.hosts-elevate-*` 残留。
- [x] 提权 helper 结果文件权限：普通用户 GUI 能读取 result JSON（Linux 之前因 root 0600 卡住，Windows 也需确认 ACL/可读）；临时 `%APPDATA%\cdn-ip-pref\.hosts-elevate-*.json*` 文件成功后清理，取消/失败也清理。
  > 实测（UAC 成功后）：`%APPDATA%\cdn-ip-pref` 无 `.hosts-elevate-*` 临时文件残留；`hosts.backup` 所有者为 `BUILTIN\Administrators`，普通用户 `asus` 仍具读写权限（`icacls` 显示 F），GUI 正常读取结果完成并刷新状态/日志。
- [x] **路径含空格/中文**：把 exe 放到 `C:\Test Folder\cdn-ip-pref.exe`、配置放到含空格路径并用 `CDN_IP_PREF_CONFIG` 指定；检查 `ShellExecuteW` 的 `--elevated-apply "<payload>" "<result>"` 参数引号解析、UAC 后 helper 正确定位文件和写 hosts。
  > 实测（未经过 UAC）：exe 放 `C:\测试 目录\cdn-iso.exe`，配置/备份/payload/result 放 `C:\Windows\Temp\opencode\配置 测试`、`参数 测试`；以 `--elevated-apply "<payload>" "<result>"` 直接执行 helper 成功写 hosts/生成备份/回滚并输出可读 result。
- [ ] 以管理员身份直接启动 GUI：检测到已提权，不应再弹 UAC；Apply/Rollback 直接成功。
  > 未测（当前会话无法自动获得真实管理员令牌）。
- [ ] 「回滚上次备份」普通用户启动 → UAC 提权 → 恢复 hosts 且校验；无备份时明确报错；备份编码错误（手动改成 UTF-16）时报错不覆盖。
  > 部分验证：Apply 的 UAC 提权已成功；单元测试 `TestWriteRollback` 覆盖无备份/UTF-16 坏备份报错；helper 直接调用 rollback 恢复原始 hosts 字节并校验；真实 GUI Rollback 的 UAC 流程尚未实测。
- [x] hosts 冲突保护：
  - 手动在 hosts 区块外给配置域名写一行映射 → 应中止且不修改；
  - 已有 IPv6 映射、多别名行、其他工具 `# XXX BEGIN/END` 块含配置域名、缺失 END/重复 BEGIN → 都应错误中止且 hosts 不变。
  > 实测：`TestValidateConflicts` 全部通过；helper 直接调用冲突 hosts 返回 `lower-case false: existing mapping outside managed block...` 且原 hosts hash 不变、无 backup 生成。
- [ ] `hosts.backup` 被提权 helper 写成管理员所有；普通用户 GUI 是否能读/下一次提权覆盖正常；Rollback 是否正常。
  > 部分验证：已确认本次 `hosts.backup` 所有者为 `BUILTIN\Administrators`，普通用户可读取/写入；下一次提权覆盖与 GUI Rollback UAC 尚未实测。
- [ ] `ipconfig /flushdns` 超时/失败不应把成功写入报告失败（当前实现忽略错误，确认行为）。
  > 代码检查确认 `FlushDNS()` 忽略错误；未在实机模拟超时/失败。
- [x] 写 hosts 失败（如 hosts 只读/被占用）时原 hosts 不被破坏（临时用权限/占位模拟）。
  > 实测：临时 hosts 设为只读后 helper 返回 `Access is denied`，原 hosts hash 不变（本次会先生成 backup）。

## 5. 业务功能回归

- [x] 默认配置：延迟上限 `9999`、丢包 `0.05`、候选 256、探测 2 次、并发 64、吞吐 32/6/3×2MB；对照 CFST/Hosts-Optimizer 行为，确认 `trace-ok` 有值时不会因延迟全部被筛掉。
  > 实测：config.json 默认值与代码一致（初测字节实为 1,000,000、决赛 2,000,000、决赛轮数 3；候选/丢包/延迟/并发/探测次数一致）；真实 dry-run 有大量 trace-ok 并成功产出候选。
- [x] 「仅测速」完整跑完显示进度条各阶段（准备/采样/探测/筛选/吞吐初测/吞吐决赛/逐域名验证/写入/完成），结果表出现 `switch`/`keep` 等动作和候选 IP；不写 hosts。
  > 实测：GUI dry-run 110.7s 完整跑完，观察到探测/吞吐/验证/完成进度与结果表 switch/候选 IP；hosts 文件 hash 前后一致。
- [ ] 实际写入后再跑「仅测速」：基线 IP/延迟显示、未达 15%/30ms 阈值时保持 `keep`，不重复切换。
  > 部分验证：未做真实提权写入；单元测试 `TestDryRunAndBaselineThreshold` 通过；实际 dry-run 在已有基线场景（umene）显示 `keep`/基线延迟。
- [x] 禁用吞吐测速（取消「启用吞吐测速」）：应只按延迟排序，仍能完成。
  > 实测：隔离配置 `download_test=false` dry-run 正常完成（keep）。
- [x] 配置校验：非法域名/空域名/过宽 CIDR(/8)/非法数字/未知字段被 GUI 拒绝；保存后路径正确。
  > 实测：GUI 非法域名 `bad domain`、空域名被拒并显示红色错误；单元测试覆盖 port/丢包/过宽 `/8`、非法字段类型、未知 JSON 字段。
- [x] 「高级：Cloudflare IPv4 段」展开可编辑，默认 15 段；保存后生效。
  > 实测：展开后读取到 15 段默认值为可编辑 textarea；删减为 14 段保存后 config.json 持久化为 14 段。
- [x] 日志页实时刷新（`cdn:progress`/`cdn:report` 事件在 WebView2 正常）。
  > 实测：dry-run 期间进度条/阶段文字实时更新，完成后日志与结果更新；修复了托盘/自动完成后按钮状态不恢复的 bug。

## 6. 需要记录/带回的信息

- [x] `%APPDATA%\cdn-ip-pref\cdn-ip-pref.log`、截图（成功与失败各一份）
  > 截图位于 `C:\Windows\Temp\opencode\`（dry1-4、wide、trayresult、iso1-9 等）。
- [x] `Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | fl` 输出、网卡别名/索引、是否开启 TUN
  > 已记录：`xray_tun` index 14（Wintun，RouteMetric 0）与 `以太网` index 19（物理，RouteMetric 0/InterfaceMetric 25），测试时开启 xray_tun。
- [ ] `ipconfig /all`（可脱敏）与测试时是否开代理/TUN
  > 已记录 TUN 开启；未保存完整脱敏 `ipconfig /all`。
- [x] UAC 取消时是否卡在 98% 或正常报错
  > 实测正常报错并进入红色失败态，未卡 98%；hosts/backup 未被修改。
- [x] 任何失败步骤的 stderr/弹窗文字；本清单勾选结果
  > 已记录失败项：`umeme` 排除域名实测与预期不符；其余失败均为预期测试场景。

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

## 8. Windows 实测记录（2027-01-01）

- 环境：Windows 10 19045 x64、Go 1.27.5、Node 26.15.1、npm 11.21.3、wails3 v3.2.0、WebView2 159.0.4402.78。
- `go test ./...`：Windows 原生全部通过（修复了 `TestResolveOutbound` 的 Linux 专用 `lo` 假设和 `TestWriteFailureAndRollback` 的 `/proc` 路径假设）。
- 已修复问题：
  1. PowerShell 输出编码：优先 PowerShell 7 `pwsh`，并对旧版回退强制 UTF-8，解决中文网卡名乱码。
  2. 托盘/自动定时触发完成或失败后，前端 `cdn:progress` 只置忙不恢复，按钮保持 disabled、结果表不刷新；现事件完成后恢复并 `loadState()` 刷新。
  3. 运行中/托盘快捷操作 UI 状态同步（同上）。
- 已知问题/待办：
  1. 排除域名（NXDOMAIN 的 `umeme.tekkam.dpdns.org`）仍被 `/cdn-cgi/trace` 200 判为可用并计划 `switch`，与清单预期不符，需确认是否应增加域名可解析/可归属校验。
  2. UAC 提权成功（Apply）与 UAC 取消（红色失败态、hosts/备份不变、无临时文件残留）均已实机验证；**管理员直启、GUI Rollback 的 UAC 流程**仍需在 UAC 安全桌面补测。
  3. 当前 hosts 已由成功的 Apply 写入 3 条受管映射，如需继续测试基线 keep 场景可直接再跑仅测速。
- 环境备注：当前仓库目录带有 Low Mandatory Level/特殊 ACL（`icacls` 可查看），直接运行位于该目录的 exe 时 WebView2 创建 controller 报 `0x8000ffff`；测试前对 exe 执行 `icacls bin\cdn-ip-pref.exe /setintegritylevel Medium` 后正常（普通用户目录无此限制）。

## 9. Windows run lock（OS 锁）补充测试（commit `14e7a82` 之后）

Linux 已验证 `flock` 互斥；Windows 使用 `LockFileEx` + 普通用户/提权任务跨完整性级别，需要实测：

- [ ] 普通用户 GUI 正在「仅测速」或「立即优选并写入」运行时，触发定时任务（任务计划程序运行 `CDN IP Pref Scheduled Apply`，或手动执行 `cdn-ip-pref.exe --scheduled-apply --config "%APPDATA%\cdn-ip-pref\config.json"`）：
  - 预期：后启动者退出码 2，提示 `another run is already in progress`，日志追加 `SKIPPED: another run is already in progress`；不会并发扫速/写 hosts。
- [ ] 定时任务（最高权限/不同完整性级别）持锁时，普通用户 GUI 点操作：
  - 预期：UI 显示「后台定时任务运行中」并禁用按钮；直接调用返回 `ErrRunInProgress`，不删除锁、不并发运行。
- [ ] 反向：GUI 持锁时，提权/不同账户的定时任务尝试获取同一把锁：
  - 预期：被 `LockFileEx` 拒绝或返回 lock violation（不能因为 `OpenProcess` 权限误判或 ACL 打不开锁文件而并发成功）。
  - 重点检查 `%APPDATA%\cdn-ip-pref\.cdn-ip-pref-run.lock` 的 ACL：普通用户与提权任务（同账户管理员令牌 / SYSTEM）是否都能打开并加锁；若出现 permission denied，应给锁文件显式 DACL（Authenticated Users / SYSTEM / Administrators）。
- [ ] 运行中强杀进程（任务管理器结束 GUI 或 `taskkill /F /PID ...`）：
  - 预期：再次启动/定时任务可立即获取锁（内核自动释放），无需等待，不需删除锁文件；锁文件保留为 sentinel。
- [ ] 预先放一个空/乱码/旧 PID 内容的 `.cdn-ip-pref-run.lock`：
  - 预期：不阻塞，首次获取锁成功（不再有 2 小时 stale 等待）。
- [ ] 两个 GUI 实例或 `--scheduled-apply` 与 GUI 同时启动并发测试：
  - 预期：只有一个真正执行，另一个快速返回冲突；确认没有两把锁同时成立。
- [ ] 锁文件位置一致性：GUI 与定时任务的 `--config` 指向同一配置目录，否则会各自锁不同文件（检查任务 XML 里的 `--config` 路径与 GUI 的 `configPath`）。
