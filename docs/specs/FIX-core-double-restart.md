# FIX: 每次写配置触发两次核心重启，撞 systemd `StartLimitBurst` 导致核心停摆

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让一次配置写入只触发一次 `wwps-core` 重启，消除 `start-limit-hit`，同时保留启动时的存量配置自愈。

**Architecture:** 给 `ConfigManager::ensure_base_config` 增加显式 `restart_on_stale: bool`。启动路径（`main.rs`）传 `true` 保留自愈；所有“随后会自己重启”的路径（`reload_core`、最小安装）传 `false`，把重启收敛到唯一一次。

**Tech Stack:** Rust（tokio、anyhow）、systemd unit、cargo nextest / clippy。

**Spec:** 本文档（§1–§3 为问题定义，§4–§10 为实施计划）。

- 状态：待实施（本文只描述修复，不改代码）
- 发现时间：2026-12-04 22:33，复现于 2026-12-05 08:04
- 影响：核心被 systemd 拒绝启动，全部节点中断约 6 分钟

---

## 1. 症状

`wwps-core` 在密集创建节点时反复重启，撞上 systemd 默认启动频率限制：

```
2026-12-04 22:33:39  Started ×2
2026-12-04 22:33:43  Started
2026-12-04 22:33:44  Started
2026-12-04 22:33:49  Started
2026-12-04 22:33:49  Failed with result 'start-limit-hit'   ← 服务停摆
2026-12-04 22:40:14  Started                                 ← 6.5 分钟后才恢复
```

`wwps-aegis` 同时记录：

```
[WARN] 检测到核心运行的是旧配置，已重启 wwps-core 收敛
```

2026-12-05 08:04 再次复现：`08:04:17 / :22 ×2 / :27 ×2`，10 秒内 5 次启动，**刚好卡在阈值上未触发**。

## 2. 根因

`wwps-core` 从未因端口绑定失败崩溃。日志中没有任何 `address already in use` / `failed to listen` / `panic`，每次启动都打印 `core: Xray 26.11.9 started`。

真实链路（codegraph + codebase-memory-mcp 双向核验）：

```
create_standalone_config        config.rs:1050-1079
  └─ reload_core                maintenance.rs:148-168
       ├─ ensure_base_config    config.rs:1553-1672
       │    └─ needs_core_restart (mtime > core_start) → control_service(Restart)   ← 第 1 次
       └─ control_service(Restart)                                                  ← 第 2 次
```

关键代码：

```rust
// maintenance.rs:152-155
if wwps_core_running {
    ConfigManager::ensure_base_config().await?;          // 内部可能已重启
    Self::control_service("wwps-core", Restart).await?;  // 再重启一次
}

// config.rs:1422
matches!((core_started, conf_mtime), (Some(start), Some(mtime)) if mtime > start)
```

`needs_core_restart` 用秒级 mtime 与进程启动时间比较；刚写完的批次文件必然比正在运行的旧进程新，因此**每次写配置都会触发两次启动**。一次一键部署写 2~3 个批次文件，即 4~6 次启动 / 10 秒，超过 `StartLimitBurst=5`。

## 3. 与 443 端口无关（已实测排他）

- `443/TCP`（Reality XHTTP）与 `443/UDP`（XHTTP H3）同时监听时，两条入站都有真实 `accepted` 流量（2026-12-05 08:05:59）。
- 人工追加第二个 `443/TCP` 入站，Xray 通过 `SO_REUSEPORT` 绑定成功、日志无错误（后果是连接被内核随机分流，不是崩溃）。
- `start-limit-hit` 期间没有任何绑定错误。

**本修复不改动任何端口/ALPN 策略。**

## 4. 方案

### P0：显式重启开关（根因修复）

```rust
// config.rs
/// `restart_on_stale`: 本函数自行发现“磁盘配置比运行中的核心新”时，是否直接重启核心。
/// 启动路径（main.rs）传 true 保留存量自愈；
/// 随后会自行重启的调用方（reload_core / install_minimal_environment）传 false，
/// 否则同一份配置会触发两次 systemd 启动，撞 StartLimitBurst。
pub async fn ensure_base_config(restart_on_stale: bool) -> Result<()>
```

判定收敛为单一纯函数，便于单测：

```rust
fn should_restart_for_config(
    restart_on_stale: bool,
    patched: usize,
    core_running: bool,
    core_started: Option<u64>,
    conf_mtime: Option<u64>,
) -> bool {
    restart_on_stale
        && Self::needs_core_restart(patched, core_running, core_started, conf_mtime)
}
```

调用点（编译器强制每个调用点显式选择，不会漏改）：

| 调用点 | 传值 | 理由 |
| --- | --- | --- |
| `main.rs:168`（aegis 启动） | `true` | 存量自愈：无后续 reload，必须自己重启 |
| `maintenance.rs:153`（`reload_core`） | `false` | 下一行就 `Restart`，避免双启动 |
| `installer.rs:584`（`install_minimal_environment`） | `false` | `:591` 随后 `reload_core()`，避免双启动 |

**注意**：不要把 `ensure_base_config` 的重启分支直接删掉——`main.rs:168` 是启动自愈的唯一触发点（图谱 `trace_path` 显示 `in=1` 是漏报，`search_code` 才找到 `main.rs:168` 与 `installer.rs:584`）。

### P1：放宽启动频率上限（防御纵深）

即使 P0 落地，单次部署仍有 2~3 次重启；用户 10 秒内连点两次部署仍可能触发限制。把 unit 模板改为：

```ini
[Unit]
Description=wwps-core Service
After=network.target
StartLimitIntervalSec=30
StartLimitBurst=10
```

`installer.rs:986-1001`（`install_systemd_service`）。已部署机器通过 drop-in 生效：

```ini
# /etc/systemd/system/wwps-core.service.d/90-start-limit.conf
[Unit]
StartLimitIntervalSec=30
StartLimitBurst=10
```

## 5. 变更清单

| 文件 | 位置 | 变更 |
| --- | --- | --- |
| `rust/aegis/src/core/xray/config.rs` | 1553、1575 | 签名加 `restart_on_stale: bool`；判定改走 `should_restart_for_config` |
| `rust/aegis/src/core/xray/config.rs` | 2947 附近 tests | 新增 `ensure_base_config_respects_restart_flag` |
| `rust/aegis/src/core/system/maintenance.rs` | 153 | `ensure_base_config(false)` |
| `rust/aegis/src/main.rs` | 168 | `ensure_base_config(true)` |
| `rust/aegis/src/core/xray/installer.rs` | 584 | `ensure_base_config(false)` |
| `rust/aegis/src/core/xray/installer.rs` | 986-1001 | P1：unit 增加 `StartLimitIntervalSec/Burst`，抽出可测的 `core_service_unit()` |

不涉及：`xhttp.rs`、`ops.rs`、任何 443/ALPN 逻辑、Xray 二进制。

## 6. 测试计划（TDD）

- 单测 1：`should_restart_for_config(false, 1, true, Some(1), Some(1)) == false`（本次修复的核心断言）。
- 单测 2：`should_restart_for_config(true, 0, true, Some(1), Some(2)) == true`（启动自愈不回归）。
- 单测 3（P1）：`core_service_unit()` 同时包含两个 StartLimit 指令。
- 保留现有 `reality_fallback_restart_decision` 不变。
- 编译期检查：3 个调用点全部显式传参，漏改即编译失败。

## 7. 验收标准

1. `cargo fmt --check`、`cargo clippy -p aegis --all-targets -- -D warnings`、`cargo nextest run -p aegis` 全绿。
2. 线上创建单个批次后，journal 中该批次只对应 **1 条** `Started wwps-core`：

   ```bash
   journalctl -u wwps-core --since "-30s" | grep -c "Started wwps-core"
   ```

3. 一键部署（H3 模式）后 10 秒内启动次数 ≤ 3，无 `start-limit-hit`。
4. 自愈不回归：`touch /etc/wwps/wwps-core/conf/batch_*_inbounds.json && systemctl restart wwps-aegis`，核心应被重启一次（日志出现 `检测到核心运行的是旧配置`）。

## 8. 回滚

单 commit 回滚即可；若 P1 已下发 unit，删除 drop-in 后 `systemctl daemon-reload && systemctl reset-failed wwps-core`。

## 9. 风险

- **启动自愈回归**：若 `main.rs:168` 误传 `false`，存量旧配置节点不会自动收敛。由单测 2 + §7.4 覆盖。
- **并发重启**：两个部署命令并行仍可能叠加重启；P1 把窗口从 5/10s 放宽到 10/30s。
- **systemd 版本**：`StartLimit*` 在 `[Unit]` 段适用于 systemd ≥ 229（目标机 257）。
- **install 路径**：`install_minimal_environment` 之后仍有 `reload_core()`，传 `false` 不改变最终结果。

## 10. 任务拆解

### Task 1: 重启开关（P0）

**Files:**
- Modify: `rust/aegis/src/core/xray/config.rs:1553-1600`
- Modify: `rust/aegis/src/core/system/maintenance.rs:153`
- Modify: `rust/aegis/src/main.rs:168`
- Modify: `rust/aegis/src/core/xray/installer.rs:584`
- Test: `rust/aegis/src/core/xray/config.rs`（tests 模块）

**Interfaces:**
- Produces: `ConfigManager::ensure_base_config(restart_on_stale: bool) -> Result<()>`；`ConfigManager::should_restart_for_config(restart_on_stale, patched, core_running, core_started, conf_mtime) -> bool`

- [ ] **Step 1: 写失败测试**（config.rs tests 模块）

```rust
#[test]
fn ensure_base_config_respects_restart_flag() {
    assert!(!ConfigManager::should_restart_for_config(false, 1, true, Some(1), Some(1)));
    assert!(!ConfigManager::should_restart_for_config(false, 0, true, Some(1), Some(2)));
    assert!(ConfigManager::should_restart_for_config(true, 0, true, Some(1), Some(2)));
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p aegis ensure_base_config_respects_restart_flag`
Expected: 编译失败，`should_restart_for_config` 不存在。

- [ ] **Step 3: 实现**

`config.rs`：新增 `should_restart_for_config`（§4 代码），`ensure_base_config` 加参数，`if restart_on_stale && Self::needs_core_restart(...)` 改为调用该函数；同步改 3 个调用点（`main.rs` → `true`，`maintenance.rs`/`installer.rs` → `false`）。

- [ ] **Step 4: 运行测试**

Run: `cargo test -p aegis ensure_base_config_respects_restart_flag reality_fallback_restart_decision`
Expected: PASS。

- [ ] **Step 5: 质量门禁与提交**

```bash
cargo fmt --check
cargo clippy -p aegis --all-targets -- -D warnings
cargo nextest run -p aegis
git add rust/aegis/src/core/xray/config.rs rust/aegis/src/core/system/maintenance.rs rust/aegis/src/main.rs rust/aegis/src/core/xray/installer.rs
git commit -m "fix(xray): avoid double core restart on every config write"
```

### Task 2: unit 启动频率兜底（P1）

**Files:**
- Modify: `rust/aegis/src/core/xray/installer.rs:986-1001`
- Test: 同文件 `#[cfg(test)]`

**Interfaces:**
- Produces: `fn core_service_unit() -> String`（`install_systemd_service` 改用该函数）

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn core_service_unit_sets_start_limit() {
    let unit = core_service_unit();
    let unit_section = unit
        .split("[Service]")
        .next()
        .expect("unit 必须有 [Unit] 段");
    assert!(unit_section.contains("StartLimitIntervalSec=30"));
    assert!(unit_section.contains("StartLimitBurst=10"));
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p aegis core_service_unit_sets_start_limit`
Expected: 编译失败，`core_service_unit` 不存在。

- [ ] **Step 3: 实现**

把 `install_systemd_service` 里的 `format!` 抽成 `core_service_unit()`，`[Unit]` 段加入两行；函数体改为 `let unit = core_service_unit();`。

- [ ] **Step 4: 运行测试 + 质量门禁 + 提交**

```bash
cargo test -p aegis core_service_unit_sets_start_limit
cargo fmt --check && cargo clippy -p aegis --all-targets -- -D warnings
git add rust/aegis/src/core/xray/installer.rs
git commit -m "fix(systemd): raise wwps-core start-limit window"
```

### Task 3: 线上验证（不提交代码）

- [ ] 部署后执行 §7 的 4 条验收命令，记录每条 `Started` 对应的批次文件。
- [ ] 若仍出现 2 次重启，检查是否有未覆盖的 `ensure_base_config` 调用点（`search_code` 复核）。

---

## Review Focus

1. `main.rs:168` 启动自愈必须仍传 `true`——写错会让存量旧配置永远不收敛。
2. `installer.rs:584` 之后确实有 `reload_core()`（`:591`），传 `false` 才不会丢重启。
3. 两个部署命令并发时重启仍会叠加；P1 之后 10/30s 的窗口是否足够。
4. sing-box 的 `ensure_base_config` 是另一个同名函数，不要误改。
5. `StartLimit*` 必须放在 `[Unit]` 段，放 `[Service]` 在新 systemd 上会被忽略。
