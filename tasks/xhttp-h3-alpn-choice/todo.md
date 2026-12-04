# TODO: XHTTP TLS H3 — 有域名流程内选择 H2/H3

Source spec: `rust/aegis/docs/design/2026-12-04-xhttp-tls-h3-alpn-choice-delta.md`
Plan: `tasks/xhttp-h3-alpn-choice/plan.md`
Branch: `feat/xhttp-h3-alpn-choice`
Baseline: `a5a8271`（待 nextest 结果填入）

> 并发边界：Task 1 与 Task 2 都碰 `src/shared/handlers/xray.rs`，必须 T1 → T2 串行。

## Phase 0 — 基线

- [x] B0 基线测试干净：`a5a8271` → 1486 passed, 1 skipped（首跑 flake，重跑绿）
  - Verify：`cargo nextest run --cargo-profile fast-test`

## Phase 1 — Core

- [x] Task 1 一键部署 H3 plumbing — `bcab2ea` + `95871da`，review Approved
  - Acceptance：`OneClickH3`；ACME 路径；`run_one_click(alpn)`；DomainReady H2/H3；H3 文案
  - Verify：`cargo nextest run -E 'test(acme_sources) | test(one_click)' --cargo-profile fast-test` + `cargo check --lib`
  - Files：`types.rs`、`message.rs`、`dispatch.rs`、`ops.rs`、`xray.rs`（调用点）
  - Deps：— ｜ Size：M

## Checkpoint A

- [ ] Task 1 聚焦测试全绿
- [ ] `cargo check --lib` 通过

## Phase 2 — UI & Copy

- [x] Task 2 H2/H3 选择、文案、报告保留 — `58a628d`..`2baa24c`，review Approved
  - Acceptance：移除独立 H3 菜单；两条有域名流程先选 H2/H3；H3 notice；报告保留；三语
  - Verify：`cargo nextest run -E 'test(xhttp_h3) | test(domain_yes) | test(i18n)' --cargo-profile fast-test`
  - Files：`xray.rs`、`i18n/{zh,en,ja}.yml`
  - Deps：Task 1 ｜ Size：M

## Checkpoint B

- [ ] 两个入口都能选 H2/H3
- [ ] 结果报告保留，链接仍删除
- [ ] 三语一致

## Phase 3 — Verify

- [x] Task 3 全量质量门 — fmt/clippy(-A deprecated)/nextest 1492/doc 全过（严格 clippy 仅基线 rustls deprecation）
  - `cargo fmt --check`
  - `cargo clippy --lib --all-features -- -D warnings`
  - `cargo nextest run --cargo-profile fast-test`
  - `cargo test --doc`

## 手工验证（部署后）

- [ ] 批量：有域名 → 选 H2 → 生成 H2；选 H3 → notice → 生成 H3
- [ ] 一键：有域名 → 选 H2/H3 → 对应节点
- [ ] 生成后结果报告保留；链接 60 秒后删除
