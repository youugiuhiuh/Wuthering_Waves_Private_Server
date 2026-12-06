# TODO: 配置删除浏览器（A 标签 + B 分组）

Spec: `docs/specs/SPEC-config-delete-browser.md`
Branch: `feat/config-delete-browser`
Baseline: `69fc04b`

> 并发边界：**并行组 1** = T1（`shared/config_browser.rs` + `shared/mod.rs`）｜T2（`core/xray/config.rs` + `core/singbox/config.rs`），无共享文件。
> **并行组 2** = T3（`shared/handlers/xray.rs`）｜T4（`shared/handlers/singbox.rs`）｜T5（三个 i18n yml），无共享文件。

## Phase 1 — 纯函数与新原语（并行）

- [ ] T1 新建 `src/shared/config_browser.rs`：`ConfigGroup` / `Entry` / `parse_entry` / `sort_entries` / `group_entries` / `paginate` / `label_from_config` / `format_ts`；`shared/mod.rs` 挂 `pub mod config_browser;`
  - Acceptance：Spec §8 T1–T7 全绿；最坏 callback 长度 ≤64 被单测钉死；坏 JSON 不 panic
  - Verify：`cargo +nightly nextest run -E 'test(config_browser)' --cargo-profile fast-test`
  - Size：L

- [ ] T2a `core/xray/config.rs`：`generate_secure_batch_filename` 插入 Unix 秒时间戳
  - Acceptance：`batch_reality_1758970000_a1b2_inbounds.json` 形状；`list_inbound_files_by_proto` 对新旧名都命中（Spec §8 T8）
  - Verify：`cargo +nightly nextest run -E 'test(generate_secure_batch_filename) or test(list_inbound_files_by_proto)' --cargo-profile fast-test`
  - Size：XS

- [ ] T2b `core/singbox/config.rs`：新增 `delete_files_at(&[PathBuf])`，语义对齐 xray 版（删前读 hy2 端口、逐个释放 hop 段、重载由调用方做）
  - Acceptance：Spec §8 T9（删 2 留 1 / 端口段被释放 / 不存在的路径不报错不误删）
  - Verify：`cargo +nightly nextest run -E 'test(delete_files_at)' --cargo-profile fast-test`
  - Size：S

## Phase 2 — handler 改造（并行，依赖 T1 的 API）

- [ ] T3 `shared/handlers/xray.rs`：`cfg_del_select` 改为分组首屏 → `xd:{group}` → 分页列表 `xp:{group}:{page}` → 单条确认 `xf:{name}` / `xc:{name}`；组级 `xn/xny/xg/xgy`
  - Acceptance：Spec §8 T10–T11（xray 侧）；所有文件级 callback 用 basename，**不再出现下标**；`take(50)` 静默截断移除，改为分页
  - Verify：`cargo +nightly nextest run -E 'test(cfg_del) or test(delete)' --cargo-profile fast-test`
  - Size：L

- [ ] T4 `shared/handlers/singbox.rs`：同 T3，callback 前缀 `sd/sp/sf/sc/sny/sgy`
  - Acceptance：Spec §8 T10–T11（sing-box 侧）；组级删除走 T2b 的 `delete_files_at`；删完仍由调用方 `reload_service`
  - Size：L

- [ ] T5 `resources/i18n/{en,zh,ja}.yml`：补齐 Spec §7 全部 key，三语键集合一致
  - Verify：`cargo +nightly nextest run -E 'test(i18n)' --cargo-profile fast-test`（若存在）+ 手工比对三语 key 数
  - Size：M

## Phase 3 — 收尾（串行）

- [ ] T6 门禁：`cargo fmt --check` ｜ `cargo clippy --all-targets -- -D warnings`（**不新增**；基线已有 `runtime.rs:25` UnreachableCall + goldberg unused-dep，不修）｜ `cargo +nightly nextest run --cargo-profile fast-test`
- [ ] T7 Code review（`code-review-and-quality`）+ 真机验收（Telegram + `--matrix` 各看一遍分组屏与分页）
- [ ] T8 PR + 合并 + 清理 worktree
