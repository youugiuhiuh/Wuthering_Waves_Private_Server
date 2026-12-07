# TODO: 配置删除浏览器（A 标签 + B 分组）

Spec: `docs/specs/SPEC-config-delete-browser.md`
Branch: `feat/config-delete-browser`
Baseline: `69fc04b`

> 并发边界：**并行组 1** = T1（`shared/config_browser.rs` + `shared/mod.rs`）｜T2（`core/xray/config.rs` + `core/singbox/config.rs`），无共享文件。
> **并行组 2** = T3（`shared/handlers/xray.rs`）｜T4（`shared/handlers/singbox.rs`）｜T5（三个 i18n yml），无共享文件。

## Phase 1 — 纯函数与新原语（并行）

- [x] T1 新建 `src/shared/config_browser.rs`：`ConfigGroup` / `Entry` / `parse_entry` / `sort_entries` / `group_entries` / `paginate` / `label_from_config` / `format_ts`；`shared/mod.rs` 挂 `pub mod config_browser;`
  - Acceptance：Spec §8 T1–T7 全绿；最坏 callback 长度 ≤64 被单测钉死；坏 JSON 不 panic
  - Verify：`cargo +nightly nextest run -E 'test(config_browser)' --cargo-profile fast-test` → **16 passed**
  - 额外补了 `ConfigGroup::key()/from_key()`：callback 里带组 id 需要编解码（spec 只写了 `xd:{group}` 没定义 codec）
  - Size：L

- [x] T2a `core/xray/config.rs`：`generate_secure_batch_filename` 插入 Unix 秒时间戳 — done `2e2ec09`
  - Acceptance：`batch_reality_1758970000_a1b2c3d4_inbounds.json` 形状；`list_inbound_files_by_proto` 对新旧名都命中
  - 新增 `list_inbound_files_by_proto_in(dir, proto)` 作为目录级测试缝（避免测试碰 `/etc/wwps`）

- [x] T2b `core/singbox/config.rs`：新增 `delete_files_at(&[PathBuf])`（内部释放 hy2 hop 段、不重载）— done `2e2ec09`
  - `extract_hysteria2_ports_from_config` / `extract_ports_recursive` 放宽为 `pub(crate)`（确认页要展示将释放的端口）— done `e7ca037`

## Phase 2 — handler 改造（并行，依赖 T1 的 API）

- [x] T3 `shared/handlers/xray.rs`：`cfg_del_select` 改为分组首屏 → `xd:{group}` → 分页 `xp:{group}:{page}` → 单条确认 `xf:{name}` / `xc:{name}`；组级 `xn/xny/xg/xgy` — done `a3b20f3`
  - 旧 `cfg_del_file:` / `cfg_del_confirm:` 下标回调与 `.take(50)` 已删除

- [x] T4 `shared/handlers/singbox.rs`：同 T3，前缀 `sd/sp/sf/sc/sn/sny/sg/sgy` — done `92f1198`
  - 旧 `sb_del_file:{index}` 分支已删除；删除统一走 `delete_files_at` + 调用方 `reload_service()`

- [x] T5 `resources/i18n/{en,zh,ja}.yml` 25 个新 key + `tests/config_delete_i18n_parity.rs` 守门测试 — done `d404f65`（2 tests passed）

## Phase 3 — 收尾（串行）

- [x] T6 门禁 — `cargo +nightly nextest run --cargo-profile fast-test` → **1583 passed, 1 skipped**；`cargo clippy --all-targets -- -D warnings` → 0 errors；`cargo fmt --check` → 仅 `core/security/tls_probe.rs` 1 处**基线已有**差异（main 上同存，按计划不修）
- [x] T7 Code review（reviewer，`69fc04b..HEAD`）：**0 Blocker / 2 Should-fix / 7 Nit**
  - Should-fix 1（真 bug，已修 `78ee648`）：`Redirect` 复用同一 `callback_id`，`xc:`/`sc:` 已回答过；redirect 目标再 `answer_callback(...)?` 会被 Telegram 拒绝并中断整个循环 → `edit_message` 不执行，用户停在已失效的确认页。改为非致命 `let _ = ...await`
  - Should-fix 2（已证伪）：reviewer 说没有 i18n 存在性测试 —— 实际 `tests/config_delete_i18n_parity.rs` 已存在并通过（reviewer 无 shell，看不到 git 已提交范围）
  - Nit 已修：singbox 确认页 label/name 未 HTML 转义；xray 两组都叫 `Hysteria2` 无法区分；singbox 组小仍显示「删最旧 10 个」；`delete_files_at` 的 `let _ = reload_core()` 改为 `log::warn!`；超 64 字节手工文件名会让整页打不开（改为跳过该条 + warn）
  - Nit 明确不修：目录不可读与目录为空在 UI 上无法区分（pre-existing）；`config_path` 硬编码目录导致 xray 侧无法做端到端单测（spec 允许降到真机验收）
- [ ] T8 真机验收（Telegram + `--matrix` 各看一遍分组屏与分页）+ PR + 合并 + 清理 worktree
