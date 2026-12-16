# XHTTP TLS H2 ECH Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** 为 Cloudflare provider 的 XHTTP TLS H2 分享链接启用 ECH，并提示用户橙云会导致同域名 H3 不可用。

**Architecture:** 链接构建器新增可选 `ech_config`，仅在 `alpn == H2` 时追加 URL 编码的 `ech` 参数；`xhttp.rs` 通过纯函数 `xhttp_ech_config(alpn, provider)` 决定是否启用（仅 Cloudflare）；UI 在 H2 选择后插入 ECH/橙云/H3 说明页，并同步三语文案与一键部署/结果警告。服务端配置不变。

**Tech Stack:** Rust 2024, serde_json, percent_encoding, rust-i18n, Xray-core VLESS TLS link。

**Spec:** `rust/aegis/docs/design/2026-12-16-xhttp-h2-ech-spec.md`

## Global Constraints

- ECH 仅用于 `alpn == H2 && provider == Cloudflare`；H3 永不带 `ech`；Route53 H2 不带 ECH。
- ECHConfig 固定为 `cloudflare-ech.com+https://1.1.1.1/dns-query`。
- 服务端 Xray JSON 配置不改动；不改 Reality/XDRIVE/KCP/Hysteria2；不新增开关/依赖。
- 保持现有 padding、VLESS encryption、H2 `packet-up`、H3 `stream-one` 行为。
- 文案 zh/en/ja 三语同步；严格 TDD；单次提交 patch <=200 行。

## Parallel Groups

- 组 A（可并行，文件互不重叠）：Task 1（`config.rs` + `xhttp.rs`）与 Task 2（`handlers/xray.rs` + `resources/i18n/{zh,en,ja}.yml`）。
- 后续：controller 全量质量门、审查、对抗复核。

## Review Focus

- H3 链接被误塞 `ech` 参数（H3 必须保持无 ECH）。
- Route53/无 provider 的 H2 链接被错误带 ECH（会在直连时硬失败）。
- `ech` 值编码后 URL 解码不能还原 `cloudflare-ech.com+https://1.1.1.1/dns-query`。
- H2 选择后跳过提示直接进入域名输入，或返回按钮错回域名选择。
- 三语文案缺失/占位符未渲染，或未明确提示「橙云会导致 H3 不可用」。

---

### Task 1: Core ECH 链接与 Provider gating

**Files:**
- Modify: `rust/aegis/src/core/xray/config.rs`
- Modify: `rust/aegis/src/core/xray/xhttp.rs`

**Interfaces:**
- Produces in `config.rs`:
  ```rust
  pub(crate) const CLOUDFLARE_ECH_CONFIG: &str =
      "cloudflare-ech.com+https://1.1.1.1/dns-query";
  ```
  Final builders (add last param):
  ```rust
  generate_client_link_tls(..., encryption: &str, padding: &XhttpPadding, ech_config: Option<&str>) -> String
  generate_client_link_tls_with_alpn(..., alpn: XhttpAlpn, encryption: &str, padding: &XhttpPadding, ech_config: Option<&str>) -> String
  build_tls_xhttp_node(..., decryption: &str, encryption: &str, ech_config: Option<&str>) -> (Value, String)
  build_tls_xhttp_node_with_alpn(..., alpn: XhttpAlpn, decryption: &str, encryption: &str, ech_config: Option<&str>) -> (Value, String)
  ```
- Produces in `xhttp.rs`:
  ```rust
  pub(crate) fn xhttp_ech_config(
      alpn: XhttpAlpn,
      provider: Option<crate::core::types::DnsProvider>,
  ) -> Option<&'static str>
  ```

- [x] **Step 1: 写失败测试**
  - `config.rs` tests：所有既有 `generate_client_link_tls(_with_alpn)` / `build_tls_xhttp_node(_with_alpn)` 调用补 `None`；新增测试 `tls_xhttp_h2_link_carries_ech_and_h3_does_not`：
    - H2 链接传 `Some(super::CLOUDFLARE_ECH_CONFIG)`，取 `&ech=` 到 `#`/`&` 前，`percent_decode_str(...).decode_utf8()` 后等于 `CLOUDFLARE_ECH_CONFIG`；
    - H2 传 `None` 且 `link.contains("ech=")` 为 false；
    - H3 传 `Some(...)` 且 `link.contains("ech=")` 为 false；
    - H2 node 传 `Some(...)` 的链接含 `ech=`、H3 node 传 `Some(...)` 不含；服务端 config `streamSettings.tlsSettings.alpn` 不受影响。
  - `xhttp.rs` tests 新增 `ech_config_only_for_cloudflare_h2`：H2+Cloudflare = `Some(super::CLOUDFLARE_ECH_CONFIG)`；H2+Route53 = None；H2+None = None；H3+Cloudflare = None。既有 node 测试调用补 `None`。
- [x] **Step 2: RED**：`cargo nextest run -E 'test(tls_xhttp) | test(ech_config)' --cargo-profile fast-test`（应编译失败/断言失败）。
- [x] **Step 3: 实现**
  - `config.rs` 添加 `CLOUDFLARE_ECH_CONFIG`；link 构建器生成 `ech_segment`：仅 `(XhttpAlpn::H2, Some(cfg))` 时 `format!("&ech={}", utf8_percent_encode(cfg, NON_ALPHANUMERIC))`，否则空串；链接格式在 `&mode={}` 后、`&extra={}` 前插入 `{}`。
  - node 构建器透传 `ech_config` 到 link，不传 inbound。
  - `xhttp.rs` 导入 `DnsProvider` 与常量，实现 `xhttp_ech_config`；`batch_create_xhttp_tls_enhanced` 在 provider 与端口校验之后 `let ech_config = xhttp_ech_config(alpn, provider);` 并传给节点构建器。
- [x] **Step 4: GREEN**：同上聚焦命令 + `cargo fmt --check` + `cargo clippy --lib --all-features -- -D warnings`。
- [x] **Step 5: Commit**：`feat(xray): add ECH to Cloudflare-backed XHTTP TLS H2 links`（<=200 行）。

---

### Task 2: H2 ECH 用户提示与三语文案

**Files:**
- Modify: `rust/aegis/src/shared/handlers/xray.rs`
- Modify: `rust/aegis/src/resources/i18n/zh.yml`
- Modify: `rust/aegis/src/resources/i18n/en.yml`
- Modify: `rust/aegis/src/resources/i18n/ja.yml`

**Interfaces:**
- Produces:
  ```rust
  async fn show_h2_notice(event: &CallbackEvent, flow: &str) -> HandlerResult;
  async fn handle_xhttp_h2_begin(event: &CallbackEvent, state: &AppState, data: &str) -> HandlerResult;
  ```
- Callback data: 选择 `u_xhttp_tls_alpn:<flow>:h2` → 说明页；继续 `u_xhttp_h2_begin:<flow>` → `domain_source_for_flow` + `start_domain_flow`；返回 `u_xhttp_tls_alpn:<flow>:menu`。

- [x] **Step 1: 写失败测试**（`handlers/xray.rs` tests）
  - 改 `xhttp_h3_alpn_h2_starts_source_and_prompts` 为 H2 说明页断言：`run_alpn("u_xhttp_tls_alpn:{flow}:h2")` 后最后发送文本等于 `t!("xray.xhttp_h2_ech_notice")`，`domain_input_snapshot("42")` 为 None，按钮为 `["u_xhttp_h2_begin:{flow}", "u_xhttp_tls_alpn:{flow}:menu"]`；文本含 `"ECH"`、`"H3"`。
  - 新增 `xhttp_h2_begin_starts_flow_source_and_prompts`：对 `("standalone", Standalone)` / `("one_click", OneClick)` 调用 `handle_xhttp_h2_begin`，断言 snapshot `(source, AwaitDomain)` 且最后发送 `domain.input_prompt`。
  - 改 `xhttp_h3_alpn_back_navigation_targets` 或新增用例覆盖 H2 说明页返回 `u_xhttp_tls_alpn:<flow>:menu` → 标题 `xhttp_tls_alpn_title`，以及选择页按钮含 `u_xhttp_tls_alpn:<flow>:h2`。
  - 新增 `xhttp_h2_ech_i18n_copies_mention_ech_orange_cloud_and_h3`：三语读取 yml，`xhttp_h2_ech_notice` 与 `xhttp_h2_continue` 非空；notice 含 `ECH`、`H3`、`Cloudflare`，且分别含 `橙云` / `orange cloud` / `オレンジクラウド`；`ops.one_click_grey_cloud_notice`、`xray.tls_batch_done`、`ops.deploy_created_xhttp_tls` 均含 `ECH` 与 `H3`；无未渲染 `%{`。
  - 更新 `xhttp_h3_i18n_keys_exist_and_render_in_all_locales` 的 key 列表加入 `xhttp_h2_ech_notice`、`xhttp_h2_continue`。
  - 增强 `domain_yes_one_click_sends_grey_cloud_notice_then_prompts`：断言 notice 含 `ECH` 与 `H3`。
- [x] **Step 2: RED**：`cargo nextest run -E 'test(xhttp_h2) | test(xhttp_h3) | test(domain_yes_one_click)' --cargo-profile fast-test`。
- [x] **Step 3: 实现**
  - `xray.rs`：新增 `show_h2_notice`（按钮文案 `t!("xray.xhttp_h2_continue")`、`menu.back`，文本 `t!("xray.xhttp_h2_ech_notice")`）；`handle_tls_alpn_choice` `"h2"` 改为 `show_h2_notice(event, flow).await`；新增 `handle_xhttp_h2_begin`（strip `u_xhttp_h2_begin:` → `domain_source_for_flow` → `start_domain_flow`）；`handle` 增加 `u_xhttp_h2_begin:` 分发。
  - 三语 yml：新增 `xray.xhttp_h2_ech_notice`（含 ECH、Cloudflare、H2、橙云/Proxied、橙云导致 H3 不可用、客户端要求）与 `xray.xhttp_h2_continue`；更新 `ops.one_click_grey_cloud_notice`（H2 ECH 需橙云、橙云使 H3 不可用；灰云保留 H3 则 H2 ECH 不可用）；更新 `xray.tls_batch_done` 与 `ops.deploy_created_xhttp_tls` 加同样的 H2 ECH/橙云/ H3 不可用警告。
- [x] **Step 4: GREEN**：同上聚焦命令 + `cargo fmt --check` + `cargo clippy --lib --all-features -- -D warnings`。
- [x] **Step 5: Commit**：`feat(aegis): warn H2 ECH requires orange cloud and breaks H3`（<=200 行）。

## Verification Gate

工作目录 `rust/aegis`：

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo nextest run --cargo-profile fast-test
cargo test --doc
```
