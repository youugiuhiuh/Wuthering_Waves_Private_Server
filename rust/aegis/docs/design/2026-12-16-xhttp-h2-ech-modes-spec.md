# XHTTP TLS H2 ECH（灰云 Xray / 橙云 CF）设计文档

日期：2026-12-16
状态：已批准（决策：批量备份一级三按钮；橙云使用 `cloudflare-ech.com+https://dns.alidns.com/dns-query` 且生成前探测 HTTPS 记录 `ech=`，无则不加并提示；H2 默认 `minVersion` 改 1.3）

## 背景

- Xray-core 原生支持 ECH（`transport/internet/tls/ech.go`）：入站 `tlsSettings.echServerKeys`，出站 `tlsSettings.echConfigList`。`xray tls ech --serverName <public_name>` 生成 `ECHConfigList` 与 `ECH server keys`（默认 public_name `cloudflare-ech.com`）。
- 灰云（DNS only / 直连）：客户端 TLS 到源站 Xray，ECH 由 Xray 自己做——服务端配 `echServerKeys`，客户端 `echConfigList` = base64 `ECHConfigList`。
- 橙云（Cloudflare Proxied）：TLS 终止在 CF 边缘，源站 `echServerKeys` 不参与握手；CF 在其 HTTPS(type 65) 记录发布 `ech=`；客户端 `echConfigList` 用 DNS URL 形式（Xray 查 serverName 的 HTTPS 记录，跟随 CF 轮换）。
- 分享链接参数 `ech=<urlencoded echConfigList>`（v2rayN / v2rayNG `BaseFmt.cs` 解析）。
- 现状：XHTTP TLS H2 无 ECH；H2 `minVersion = 1.2`；H3（QUIC）Xray 不支持 ECH。

## 目标 / 非目标

目标：
1. XHTTP TLS H2 支持两种 ECH：灰云（Xray 自建 ECH）与橙云（CF ECH）。
2. 批量备份 XHTTP TLS 的传输选择改为一级三按钮：`H2 灰云 (ECH)`、`H2 橙云 (ECH)`、`H3 (QUIC)`。
3. 一键部署 XHTTP TLS（固定 Dual = H2+H3，灰云）→ H2 走灰云 ECH。
4. H2 默认 `minVersion` 从 `1.2` 改为 `1.3`（ECH 需 TLS 1.3）。
5. 橙云 ECH 生成前探测域名 HTTPS 记录是否含 `ech=`；有才加 `ech=`，无则不加并提示用户。
6. 三语文案（zh/en/ja）同步。

非目标：
- H3/QUIC 不启用 ECH。
- 不改 Reality / KCP / XDrive / Hysteria2。
- 不改 ACME/域名输入主流程（只新增来源）。
- 不自动探测域名灰/橙状态（由用户显式选菜单决定）。
- 不改 VLESS encryption、padding。

## 设计

### 1. ALPN minVersion

`XhttpAlpn::min_version`：`H2 => "1.3"`，`H3 => "1.3"`。

### 2. ECH 模式

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XhttpEchMode { None, Grey, Orange }
```

常量（config.rs）：
- `ECH_PUBLIC_NAME = "cloudflare-ech.com"`（传给 `xray tls ech --serverName`）。
- `ORANGE_ECH_DNS_URL = "cloudflare-ech.com+https://dns.alidns.com/dns-query"`。

`ConfigManager::generate_ech_keys() -> Result<(String, String)>`（config_list, server_keys）：
- `run_wwps_core_cmd(&["tls","ech","--serverName", ECH_PUBLIC_NAME])`。
- 解析 `ECH config list:` 下一非空行与 `ECH server keys:` 下一非空行；纯函数 `parse_ech_key_output(&str) -> Option<(String, String)>` 单测。

### 3. 构建器

- `build_tls_xhttp_inbound_with_alpn(..., ech_server_keys: Option<&str>)`：`Some` 且 H2 → `tlsSettings.echServerKeys = keys`；H3 忽略。
- `generate_client_link_tls_with_alpn(..., ech_config: Option<&str>)`：仅 `alpn == H2` 且 `Some` → 在 `extra` 之后、`#email` 之前追加 `&ech=<NON_ALPHANUMERIC urlencoded>`；H3 忽略。
- 包装函数（`build_tls_xhttp_inbound` / `generate_client_link_tls` / `build_tls_xhttp_node*`）同步透传。

### 4. 批量生成

`batch_create_xhttp_tls_enhanced(domain, certs, ip_version, alpn, ech_mode: XhttpEchMode)`：
- `alpn == H3`：忽略 ech_mode（H3 无 ECH）。
- `H2 + Grey`：`generate_ech_keys().await?`；每节点入站写 `echServerKeys`、链接写 `ech=<base64 config>`。
- `H2 + Orange`：入站不写 `echServerKeys`；链接 `ech=<ORANGE_ECH_DNS_URL>`（是否真加由调用方探测决定）。
- `H2 + None`：不传。

橙云探测与提示（handlers/xray.rs `run_standalone_xhttp_tls`）：
- `source == Standalone`（橙云 H2）：`domain_https_record_has_ech(&domain).await`；false → 发 `xray.xhttp_orange_ech_skipped` 提示并降级 `XhttpEchMode::None`，true → `XhttpEchMode::Orange`。
- `XhttpH2Grey` → `XhttpEchMode::Grey`；`XhttpH3` → `XhttpEchMode::None`。
- `domain_https_record_has_ech(domain) -> bool`：DoH GET `https://cloudflare-dns.com/dns-query?name={domain}&type=HTTPS`（`accept: application/dns-json`，超时 10s）；解析 `Answer[].data` 是否含 `ech=`；异常按 false。纯函数 `https_answers_have_ech(&Value) -> bool` 单测。
- 一键部署 `run_one_click` TLS 分支传 `XhttpEchMode::Grey`（H3 分支由批量函数忽略）。

### 5. 交互与流程来源

- `DomainFlowSource::XhttpH2Grey`（灰云 H2）；现有 `Standalone` = 橙云 H2；`XhttpH3` = H3。
- 批量备份 `show_tls_alpn_choice` 一级三按钮：
  - `H2 灰云 (ECH)` → `u_xhttp_tls_alpn:<flow>:h2_grey`
  - `H2 橙云 (ECH)` → `u_xhttp_tls_alpn:<flow>:h2`
  - `H3 (QUIC)` → `u_xhttp_tls_alpn:<flow>:h3`
  - 返回
- `h2_grey` → `show_h2_grey_notice`（文本 `xray.xhttp_h2_ech_notice`，继续 → `u_xhttp_h2_grey_begin:<flow>`，返回）→ `start_domain_flow(XhttpH2Grey)`。
- `h2` → `start_domain_flow(Standalone)`（橙云，无 notice）。
- `h3` → 现有 `show_h3_notice`。
- `alpn_for_source`: `XhttpH2Grey => H2`。
- 补齐所有 `DomainFlowSource` 穷举 match：`show_domain_choice` 映射 `"standalone_grey"`、`parse_domain_source`、`dispatch.rs` DomainReady 分流、`message.rs` ACME 来源白名单等。

### 6. i18n（zh/en/ja）

- 改 `xhttp_tls_alpn_h2` → “H2 橙云 (ECH)”。
- 新增 `xhttp_tls_alpn_h2_grey`（“H2 灰云 (ECH)”）。
- 新增 `xhttp_h2_ech_notice`（灰云前置提示，结构同 `xhttp_h3_notice`）。
- 新增 `xhttp_orange_ech_skipped`（橙云 HTTPS 记录缺 `ech=` 的提示）。
- 复用 `xhttp_h3_continue` 作为继续按钮文案（必要时新增通用键）。

## 测试

- config.rs：H2 `minVersion == "1.3"`；灰云入站含 `echServerKeys`；H2 链接 `ech` 解码 = config list；`None` 不含 `ech=`；H3 忽略 ech 参数；padding 回归保持。
- `parse_ech_key_output` 固定 fixture 单测；`https_answers_have_ech` 单测（有/无 ech、异常 JSON）。
- xhttp.rs：批量调用点、builder 调用点更新；灰云链路断言、橙云链路断言。
- handlers：三按钮 data；`h2_grey` 走 notice + continue 后进入 `XhttpH2Grey`；`alpn_for_source`；`parse_domain_source`；一键部署传 Grey；i18n 新键三语存在。
- 验证：`cargo nextest run --cargo-profile fast-test`、`cargo clippy`、`cargo fmt --check`。

## 兼容性与风险

- `minVersion` 升 1.3 会拒绝仅支持 TLS1.2 的客户端。
- 灰云 ECH：链接固定 base64 配置，换密钥后旧链接需重发；无 `ech` 参数的旧链接仍可连（服务端接受非 ECH 握手）。
- 橙云 ECH：依赖 CF 的 HTTPS 记录与客户端可访问 DoH；记录缺 `ech=` 时客户端会硬失败，故探测且降级提示。
- DoH 探测网络异常按“无 ech”降级（安全，但可能漏加 ECH）。
