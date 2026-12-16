# TODO: XHTTP TLS H2 ECH（灰云 Xray / 橙云 CF 双模式）

Source spec: `rust/aegis/docs/design/2026-12-16-xhttp-h2-ech-modes-spec.md`
Plan: `tasks/xhttp-h2-ech/plan.md`
Branch: `feat/xhttp-h2-ech-modes`

## Phase 0 — 基线

- [x] B0 基线测试干净：2265d5e → 1591 passed, 1 skipped（`cargo nextest run --cargo-profile fast-test`）

## Phase 1 — Core（TDD）

- [x] T1 测试先行（RED）：`parse_ech_key_output`、`https_answers_have_ech`、H2 minVersion 1.3、灰云 inbound echServerKeys、H2 链接 ech 编解码、None/H3 不含 ech
- [x] T2 实现：`XhttpEchMode`/常量/`generate_ech_keys`/minVersion/builder 参数/link ech/`batch_create_xhttp_tls_enhanced(..., ech_mode)`
- [x] T3 校验：`cargo nextest run -E 'test(tls_xhttp) | test(xhttp) | test(ech)' --cargo-profile fast-test`（50 passed）

## Phase 2 — Handlers

- [x] T4 测试先行（RED）：三按钮、h2_grey notice + begin、来源映射、i18n 三语
- [x] T5 实现：`DomainFlowSource::XhttpH2Grey`、菜单/notice/来源、`run_standalone_xhttp_tls` ech 模式 + 橙云探测提示、`run_one_click` 传 Grey、`domain_https_record_has_ech`
- [x] T6 校验：`cargo nextest run -E 'test(xhttp) | test(alpn) | test(domain) | test(one_click)' --cargo-profile fast-test`（111 passed）

## Phase 3 — 全量

- [x] T7 `cargo fmt --check`
- [x] T8 `cargo clippy --all-targets -- -D warnings`
- [x] T9 `cargo nextest run --cargo-profile fast-test`（全量：1607 passed, 1 skipped）
