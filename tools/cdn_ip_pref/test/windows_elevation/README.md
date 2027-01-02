# cdn-ip-pref：真实管理员 / SYSTEM 双向提权与真实任务计划触发测试

本目录包含之前 `WINDOWS_TEST.md` 中“因缺少管理员权限未执行”的测试脚本：

- `run-windows-elevation-locktest.ps1`：需要管理员权限（会自提权并弹 UAC）。
- `lockhelper/main.go`：Go 测试助手，按 `runlock.go` 相同逻辑操作 `.cdn-ip-pref-run.lock`：
  `O_CREATE|O_RDWR`，权限不足回退 `O_RDONLY`，然后 `LockFileEx` 排他立即失败模式。
  还提供 `run`（启动子进程并记录 stdout/stderr/退出码/身份）和 `launch`（以普通用户启动带环境变量的 GUI）。

## 运行

先确保 `tools/cdn_ip_pref/bin/cdn-ip-pref.exe` 是最新构建，且已按 `WINDOWS_TEST.md` 准备好
独立测试配置：

```powershell
New-Item -ItemType Directory -Force "$env:APPDATA\cdn-ip-pref-locktest" | Out-Null
Copy-Item "$env:APPDATA\cdn-ip-pref\config.json" "$env:APPDATA\cdn-ip-pref-locktest\config.json" -Force
```

在**普通（非管理员）PowerShell** 中运行（会弹 UAC，点“是”）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\cdn_ip_pref\test\windows_elevation\run-windows-elevation-locktest.ps1
```

推荐参数：

```powershell
# 跳过最后的真实任务完整 apply（只跑锁/跳过互斥测试，最快）
... -SkipApplyRun

# 保留测试创建的 Task Scheduler 任务用于手工检查（默认结束会清理测试任务）
... -KeepTasks

# 不自动弹 UAC，要求当前 PowerShell 已是管理员
... -NoSelfElevate

# 只清理残留的 CDN IP Pref Locktest * 测试任务（不重跑测试、不清空证据目录）
... -CleanupOnly
```

可用参数：
- `-ConfigDir` 默认 `%APPDATA%\cdn-ip-pref-locktest`
- `-Exe` 默认 `tools\cdn_ip_pref\bin\cdn-ip-pref.exe`（脚本会复制到 `C:\ProgramData\cdn-ip-pref-locktest\bin\cdn-ip-pref.exe` 避免仓库目录 Low Integrity 标签问题）
- `-HoldSeconds` 持锁最多等待秒数（默认 30，释放用 release 文件同步，不需要等满）
- `-ApplyTimeoutSeconds` 真实任务完整 apply 超时（默认 360 秒）
- `-SkipApplyRun` 跳过最后“无竞争真实任务 apply”运行
- `-KeepTasks` 保留 `CDN IP Pref Locktest *` 测试任务
- `-NoSelfElevate`

## 脚本实际测什么

1. **普通用户（Medium Integrity，经 Limited 计划任务启动）持锁**：
   - 提权管理员 helper 探针 `BUSY`（不是 permission denied）；
   - 提权管理员真实 `--scheduled-apply` 返回 `exit=2`、stderr 冲突、日志新增 `SKIPPED`；
   - 真实任务计划触发 `CDN IP Pref Locktest UserApply`（当前用户 HighestAvailable）→ 被跳过，日志新增 `SKIPPED`，记录 `LastTaskResult`；
   - 真实任务计划触发 `CDN IP Pref Locktest SystemApply`（`NT AUTHORITY\SYSTEM`）→ 被跳过，日志新增 `SKIPPED`。
2. **提权管理员（High Integrity）持锁**：
   - 普通用户（Limited 任务）探针 `BUSY`；
   - 普通用户 `--scheduled-apply` `exit=2` + `SKIPPED`；
   - 提权 UserApply 任务被跳过；
   - 普通用户 GUI（同样经 Limited 任务启动）显示“后台定时任务运行中”，截图 `gui/gui_under_admin_lock.png`，点击被禁用的“仅测速”无日志新增。
3. **SYSTEM 持锁（真实 SYSTEM 计划任务运行 helper）**：
   - 普通用户探针 `BUSY`、headless `exit=2` + `SKIPPED`；
   - 普通用户 GUI 显示后台运行中，截图 `gui/gui_under_system_lock.png`。
4. **真实 GUI 持锁 + 真实计划任务触发**：
   - 普通用户 GUI 经 Limited 任务启动并自动点击“仅测速”，确认锁 `BUSY`；
   - 触发 `CDN IP Pref Locktest UserApply`（当前用户 HighestAvailable 真实任务）→ 被跳过/日志 `SKIPPED`，GUI 不受影响并正常完成 dry-run，hosts 哈希不变；
   - 若无竞争，再触发一次 `UserApply` 真实任务完整运行：确认任务拿到锁并 `exit=0`、日志出现 `cdn-ip-pref applied:`，记录 hosts 变化/备份。

现有生产任务 `CDN IP Pref Scheduled Apply` **不会被修改或触发**，只把它的 XML 导出到证据目录并报告其当前是否指向测试 exe/config。

## 证据位置

默认输出：`%APPDATA%\cdn-ip-pref-locktest\evidence\elevation_task_run\`

- `transcript.txt`：完整步骤日志
- `results.json` / `summary.txt`：用例 PASS/FAIL 汇总
- `state\*.json`：helper 身份/探针/子进程结果（含 User/Elevated/Integrity/exitCode/stdout/stderr）
- `gui\*.png`：GUI 状态截图
- `existing_production_task.xml`：现有生产任务审计（若存在）

测试任务名均以 `CDN IP Pref Locktest` 开头，默认在 `finally` 中清理。

## 注意

- 脚本需要 Go 来编译 `lockhelper`（自动查找 PATH / scoop / Program Files）。
- 仓库目录若带 `Low Mandatory Level`，直接运行仓库内 exe 会 Access Denied；脚本会自动复制 exe 到 `C:\ProgramData\cdn-ip-pref-locktest\bin\` 以正常 Medium 完整性运行。
- 最后完整 apply 可能按正常规则更新 hosts（会有 `hosts.backup`）；如不希望改动 hosts，可加 `-SkipApplyRun`。
