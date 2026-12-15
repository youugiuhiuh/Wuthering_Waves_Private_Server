# XHTTP+TLS Padding + VLESS Encryption Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** XHTTP+TLS（H2/H3）每节点随机化 XHTTP padding 混淆参数并启用 VLESS encryption（不含 ECH）。

**Architecture:** 新增 `XhttpPadding` 值对象负责随机生成与 JSON 字段输出；TLS XHTTP inbound 构建器写服务端 `xhttpSettings` 顶层，link 生成器写 `extra` query JSON；`build_tls_xhttp_node_with_alpn` 每节点生成一次 padding 保证双端一致；`batch_create_xhttp_tls_enhanced` 调用既有 `generate_vless_encryption_keys()` 生成密钥并传入服务端/链接。

**Tech Stack:** Rust 2024, serde_json, percent_encoding, rand, Xray-core XHTTP config JSON。

**Spec:** `rust/aegis/docs/design/2026-12-15-xhttp-tls-padding-vless-enc-spec.md`

## Global Constraints

- 仅改 XHTTP+TLS H2/H3；不改 Reality/XDRIVE/KCP；不加 ECH；不加 UI/开关。
- 固定 `xPaddingObfsMode: true`、`xPaddingMethod: "tokenish"`、`xPaddingPlacement: "header"`；不写 `xPaddingBytes`。
- 服务端与客户端链接的 padding 随机值必须完全一致。
- VLESS encryption 复用 `generate_vless_encryption_keys()`（与 KCP 一致），服务端 `decryption` / 链接 `encryption` 配对。
- 严格 TDD：先写失败测试，再实现，再跑聚焦测试；单次提交 patch 不超过 200 行。
- 每个任务完成后运行：`cargo fmt --check && cargo clippy --lib --all-features -- -D warnings`（工作目录 `rust/aegis`）。

## Review Focus

- 非法 HTTP header token / 非合法参数字符的随机 header/key（必须只含安全字符且可被 Xray/HTTP 接受）。
- 服务端 `xhttpSettings` 与链接 `extra` 解码后的 5 个字段不一致（会导致客户端连不上）。
- H3 原有断言回归：`alpn=h3`、`mode=stream-one`、tag/email、QUIC 配置不被破坏。
- 链接仍错误保留 `encryption=none`，或 `decryption` 未落到服务端 settings。
- 随机生成退化为固定值（跨节点/多次调用需要不同）。

---

### Task 1: XhttpPadding 值对象

**Files:**
- Modify: `rust/aegis/src/core/xray/config.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub(crate) struct XhttpPadding {
      pub header: String,
      pub key: String,
  }
  impl XhttpPadding {
      pub(crate) fn random() -> Self;
      pub(crate) fn to_json(&self) -> Value;
  }
  ```

- [x] **Step 1: 写失败测试**（加到 `config.rs` 的 `#[cfg(test)] mod tests`）

```rust
#[test]
fn xhttp_padding_random_values_are_valid_and_vary() {
    use std::collections::HashSet;
    let mut headers = HashSet::new();
    let mut keys = HashSet::new();
    for _ in 0..32 {
        let p = super::XhttpPadding::random();
        assert!(p.header.starts_with("X-"), "header: {}", p.header);
        assert!(p.header.len() <= 64);
        assert!(p.header.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert!(p.key.starts_with('_'), "key: {}", p.key);
        assert!(p.key.len() <= 32);
        assert!(p.key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
        headers.insert(p.header);
        keys.insert(p.key);
    }
    assert!(headers.len() > 1, "header should be randomized");
    assert!(keys.len() > 1, "key should be randomized");
}

#[test]
fn xhttp_padding_to_json_contains_expected_fields() {
    let p = super::XhttpPadding { header: "X-Test-Header".into(), key: "_test".into() };
    assert_eq!(p.to_json(), json!({
        "xPaddingObfsMode": true,
        "xPaddingMethod": "tokenish",
        "xPaddingPlacement": "header",
        "xPaddingHeader": "X-Test-Header",
        "xPaddingKey": "_test",
    }));
}
```

- [x] **Step 2: 运行测试确认失败**：`cargo nextest run -E 'test(xhttp_padding)' --cargo-profile fast-test`（应因 `XhttpPadding` 未定义而编译失败）。
- [x] **Step 3: 实现 `XhttpPadding`**：`random()` 用 `rand::rng()` 从拟真词表组合生成 `X-{Noun}-{Suffix}`（约 50% 概率追加 `-{00..100两位}`）与 `_{word}{00..100两位}`；`header` 仅 ASCII 字母数字连字符，`key` 仅 `_`/小写字母/数字；`to_json()` 返回上述 5 字段对象。
- [x] **Step 4: 运行测试确认绿**：`cargo nextest run -E 'test(xhttp_padding)' --cargo-profile fast-test`。
- [x] **Step 5: 格式化检查并提交**：`cargo fmt --check`，提交 `feat(xray): add randomized XhttpPadding helper`。

---

### Task 2: Padding 接入 XHTTP+TLS 构建器与链接

**Files:**
- Modify: `rust/aegis/src/core/xray/config.rs`

**Interfaces:**
- Consumes: `XhttpPadding` from Task 1.
- Produces（本任务阶段签名）:
  ```rust
  build_tls_xhttp_inbound_with_alpn(..., alpn: XhttpAlpn, padding: &XhttpPadding) -> Value
  build_tls_xhttp_inbound(..., padding: &XhttpPadding) -> Value
  generate_client_link_tls_with_alpn(..., alpn: XhttpAlpn, padding: &XhttpPadding) -> String
  generate_client_link_tls(..., padding: &XhttpPadding) -> String
  build_tls_xhttp_node_with_alpn(...same args as now...) -> (Value, String) // 内部 XhttpPadding::random()
  build_tls_xhttp_node(...same args as now...) -> (Value, String)
  ```

- [x] **Step 1: 写失败测试**：更新 `config.rs` tests 中所有 TLS XHTTP 调用点传入 `test_padding()`（`const fn?` 用函数 `fn test_padding() -> super::XhttpPadding { super::XhttpPadding { header: "X-Test-Header".into(), key: "_test".into() } }`）；新增测试 `tls_xhttp_node_server_and_link_share_padding`（对 H2/H3 循环）：调用 `build_tls_xhttp_node_with_alpn`，提取链接 `&extra=` 后到 `#`/下一个 `&` 前的值，percent-decode + `serde_json::from_str`；断言 `config["streamSettings"]["xhttpSettings"]` 的 5 个字段值与 extra JSON 完全相等，且 `xPaddingHeader` 以 `X-` 开头、`xPaddingKey` 以 `_` 开头；更新 `xhttp_tls_link_matches_716_and_excludes_reality_parameters` 断言 `link.starts_with("vless://uuid@example.com:2053?encryption=none&security=tls&sni=example%2Ecom&fp=chrome&alpn=h2&type=xhttp&host=example%2Ecom&path=%2Fxhttp%5Fa%20b&mode=packet-up&extra=")`、`link.ends_with("#mail%20tag")`、extra JSON 等于 `test_padding().to_json()`；旧字段断言保留。
- [x] **Step 2: 运行确认失败**：`cargo nextest run -E 'test(tls_xhttp)' --cargo-profile fast-test`。
- [x] **Step 3: 实现**：
  - `build_tls_xhttp_inbound_with_alpn` 创建 `stream_settings` 后把 `padding.to_json()` 的 object 合并进 `stream_settings["xhttpSettings"]` 对象。
  - `generate_client_link_tls_with_alpn` 追加 `&extra=<urlencode(serde_json::to_string(&padding.to_json()))>`（用 `utf8_percent_encode(..., NON_ALPHANUMERIC)`）。
  - `build_tls_xhttp_node_with_alpn` 调 `let padding = XhttpPadding::random();` 并传给 inbound/link；无 `_with_alpn` 包装透传 padding（node 包装不新增参数，内部仍随机）。
- [x] **Step 4: 运行聚焦测试绿**：`cargo nextest run -E 'test(tls_xhttp)' --cargo-profile fast-test`。
- [x] **Step 5: 质量检查与提交**：`cargo fmt --check && cargo clippy --lib --all-features -- -D warnings`；提交 `feat(xray): wire randomized xpadding into XHTTP TLS configs`

---

### Task 3: VLESS Encryption 接入 TLS XHTTP

**Files:**
- Modify: `rust/aegis/src/core/xray/config.rs`
- Modify: `rust/aegis/src/core/xray/xhttp.rs`

**Interfaces:**
- Consumes: `generate_vless_encryption_keys() -> Result<(String, String)>` 既有函数。
- Produces（最终签名）:
  ```rust
  build_tls_xhttp_inbound_with_alpn(..., alpn: XhttpAlpn, decryption: &str, padding: &XhttpPadding) -> Value
  build_tls_xhttp_inbound(..., decryption: &str, padding: &XhttpPadding) -> Value
  generate_client_link_tls_with_alpn(..., alpn: XhttpAlpn, encryption: &str, padding: &XhttpPadding) -> String
  generate_client_link_tls(..., encryption: &str, padding: &XhttpPadding) -> String
  build_tls_xhttp_node_with_alpn(..., alpn: XhttpAlpn, decryption: &str, encryption: &str) -> (Value, String)
  build_tls_xhttp_node(..., decryption: &str, encryption: &str) -> (Value, String)
  ```

- [x] **Step 1: 写失败测试**：在 `config.rs` tests 定义 `const TEST_DECRYPTION: &str = "testdecryptionkey"; const TEST_ENCRYPTION: &str = "testencryptionkey";`，更新调用点传这两个常量并断言 `config["settings"]["decryption"] == TEST_DECRYPTION`、`link.contains("encryption=testencryptionkey")`、`!link.contains("encryption=none")`；在 `xhttp.rs` tests 定义同样常量并更新 `build_tls_xhttp_node` 调用；新增断言上述 encryption 字符串出现。
- [x] **Step 2: 运行确认失败**：`cargo nextest run -E 'test(tls_xhttp) | test(tls_node) | test(cloudflare_cdn_ports)' --cargo-profile fast-test`。
- [x] **Step 3: 实现**：
  - `build_tls_xhttp_inbound_with_alpn` 的 `"decryption": "none"` 改为 `decryption`。
  - `generate_client_link_tls_with_alpn` 的 `encryption=none` 改为 `encryption={encoded_encryption}`（`utf8_percent_encode(encryption, NON_ALPHANUMERIC)`）。
  - `build_tls_xhttp_node_with_alpn` 新增 `decryption`/`encryption` 参数并传给 inbound/link；无 `_with_alpn` 包装透传。
  - `xhttp.rs::batch_create_xhttp_tls_enhanced` 在 port 循环前调用 `let (decryption, encryption) = ConfigManager::generate_vless_encryption_keys().await?;`，节点调用传 `&decryption, &encryption`。
- [x] **Step 4: 运行聚焦测试绿**：`cargo nextest run -E 'test(tls_xhttp) | test(tls_node) | test(cloudflare_cdn_ports)' --cargo-profile fast-test`。
- [x] **Step 5: 质量检查与提交**：`cargo fmt --check && cargo clippy --lib --all-features -- -D warnings`；提交 `feat(xray): enable VLESS encryption for XHTTP TLS links`

---

## Verification Gate

工作目录 `rust/aegis`：

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo nextest run --cargo-profile fast-test
cargo test --doc
```
