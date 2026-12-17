# Implementation Plan: XHTTP TLS H2 ECH（灰云 Xray / 橙云 CF 双模式）

Source spec: `rust/aegis/docs/design/2026-12-16-xhttp-h2-ech-modes-spec.md`
Branch: `feat/xhttp-h2-ech-modes`（基于 `main` 2265d5e）

## Overview

H2 默认 minVersion 升 1.3；支持灰云（Xray `echServerKeys` + 链接 base64 `ech=`）与橙云（链接 `ech=https://1.1.1.1/dns-query`，生成前 DoH 探测 HTTPS 记录 `ech=`）；批量备份菜单改一级三按钮；一键部署 Dual 走灰云 ECH；H3 不变。

## Task 1: core xray（config.rs / xhttp.rs）

- `XhttpEchMode { None, Grey, Orange }`，常量 `ECH_PUBLIC_NAME`、`ORANGE_ECH_DNS_URL`
- `XhttpAlpn::min_version()` H2 → `"1.3"`
- `generate_ech_keys()` + `parse_ech_key_output()`（单测）
- builder 加 `ech_server_keys: Option<&str>` / `ech_config: Option<&str>`；H2 链接 `&ech=` 追加
- `batch_create_xhttp_tls_enhanced(..., ech_mode)`：Grey 生成密钥；Orange 用 DNS URL；H3 忽略
- 更新所有调用点与测试；新增断言：H2 minVersion 1.3、echServerKeys、ech 解码等于 config list、None 不含 ech、H3 忽略

Verify: `cargo nextest run -E 'test(tls_xhttp) | test(xhttp)| test(ech)' --cargo-profile fast-test` + `cargo check --lib`

## Task 2: handlers 流程与 UI（xray.rs / dispatch.rs / message.rs / types.rs / i18n）

- `DomainFlowSource::XhttpH2Grey`；补齐所有穷举 match
- 一级三按钮 `show_tls_alpn_choice`；`h2_grey` notice（`xhttp.xhttp_h2_ech_notice`）+ `u_xhttp_h2_grey_begin`
- `run_standalone_xhttp_tls` 按来源映射 ech 模式；橙云 `domain_https_record_has_ech` 探测（纯解析单测），缺失提示 `xray.xhttp_orange_ech_skipped`
- `run_one_click` TLS 传 `XhttpEchMode::Grey`
- i18n zh/en/ja 新键/改键
- handlers 测试更新与新增

Verify: `cargo nextest run --cargo-profile fast-test` + clippy + fmt

## Task 3: 全量验证

- `cargo fmt --check`、`cargo clippy --all-targets`、`cargo nextest run --cargo-profile fast-test`
