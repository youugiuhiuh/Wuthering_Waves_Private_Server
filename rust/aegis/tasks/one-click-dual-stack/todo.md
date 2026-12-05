# 一键部署双栈实施计划

Spec: `rust/aegis/docs/design/2026-12-05-one-click-dual-stack.md`

## Task 1 — 入口文案与流程

- [ ] RED：`xhttp_domain_yes:one_click` 先发灰云说明，再发域名输入提示；`standalone` 仍显示 H2/H3。
- [ ] GREEN：`tls_alpn_flow` 只保留 `Standalone`；`handle_domain_yes` 对 `OneClick` 发送 `ops.one_click_grey_cloud_notice`。
- [ ] 兼容：旧 `u_xhttp_tls_alpn:one_click:h3` 仍进 H3-only。

## Task 2 — 双栈创建

- [ ] RED：`OneClickTlsPlan` 映射、`padding_prefers_443(Dual) == false`。
- [ ] GREEN：`run_one_click` 按 H2 → H3 顺序创建，汇总数量补足 20；H2/H3 分别发送结果。
- [ ] GREEN：`dispatch` 把 `OneClick` 映射为 `Dual`，`OneClickH3` 保持 `H3`。

## Task 3 — 文案

- [ ] zh/en/ja 增加灰云说明与双栈进度文案。
- [ ] 检查 i18n 键在三语中都存在。

## Task 4 — 验证

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --lib --all-features -- -D warnings -A deprecated`
- [ ] `cargo nextest run --cargo-profile fast-test`
- [ ] `cargo test --doc`
- [ ] 聚焦测试：one_click、domain_yes、xhttp_h3、alpn。
