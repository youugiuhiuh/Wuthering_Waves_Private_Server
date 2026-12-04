> 已被 2026-12-04-xhttp-tls-h3-alpn-choice-delta.md 取代（H3 独立入口改为有域名流程内 H2/H3 选择）。

# SPEC: XHTTP TLS H3（QUIC 原生节点）

- 日期：2026-12-04
- 状态：Draft
- 范围：`rust/aegis`
- 前置：现有 XHTTP TLS H2 流程（`batch_create_xhttp_tls_enhanced`）保持兼容

---

## 1. 目标与背景

aegis 目前只生成 XHTTP TLS H2：

```json
"tlsSettings": { "alpn": ["h2", "http/1.1"] }
```

客户端链接固定 `alpn=h2`。H3（HTTP/3 over QUIC）缺失。

本规范新增一个**独立可选节点类型**「XHTTP TLS H3」，与 H2 并存：

- 服务端由 Xray 原生终止 QUIC，不引入 nginx/Caddy。
- 服务端 `alpn` 恰好为 `["h3"]`，Xray 据此走 `quic-go` 监听 UDP（`splithttp/hub.go:466`）。
- 客户端链接 `alpn=h3`。
- 域名必须灰云（DNS only）直连源站。

上游参考：

- 官方示例：https://github.com/XTLS/Xray-examples/tree/main/VLESS-XHTTP3-Nginx
- XHTTP 文档：https://github.com/XTLS/Xray-core/discussions/4113
- H3 流上限：https://github.com/XTLS/Xray-core/issues/7397
- 旧版只认 `h3-29`：https://github.com/XTLS/Xray-core/issues/4652

---

## 2. 非目标

- 不生成 nginx/Caddy 配置，不管理反代。
- 不支持橙云（Cloudflare proxied）下的 H3 节点：Cloudflare 官方不支持 HTTP/3 回源，边缘到源站固定 h2/http1.1。
- 不做 Cloudflare DNS 记录的「橙云/灰云」API 校验；v1 只用文案提示。
- 不做上下行分离（`downloadSettings`）。
- 不改 sing-box 侧。
- 不新增 `Proto` 变体：H3 仍归入 `Proto::XHTTP` / `batch_xhttp_*_inbounds.json`，用 tag/email 后缀区分。

---

## 3. 已确认决策

| 决策 | 选择 |
|---|---|
| 入口 | 批量菜单新增独立按钮「XHTTP TLS H3 (QUIC)」 |
| 域名流程 | 复用 `DomainInputState` + ACME（DNS-01），新增 `DomainFlowSource::XhttpH3` |
| 传输 | Xray 原生 QUIC，`alpn: ["h3"]` |
| 端口 | 优先 443/UDP；被占用则随机高位 UDP |
| 模式 | `stream-one`（H3、无上下行分离时的官方推荐） |
| H3 流上限 | `finalmask.quicParams.maxIncomingStreams: 4096` |
| TLS 版本 | H3 分支 `minVersion: "1.3"` |
| 防火墙 | 生成时经 `FirewallManager` 显式放行 UDP；回收沿用现有端口级清理 |
| 配置归属 | `Proto::XHTTP`，tag `XHTTP-H3-<short>-<i>`，email `<short>-vless_xhttp_h3` |

### 假设（如需修改请在批准前指出）

1. `stream-one` + `maxIncomingStreams=4096`；`packet-up` / 上下行分离列为后续可选项。
2. 灰云校验只做文案，不调用 Cloudflare API。
3. 三语（zh/en/ja）同步新增文案。
4. 不增加核心版本硬门槛：`install_wwps_core` 拉取 XTLS/Xray-core 最新 release。

### 3.1 选型依据（已核对官方与他人配置）

| 来源 | 结论 | 对本 spec 的影响 |
|---|---|---|
| Xray 官方 discussion #4118 模式表 | TLS + `h3`、**无**上下行分离 → `stream-one`；有 `downloadSettings` → `packet-up` | 采用 `stream-one` |
| 官方 `VLESS-XHTTP3-Nginx/client.jsonc` | 客户端 `mode: "stream-one"` + XMUX 默认值 | 服务端/链接均 `stream-one` |
| Xray discussion #4113 | `alpn` 只写 `h3` 时服务端才用 quic-go 监听 UDP；官方不建议 Xray H3 裸奔，推荐 Nginx/Caddy 降指纹 | 功能采用原生 H3，指纹风险已在第 9 节记录 |
| Xray issue #7397 | 默认 `MaxIncomingStreams=100`；`stream-one` 下已有会话不断，仅新会话等待；`packet-up` 会全部卡住 | `maxIncomingStreams=4096` 兜底 |
| Xray issue #4652 | 旧核心只认 `h3-29`，新核心支持 RFC 9114 `h3` | 安装器取最新 release，不做版本硬门槛 |

> 结论：H3 节点用 `stream-one`；如果以后要支持上下行分离或更老的中转，再提供 `packet-up` 变体。

---

## 4. 用户文案（本次必须落地）

用户明确要求「在文案进行说明」。新增以下 i18n key，zh/en/ja 必须一致。

### 4.1 菜单与前置说明

`xray.batch_xhttp_h3`：

| 语言 | 文案 |
|---|---|
| zh | `⚡ XHTTP TLS H3 (QUIC)` |
| en | `⚡ XHTTP TLS H3 (QUIC)` |
| ja | `⚡ XHTTP TLS H3 (QUIC)` |

`xray.xhttp_h3_notice`（`%{0}` = 默认端口 443；443 被占用时生成器会回退到高位 UDP 端口，文案必须提示以链接为准）：

| 语言 | 文案 |
|---|---|
| zh | `⚡ <b>XHTTP TLS H3 (QUIC)</b>\n\n生成前请确认：\n• 域名必须是<b>灰云 / DNS only</b>，直接解析到本机；橙云下 Cloudflare 不支持 HTTP/3 回源，H3 节点会不可用。\n• 服务端优先监听 <b>UDP %{0}</b>；若被占用会自动回退到高位 UDP 端口，实际端口以生成的链接为准。请确保防火墙/安全组放行对应 UDP。\n• 客户端需支持 XHTTP over H3（新版 Xray-core、v2rayN/X 等）。` |
| en | `⚡ <b>XHTTP TLS H3 (QUIC)</b>\n\nBefore generating:\n• The domain must be <b>DNS only (grey cloud)</b> and resolve directly to this server. Behind the orange cloud Cloudflare does not support HTTP/3 to origin, so the H3 node will not work.\n• The server prefers <b>UDP %{0}</b>; if it is occupied it falls back to a high UDP port. Open the UDP port shown in the generated link.\n• The client must support XHTTP over H3 (recent Xray-core, v2rayN/X, etc.).` |
| ja | `⚡ <b>XHTTP TLS H3 (QUIC)</b>\n\n生成前に確認してください：\n• ドメインは<b>グレー雲 / DNS only</b>で、このサーバーへ直接解決される必要があります。オレンジクラウドでは Cloudflare が HTTP/3 のオリジン接続をサポートしないため、H3 ノードは動作しません。\n• サーバーは <b>UDP %{0}</b> を優先します。使用中の場合は高位の UDP ポートへ自動的にフォールバックします。生成されたリンクに記載の UDP ポートを許可してください。\n• クライアントは XHTTP over H3 に対応している必要があります（新しい Xray-core、v2rayN/X など）。` |

`xray.xhttp_h3_continue`：`继续配置` / `Continue` / `設定を続ける`
返回按钮复用 `menu.back`。

### 4.2 生成结果

`xray.xhttp_h3_done`（`%{0}` = 数量，`%{1}` = 域名）：

| 语言 | 文案 |
|---|---|
| zh | `✅ XHTTP TLS H3 批量生成完成！\n\n📊 生成数量: %{0}\n🌐 域名: %{1}\n\n⚠️ 请确认域名已设为灰云（DNS only），并放行链接中的 UDP 端口；橙云下 H3 不可用。` |
| en | `✅ XHTTP TLS H3 batch creation done!\n\n📊 Count: %{0}\n🌐 Domain: %{1}\n\n⚠️ Make sure the domain is DNS only (grey cloud) and the UDP port in the link is allowed; H3 does not work behind the orange cloud.` |
| ja | `✅ XHTTP TLS H3 一括生成が完了しました！\n\n📊 件数: %{0}\n🌐 ドメイン: %{1}\n\n⚠️ ドメインがグレー雲（DNS only）で、リンク内の UDP ポートが許可されていることを確認してください。オレンジクラウドでは H3 は使用できません。` |

进度、失败、配置路径复用现有 key：

- `xray.gen_progress`，`%{1}` 传 `XHTTP TLS H3`
- `xray.gen_fail`
- `xray.batch_config_file`

---

## 5. 对话流程与状态机

```text
批量菜单
 └─ ⚡ XHTTP TLS H3 (QUIC)                u_xhttp_h3_init
      ├─ 前置说明 + [继续配置] [返回]       u_xhttp_h3_begin / m_batch_menu
      ├─ 请输入域名：example.com            ← 消息网关 handle_message
      ├─ 选择 DNS 提供商（复用 XHTTP TLS）  xhttp_domain_provider:*
      ├─ 输入凭据（复用）                   ← 消息网关
      └─ 生成 → 链接 + H3 提示
```

### 5.1 状态机

| 步骤 | 触发 | 状态 | 动作 |
|---|---|---|---|
| 1 | `u_xhttp_h3_init` | 无 | 编辑消息为前置说明 + 继续/返回 |
| 2 | `u_xhttp_h3_begin` | `start_domain_input(XhttpH3, AwaitDomain)` | 发送 `domain.input_prompt` |
| 3 | 用户文本 | `AwaitDomain` | 校验域名 → `AwaitProvider` → 发提供商按钮 |
| 4 | `xhttp_domain_provider:*` | `AwaitProvider` | 复用现有凭据流程 |
| 5 | 凭据提交 | `Processing` | 复用 ACME，产出 `DomainReady { source: XhttpH3, mode: Tls }` |
| 6 | `DomainReady` | 无 | `run_standalone_xhttp_tls(..., XhttpH3)` 生成 |

超时沿用 `domain.input_timeout`。

`XhttpDeployMode` **不新增变体**：H3/H2 由 `DomainFlowSource` 区分，`Tls { domain, cert_paths }` 不变。

---

## 6. 配置规范

### 6.1 服务端 inbound（H3）

```json
{
  "listen": "0.0.0.0",
  "port": 443,
  "protocol": "vless",
  "tag": "XHTTP-H3-abcd1234-0",
  "settings": {
    "clients": [{ "id": "<uuid>", "email": "<short>-vless_xhttp_h3" }],
    "decryption": "none"
  },
  "streamSettings": {
    "network": "xhttp",
    "security": "tls",
    "tlsSettings": {
      "serverName": "example.com",
      "alpn": ["h3"],
      "minVersion": "1.3",
      "certificates": [{
        "certificateFile": "/root/cert/example.com/fullchain.pem",
        "keyFile": "/root/cert/example.com/privkey.pem"
      }]
    },
    "xhttpSettings": {
      "host": "",
      "path": "/<random>",
      "mode": "stream-one"
    },
    "finalmask": {
      "quicParams": { "maxIncomingStreams": 4096 }
    }
  },
  "sniffing": {
    "enabled": true,
    "destOverride": ["http", "tls", "quic"],
    "metadataOnly": false
  }
}
```

约束：

- `alpn` **恰好** `["h3"]`，不能带 `h2`/`http/1.1`，否则 Xray 走 TCP 而不是 QUIC。
- H2 分支保持 `["h2", "http/1.1"]`、`minVersion: "1.2"`、无 `finalmask`。
- `host` 留空（直连，无 CDN）。
- 端口只能是 UDP；同一 443 可与 H2 的 TCP 监听共存。

### 6.2 客户端链接

```text
vless://<uuid>@example.com:443
  ?encryption=none
  &security=tls
  &sni=example.com
  &fp=chrome
  &alpn=h3
  &type=xhttp
  &host=example.com
  &path=%2F<random>
  &mode=stream-one
  #<email>
```

与 H2 链接的差异是 `alpn=h3` 与 `mode=stream-one`；其余参数保持一致。

---

## 7. 代码改动清单

| 文件 | 改动 |
|---|---|
| `src/core/types.rs` | `DomainFlowSource` 新增 `XhttpH3`；补齐所有穷举 match |
| `src/core/xray/config.rs` | 新增 `XhttpAlpn { H2, H3 }`；`build_tls_xhttp_inbound` / `build_tls_xhttp_node` / `generate_client_link_tls` 增加 alpn 参数；H3 分支写 `["h3"]`、`minVersion: "1.3"`、`finalmask.quicParams.maxIncomingStreams` |
| `src/core/xray/xhttp.rs` | `batch_create_xhttp_tls_enhanced(..., alpn)`；H3 用 UDP 端口检查 + `allow_udp_port`；端口回退逻辑复用现有随机高位端口 |
| `src/core/system/maintenance.rs` | 新增 `is_udp_port_available(port)`（`netstat -unlp`）与 `allow_udp_port(port)` |
| `src/core/security/firewall.rs` | 新增 `add_udp_port(port)`：ufw `allow <port>/udp`，firewalld `add_port(port, "udp")` |
| `src/shared/handlers/xray.rs` | 菜单按钮、`u_xhttp_h3_init` / `u_xhttp_h3_begin`、`parse_domain_source("xhttp_h3")`；`run_standalone_xhttp_tls` 按 source 选择 alpn 与结果文案 |
| `src/shared/handlers/message.rs` | ACME 分支纳入 `XhttpH3`（与 `Standalone`/`OneClick` 同路径） |
| `src/shared/dispatch.rs` | `DomainReady` 的 `source` match 增加 `XhttpH3` |
| `src/resources/i18n/{zh,en,ja}.yml` | 第 4 节新增 key |
| `src/shared/handlers/ops.rs` | 一键部署调用 `batch_create_xhttp_tls_enhanced(..., XhttpAlpn::H2)`，行为不变 |

不改：`Proto`、`XhttpDeployMode`、`batch_file_prefix`、nginx/Caddy。

### 7.1 防火墙为什么复用现有管理器、不做协议级重构

现有 `FirewallManager` 已经覆盖 H3 所需的两条路径：

1. **生成时放行**：新增 `add_udp_port`，ufw 执行 `allow <port>/udp`，firewalld 执行 `add_port(port, "udp")`；由 `batch_create_xhttp_tls_enhanced` 的 H3 分支调用。
2. **加固时放行**：`harden_with_ports` 本来就对每个扫描端口同时放行 TCP+UDP，H3 不会在加固后被关掉。

`sync_firewall_with_configs` 只做**端口级清理**（`current - required`），不负责补加；H3 的 443 只要还被任何配置引用（包括同端口 H2），端口级集合就包含 443，不会误删 UDP。删除 H3 且该端口不再被引用时，现有 `remove_port` 会同时回收 TCP+UDP。

因此 v1 不需要把 `list_allowed_ports` / `collect_all_ports` 改成 `(port, protocol)` 二元组；那会牵连 ufw/firewalld 解析、sing-box 端口提取和加固逻辑，收益只是「同端口 H2 还在时提前回收 UDP」，属于可选优化。

---

## 8. 测试计划

### 单元测试

- `config.rs`
  - H3 inbound：`alpn == ["h3"]`、`minVersion == "1.3"`、`xhttpSettings.mode == "stream-one"`、`finalmask.quicParams.maxIncomingStreams == 4096`、无 `realitySettings`。
  - H3 link：包含 `alpn=h3`、`mode=stream-one`，不含 `pbk=`/`sid=`/`pqv=`/`flow=`。
  - H2 回归：现有 `tls_xhttp_inbound_uses_certificates_without_reality_fields`、`tls_xhttp_inbound_uses_packet_up_not_auto`、`xhttp_tls_link_matches_716_and_excludes_reality_parameters` 保持通过。
- `maintenance.rs`
  - `is_udp_port_available` 的 netstat 解析：只认 UDP 监听，忽略同名 TCP。
- `xray.rs`
  - `u_xhttp_h3_init` 输出前置说明与继续/返回按钮。
  - `parse_domain_source("xhttp_h3") == Some(XhttpH3)`。
- i18n
  - 新增 key 在 zh/en/ja 均可渲染，不泄漏原始 key（沿用现有 `render_for_test` 断言方式）。

### 手工端到端

1. 域名灰云 A/AAAA → 本机，证书已签发。
2. 生成 H3 节点；确认配置含 `"alpn":["h3"]` 且 `ss -lunp | grep 443` 可见 wwps-core。
3. 客户端导入链接（`alpn=h3`），访问外网验证。
4. 同机已有 H2 节点时，确认 H3 仍拿到 443/UDP，而不是随机端口。
5. 删除 H2 节点不影响 H3；删除最后一个使用该端口的节点后，UDP 规则随端口级清理回收。

### 质量门

```bash
cargo fmt
cargo clippy --lib --all-features -- -D warnings
cargo nextest run --cargo-profile fast-test
cargo test --doc
```

---

## 9. 风险与已知限制

| 风险 | 处理 |
|---|---|
| Xray 原生 H3 指纹比 nginx 明显 | 已确认接受；后续可加 nginx 反代作为独立增强 |
| 橙云下 H3 不可用 | 前置说明 + 结果文案双重提示；不做 API 校验 |
| 客户端网络封 UDP | 文案提示；H2 节点仍可用作回退 |
| #7397：默认 100 条 QUIC 流会让新会话等待 | `stream-one` + `maxIncomingStreams: 4096` 兜底 |
| 同端口仍有 H2 时删除 H3，UDP 规则不会提前回收 | 端口级清理的保守行为，不影响连通性；精确回收列为后续优化 |
| 随机高位 UDP 端口可能被客户端网络拦截 | 优先 443；结果链接自带上实际端口 |

---

## 10. 发布与分支

- 分支：`feat/xhttp-tls-h3`（从当前 `main` 拉出）。
- 合并前确认：
  - H2 现有测试全部通过；
  - 三语文案 key 一致；
  - H3 节点不与同端口 H2 冲突；
  - 删除最后一个使用该端口的节点后，TCP/UDP 规则回收。

---

## 11. 后续可选项

- `packet-up` / 上下行分离（`downloadSettings`）变体。
- Cloudflare API 校验域名是否灰云，橙云时直接阻止并给出一键切灰云指引。
- nginx/Caddy H3 反代模板（降低指纹）。
- 防火墙按 `(port, protocol)` 精确记账，同端口 TCP/UDP 独立回收。
