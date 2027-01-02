# Windows 实机测试清单：run lock（2027-01-02 后，commit `14e7a82`）

范围：只测 Windows 的 OS run lock（`runlock_windows.go`：`LockFileEx` / `UnlockFileEx`）和普通用户 GUI ↔ 提权定时任务的双向互斥、ACL、崩溃释放、旧锁兼容。
Linux 已验证 `flock` 分支正确，不再重复。

## 0. 准备

- [ ] 使用最新代码重新在 Windows 原生构建：
  ```powershell
  cd <repo>\tools\cdn_ip_pref
  wails3 build
  ```
  确认 exe 含 `runlock_windows.go`（无 `proc_windows.go`；可用 `Select-String` 或看源码提交 `14e7a82`）。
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

## 7. 记录带回

- [ ] `%APPDATA%\cdn-ip-pref-locktest\cdn-ip-pref.log`（含 `SKIPPED` / 运行记录）
- [ ] `icacls` 锁文件输出、锁文件大小/内容
- [ ] 每一步实际退出码、GUI 错误提示截图
- [ ] 失败步骤的 PowerShell 完整输出

## 已知高风险点

| 位置 | 风险 | 验证 |
| --- | --- | --- |
| `runlock_windows.go` | `LockFileEx` 参数/锁区间/`ERROR_LOCK_VIOLATION` 映射 | 双向并发、重复获取 |
| `runlock.go` | 普通用户 vs 提权任务打开同一文件 / `O_RDONLY` 回退 | 第 3 节 ACL 实测 |
| `runlock_windows.go` `UnlockFileEx`/CloseHandle | 释放后能否立即重新获取；强杀后异步释放 | 第 4、6 节 |
| 任务 XML `--config` | GUI 与定时任务锁目录不一致 | 第 0 节配置路径核对 |
