# Windows 实机测试清单：run lock + TUN 直连绕过（2027-01-02 后）

范围：
1. Windows OS run lock（`runlock_windows.go`：`LockFileEx` / `UnlockFileEx`）和普通用户 GUI ↔ 提权定时任务的双向互斥、ACL、崩溃释放、旧锁兼容。Linux 已验证 `flock` 分支正确，不再重复。
2. `internal/netdirect` Windows 网卡筛选与 TUN 直连绕过（commit `ade6723`）：自动/显式出站网卡不得选到 TUN/虚拟网卡，Xray-core / sing-box TUN 下探测仍走物理网卡。

## 0. 准备

- [ ] 使用最新代码重新在 Windows 原生构建：
  ```powershell
  cd <repo>\tools\cdn_ip_pref
  wails3 build
  ```
  确认 exe 含 `runlock_windows.go`、`internal/netdirect/netdirect.go`（提交至少包含 `14e7a82`、`ade6723`）。
- [ ] 构造独立测试配置，避免污染日常配置：
  ```powershell
  New-Item -ItemType Directory -Force "$env:APPDATA\cdn-ip-pref-locktest" | Out-Null
  Copy-Item "$env:APPDATA\cdn-ip-pref\config.json" "$env:APPDATA\cdn-ip-pref-locktest\config.json"
  ```
  后续 GUI 与 headless 都指向同一测试配置目录（启动 GUI 时可用 `CDN_IP_PREF_CONFIG="$env:APPDATA\cdn-ip-pref-locktest\config.json"`）。
- [ ] 确认 GUI 与定时任务使用同一 `--config` 路径（锁文件在配置目录 `.cdn-ip-pref-run.lock`；路径不一致会锁不同文件导致并发）。检查任务 XML / `scheduler_windows.go` 生成的 Scheduled Apply 参数。

## 1. GUI 持锁 → 定时任务/headless 被拒绝

- [ ] 普通用户启动 GUI（测试配置），点「仅测速」或「立即优选并写入」，运行期间执行：
  ```powershell
  & ".\bin\cdn-ip-pref.exe" --scheduled-apply --config "$env:APPDATA\cdn-ip-pref-locktest\config.json"
  echo "exit=$LASTEXITCODE"
  ```
  - 预期：`exit=2`，stderr/输出 `another run is already in progress`，日志追加 `SKIPPED: another run is already in progress`；
  - 预期：Terminal/任务不会同时开始扫描或写 hosts；GUI 运行不受影响。
- [ ] 同样用任务计划程序手动触发 `CDN IP Pref Scheduled Apply`（若已安装指向同一配置）：应被拒绝/跳过，日志有 `SKIPPED`。

## 2. 定时任务/提权持锁 → GUI 被拒绝

- [ ] 让提权定时任务处于运行中（或启动一个最高权限的 headless 进程并确保它持有锁；如耗时太短，可临时用一个保留锁的小 helper 进程），普通用户 GUI 点「仅测速/立即优选」：
  - 预期：UI 显示「后台定时任务运行中，请等待完成后再试」，按钮禁用/拒绝操作；
  - 预期：不会因为进程 PID 权限无法查询而误删锁，不会并发启动。
- [ ] 直接看 `IsBackgroundRunning`/GUI 状态：应反映后台持锁，而不是误判为“已死”或空闲。

## 3. 跨完整性级别 / ACL（最关键）

- [ ] 普通用户 GUI 创建锁文件（运行一次即生成 `%APPDATA%\cdn-ip-pref-locktest\.cdn-ip-pref-run.lock`），检查 ACL：
  ```powershell
  icacls "$env:APPDATA\cdn-ip-pref-locktest\.cdn-ip-pref-run.lock"
  ```
- [ ] 普通用户持锁时，最高权限（RunLevel HighestAvailable）或 SYSTEM 的定时任务尝试 `LockFileEx`：
  - 预期：能被 OS 锁拒绝（`ERROR_LOCK_VIOLATION`），返回冲突，不并发；
  - **不能**出现 `permission denied`/打开锁文件失败导致任务误以为可运行。
- [ ] 反向：提权/SYSTEM 任务先创建并持锁，普通用户 GUI 尝试获取：
  - 预期：同账户普通权限与管理员令牌都能打开/被拒绝；若打不开（permission denied），记录 `icacls` 输出——需要给锁文件显式 DACL（Authenticated Users/SYSTEM/Administrators）。
- [ ] 若锁文件已由 root/SYSTEM 创建且普通用户只读：确认 `runlock.go` 的 `O_RDONLY` 回退在 Windows 上同样可 `LockFileEx`（若不行需调整实现或 ACL）。

## 4. 崩溃/强杀后的自动释放

- [ ] GUI 运行中点任务管理器「结束任务」或：
  ```powershell
  taskkill /F /PID <gui-pid>
  ```
- [ ] 立即执行（无需等）：
  ```powershell
  & ".\bin\cdn-ip-pref.exe" --scheduled-apply --config "$env:APPDATA\cdn-ip-pref-locktest\config.json"
  ```
  预期：能立即获取锁并正常运行/走到业务阶段（不再卡 2 小时，无需删除锁文件）。
- [ ] 检查锁文件仍存在（sentinel 故意保留，0 字节/旧内容均可），但已解锁；重复获取/释放正常。
- [ ] 强杀提权→GUI 反向同样验证一次。

## 5. 旧/损坏锁文件兼容

- [ ] 分别写入以下内容到 `.cdn-ip-pref-run.lock`：
  - 空文件
  - `garbage`
  - `0 0\n`
  - `999999 1700000000\n`
- [ ] 每次都直接运行 `--scheduled-apply`/GUI 仅测速：
  - 预期：**不阻塞**、不等 2 小时、不需要手工删除，首次即可获取 OS 锁；
  - 预期：获取后锁文件仍保留，不会被无条件删除（不再有删除他人新锁竞态）。

## 6. 并发启动压力测试

- [ ] 同时启动两个 GUI 或 GUI + `--scheduled-apply`（可用 PowerShell `Start-Job`/`Start-Process` 同时起多个）：
  - 预期：只有一个真正执行扫描/写 hosts，其余快速返回冲突/skip；
  - 重复多轮，确认不会出现两个同时进入扫描阶段。
- [ ] 快速连续运行多次（运行结束→重跑）：每次都能重新获取锁，无残留阻塞。
- [ ] 锁文件一直保留在配置目录；检查无 `.cdn-ip-pref-run.lock.tmp` 等异常残留。

## 7. netdirect：网卡筛选与 TUN 直连绕过（commit `ade6723`）

### 7.1 查看网卡元数据与默认路由

- [ ] 启动 Xray-core 或 sing-box TUN 后记录网卡元数据与默认路由：
  ```powershell
  Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetAdapter |
    Select-Object InterfaceIndex, Name, InterfaceDescription, InterfaceType, Virtual, HardwareInterface |
    Format-Table -AutoSize
  Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' |
    Sort-Object RouteMetric, InterfaceMetric |
    Format-Table InterfaceIndex, InterfaceAlias, RouteMetric, InterfaceMetric
  ```
  - 预期：物理以太网/Wi-Fi 为 `HardwareInterface=True`、`Virtual=False`；
  - 预期：Wintun / `singbox_tun` / `xray_tun` / Mihomo 等 TUN 为 `InterfaceType` 53/131 或 `HardwareInterface=False`；
  - 记录物理网卡与 TUN 的名称、索引、RouteMetric。

### 7.2 自动探测

- [ ] 配置 `outbound_interface` 留空、`require_direct=true`，在 TUN 运行且其默认路由 metric 更低时启动 GUI 并刷新状态：
  - 预期：左侧「出站接口」显示物理网卡（例如 `Ethernet (index 10)`），不能显示 `singbox_tun` / `xray_tun` / `Wintun`。
- [ ] 点「仅测速（不写 hosts）」：应正常完成探测，日志无 PowerShell 解析失败、`DirectBindError` 或误选 TUN；hosts 不被修改。
- [ ] 关闭 TUN 后再刷新/仅测速：仍能自动选择同一物理网卡。
- [ ] 若 PowerShell/CIM 查询失败或所有物理网卡被拒：预期 fail-closed 并提示指定 `outbound_interface`，不能静默回退到 TUN/未绑定。

### 7.3 显式配置校验

- [ ] `outbound_interface` 分别填 TUN 名称（如 `singbox_tun`、`xray_tun`、`Mihomo`、`Wintun`）和 TUN 的 ifIndex 数字：
  - 预期：刷新状态/运行报「Windows 网卡 ... 是 TUN/虚拟网卡，不能作为直连出站」；
  - 预期：`require_direct=true` 时整轮失败，hosts 不变、无备份覆盖。
- [ ] 填物理网卡名称或 ifIndex：正常识别并可完成仅测速。
- [ ] 云主机/Hyper-V 等非典型网卡若因 `HardwareInterface=False` 被误拒，记录 `MSFT_NetAdapter` 的 `Name`、`InterfaceDescription`、`InterfaceType`、`Virtual`、`HardwareInterface` 输出带回。

### 7.4 Xray-core / sing-box TUN 实机行为

- [ ] Xray-core TUN（Windows，`autoSystemRoutingTable` + `autoOutboundsInterface=auto`）：出站显示物理网卡，仅测速成功，候选 trace/吞吐正常；
  - 若同时开启 `autoSystemWfpBlockLeak` 且覆盖 TCP/UDP/`all`，其他进程直连会被 WFP 拦截，记录该失败为预期 fail-closed（不能误判为选中 TUN）。
- [ ] sing-box TUN（Windows，`auto_route=true`、`strict_route=true`；Windows 无 `auto_redirect`）：出站显示物理网卡，仅测速成功，日志无 `DirectBindError`，hosts 不变。
- [ ] 定时任务路径同样验证（Xray-core TUN 与 sing-box TUN 各一次）：用任务计划程序手动触发，或执行与任务 XML 相同的命令：
  ```powershell
  & ".\bin\cdn-ip-pref.exe" --scheduled-apply --config "$env:APPDATA\cdn-ip-pref-locktest\config.json"
  echo "exit=$LASTEXITCODE"
  ```
  - 预期：`--scheduled-apply` 与 GUI 走同一 `service.Run` / `netdirect.ResolveOutbound`，自动选物理网卡并成功完成（exit 0），日志记录本次结果，hosts 按正常规则更新；
  - 预期：`outbound_interface` 显式填 TUN 名称或 TUN ifIndex 时，定时任务同样拒绝并失败（非 0 退出 / `FAILED` 日志），hosts 不变；
  - 注意：定时任务必须与 GUI 使用同一 `--config` 配置目录，且配置 `require_direct=true`；若设 `false` 则仍允许未绑定降级，TUN 下可能走 TUN。
- [ ] 记录探测日志中的候选 IP/延迟/吞吐，并与关闭 TUN 的结果对比，确认没有经 TUN 代理路径转发；强制直连不能读取代理环境变量/系统代理或降级。

## 8. 记录带回

- [ ] `%APPDATA%\cdn-ip-pref-locktest\cdn-ip-pref.log`（含 `SKIPPED` / 运行记录）
- [ ] `icacls` 锁文件输出、锁文件大小/内容
- [ ] 第 7 节：`MSFT_NetAdapter` / `Get-NetRoute` 输出、GUI 出站接口截图、TUN 显式配置拒绝报错、Xray/sing-box TUN 下 dry-run 日志
- [ ] 每一步实际退出码、GUI 错误提示截图
- [ ] 失败步骤的 PowerShell 完整输出

## 已知高风险点

| 位置 | 风险 | 验证 |
| --- | --- | --- |
| `runlock_windows.go` | `LockFileEx` 参数/锁区间/`ERROR_LOCK_VIOLATION` 映射 | 双向并发、重复获取 |
| `runlock.go` | 普通用户 vs 提权任务打开同一文件 / `O_RDONLY` 回退 | 第 3 节 ACL 实测 |
| `runlock_windows.go` `UnlockFileEx`/CloseHandle | 释放后能否立即重新获取；强杀后异步释放 | 第 4、6 节 |
| 任务 XML `--config` | GUI 与定时任务锁目录不一致 | 第 0 节配置路径核对 |
| `internal/netdirect/netdirect.go` PowerShell `MSFT_NetAdapter` 元数据 | `HardwareInterface`/`InterfaceType` 字段缺失或云网卡报 false 导致误拒/误选 | 第 7.1–7.3 节 |
| `internal/netdirect/netdirect.go` / `bind_windows.go` | `IP_UNICAST_IF` 与 Xray WFP block-leak / sing-box TUN 交互导致走 TUN 或被拦 | 第 7.4 节 |
