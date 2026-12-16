# XHTTP TLS H2 启用 ECH 设计文档

日期：2026-12-16
状态：范围已确认（A：仅 Cloudflare provider 的 H2 启用 ECH；H3 不启用）

## 背景

Cloudflare 免费 zone 默认启用 ECH（Encrypted Client Hello），可通过 DNS HTTPS RR / DoH 动态获取 `cloudflare-ech.com` 的公共 ECHConfig；Xray-core 客户端 `tlsSettings.echConfigList` 支持 `cloudflare-ech.com+https://1.1.1.1/dns-query` 形式动态查询，并按 TTL 跟随 Cloudflare 密钥轮换。分享链接参数为 `ech=<urlencoded echConfigList>`（v2rayN/v2rayNG 支持解析）。

CH/TLS 层 ECH 需要 Cloudflare 橙云（Proxied）终止 TLS；但 Cloudflare 不支持 HTTP/3 回源，因此同一域名启用橙云后 H3 节点不可用。H3 路径本身要求灰云（DNS only）直连。

## 目标 / 非目标

目标：
1. 为 XHTTP+TLS H2 客户端分享链接追加 `ech` 参数，值使用 Cloudflare 公共动态 ECHConfig：
   `cloudflare-ech.com+https://1.1.1.1/dns-query`。
2. 仅当 DNS provider 为 Cloudflare 且 ALPN 为 H2 时启用 ECH（Route53 H2 不带 ECH，避免拿不到 CF ECHConfig 直接断连）；H3 永不带 ECH。
3. 用户提示：
   - 批量备份选择 H2 后新增前置说明页：H2 将启用 ECH，域名必须开启 Cloudflare 橙云；橙云下同一域名的 H3 不可用。提供「继续配置」进入域名输入与「返回」回 H2/H3 选择。
   - 更新一键部署双栈说明（`ops.one_click_grey_cloud_notice`）：说明 H2 ECH 需要橙云，而橙云会使 H3 不可用；灰云保留 H3 则 H2 ECH 无法工作，两者不可同时满足。
   - 更新 H2 结果文案（`xray.tls_batch_done`、`ops.deploy_created_xhttp_tls`）：提醒确认橙云及 H3 不可用。
   - 三语（zh/en/ja）文案同步。

非目标：
- 不改服务端 Xray 配置（ECH 是客户端 TLS 参数）。
- 不改 H3 链路生成，不给 H3 加 ECH。
- 不移除/重构一键部署固定双栈逻辑，不改 DNS provider 流程。
- 不新增 UI 开关。
- 不修改其他协议。

## 设计

### 1. 链接生成

`core/xray/config.rs`：

```rust
pub(crate) const CLOUDFLARE_ECH_CONFIG: &str =
    "cloudflare-ech.com+https://1.1.1.1/dns-query";
```

- `generate_client_link_tls_with_alpn` / `generate_client_link_tls` 增加 `ech_config: Option<&str>` 参数。
- 仅当 `alpn == XhttpAlpn::H2` 且 `ech_config == Some(cfg)` 时，在 `mode` 之后、`extra` 之前追加 `&ech=<NON_ALPHANUMERIC urlencoded cfg>`；H3 即使传入 `Some` 也忽略。
- `build_tls_xhttp_node_with_alpn` / `build_tls_xhttp_node` 增加 `ech_config: Option<&str>` 参数并只传给 link 构建器；服务端配置不变。

`core/xray/xhttp.rs`：

```rust
pub(crate) fn xhttp_ech_config(
    alpn: XhttpAlpn,
    provider: Option<DnsProvider>,
) -> Option<&'static str> {
    (alpn == XhttpAlpn::H2 && provider == Some(DnsProvider::Cloudflare))
        .then_some(CLOUDFLARE_ECH_CONFIG)
}
```

- `batch_create_xhttp_tls_enhanced` 计算 `ech_config = xhttp_ech_config(alpn, provider)` 并传给 `build_tls_xhttp_node_with_alpn`。

### 2. UI 流程（`shared/handlers/xray.rs`）

- `handle_tls_alpn_choice` 的 `"h2"` 分支改为 `show_h2_notice(event, flow).await`。
- 新增 `show_h2_notice`（结构同 `show_h3_notice`）：
  - 文本：`t!("xray.xhttp_h2_ech_notice")`
  - 按钮：`t!("xray.xhttp_h2_continue")` → `u_xhttp_h2_begin:{flow}`；`t!("menu.back")` → `u_xhttp_tls_alpn:{flow}:menu`
- 新增 `handle_xhttp_h2_begin`：解析 `u_xhttp_h2_begin:<flow>`，用 `domain_source_for_flow` 得到 `Standalone` / `OneClick`，调用 `start_domain_flow`。
- `handle` dispatch 增加 `u_xhttp_h2_begin:` 分支。

### 3. 文案（zh/en/ja）

新增：
- `xray.xhttp_h2_ech_notice`：说明 H2 启用 ECH，需要 Cloudflare 橙云（Proxied），橙云下 Cloudflare 不支持 HTTP/3 回源导致 H3 不可用，客户端需支持 ECH。
- `xray.xhttp_h2_continue`：继续配置。

更新：
- `ops.one_click_grey_cloud_notice`：说明 H2 ECH 需要橙云、橙云使 H3 不可用；灰云保留 H3 则 H2 ECH 无法工作，二者不可兼得。
- `xray.tls_batch_done`：H2 结果提醒确认橙云，橙云下 H3 不可用。
- `ops.deploy_created_xhttp_tls`：一键部署 H2 结果同上提醒。

## 测试

- config 单元测试：
  - H2 + `Some(CLOUDFLARE_ECH_CONFIG)` 链接含正确 URL 编码 `ech`，解码等于常量；
  - H2 + `None` 不含 `ech=`；
  - H3 + `Some(...)` 不含 `ech=`；
  - node 构建器 H2/ H3 的 ECH 传递正确；既有 padding/encryption 断言保持。
- xhttp 单元测试：`xhttp_ech_config` 四种组合（H2+CF = Some；H2+Route53/None = None；H3+CF = None）。
- handlers 测试：
  - 点击 H2 显示 H2 ECH 前置说明（含 ECH/H3/橙云提示）与按钮 `u_xhttp_h2_begin:{flow}` / 返回按钮，不进入域名输入；
  - `handle_xhttp_h2_begin` 对 `standalone`/`one_click` 启动正确 `DomainFlowSource` 并发送域名输入提示；
  - 返回导航：H2 说明页返回回 H2/H3 选择；一键部署灰云说明仍先于域名输入；
  - 三语新 key 存在且文案包含 ECH/H3/Cloudflare 必要提示，无未渲染占位/原始 key；现有 H3 测试保持。
- 全套质量门：`cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo nextest run --cargo-profile fast-test`、`cargo test --doc`。

## 风险与提示

- ECH 依赖客户端通过 `https://1.1.1.1/dns-query` 查询 `cloudflare-ech.com` 的 HTTPS RR；若 1.1.1.1 被阻断或 ECHConfig 获取失败，Xray 会直接失败不回退。
- 橙云与否由用户 DNS 控制；代码只按 Cloudflare provider + H2 添加 ECH，无法探测域名当前是否橙云，因此 UI 必须明确告警。
- 旧客户端不支持 `ech` 参数/ECH 时可能连接失败，需要新版 Xray-core/v2rayN/v2rayNG。
- 橙云下 H3 不可用；灰云下 H2 ECH 不可用，二者在同一域名上不可兼得。
