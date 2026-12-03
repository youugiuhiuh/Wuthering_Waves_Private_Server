# TODO: XDRIVE 中国区 3 个免费 S3 后端

Spec: `rust/aegis/docs/design/2026-12-03-xdrive-china-free-s3-providers-spec.md`
Plan: `tasks/xdrive-china-free-s3/plan.md`

## Wave 1（并行）

- [ ] Task 1: `xdrive.rs` 常量 + `new_tigris` / `new_filebase` / `new_ibm_cos` + 单测
  - Verify: `cargo test -p aegis xdrive`
  - Files: `rust/aegis/src/core/xray/xdrive.rs`
- [ ] Task 2: i18n 三语言按钮/步骤文案 + 更新 `xdrive_region_cn`
  - Verify: 三份 YAML key 集合一致、非空
  - Files: `rust/aegis/src/resources/i18n/{zh,en,ja}.yml`

## Wave 2（依赖 Wave 1，并行）

- [ ] Task 3: `message.rs` 向导分支 + 向导测试
  - Verify: `cargo test -p aegis xdrive`
  - Files: `rust/aegis/src/shared/handlers/message.rs`
- [ ] Task 4: `xray.rs` 中国区菜单/首段提示 + 菜单测试
  - Verify: `cargo test -p aegis xray`
  - Files: `rust/aegis/src/shared/handlers/xray.rs`

## Checkpoint: After Wave 2

- [ ] `cargo fmt --all --check`
- [ ] `cargo test -p aegis xdrive`
- [ ] `cargo test -p aegis xray`
- [ ] 新增 clippy 问题为 0（基线仍红）

## Wave 3（串行）

- [ ] Task 5: 全量验证 + diff 审查 + 提交
  - `cargo clippy --all-targets --all-features -- -D warnings`（不新增）
  - `cargo nextest run -p aegis`（或 `cargo test -p aegis`）
  - 每提交 ≤200 行 patch
  - `code-review-and-quality` 审查
