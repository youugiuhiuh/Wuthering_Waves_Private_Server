# XHTTP+TLS：xPadding 混淆 + VLESS Encryption 设计文档

日期：2026-12-15
状态：已批准（范围：仅 XHTTP+TLS H2/H3；明确排除 ECH）

## 背景

Cloudflare 对 XHTTP 的滥用检测命中了默认 `x_padding`（一长串 X）与 `Go-http-client` UA 特征，部分域名被警告/停用。参考：

- XTLS/BBS#25（全部 48 条评论，尤其是 2026-06-23 之后 fish4terrisa 的后续建议）
- XTLS/Xray-core PR #5414 及评论
- XTLS/Xray-core issue #5967（原始 abuse 报告案例）
- XTLS/Xray-core issue #6619（`xPaddingPlacement: "query"` 服务端响应不加 padding）
- XTLS/Xray-core issue #5739（`extra` 配置示例）

BBS 后续结论：
- 不要使用默认 `x_padding` 与常见固定头名 `X-Cache`，改用少见/自定义合法名称。
- `xPaddingPlacement` 必须显式设置；选 `header`（`query` 有已知 bug，`queryInHeader` 与自定义头组合不自然）。
- `xPaddingBytes` 不设，默认 `100-1000` 每次请求随机。
- 建议同时开启 VLESS encryption，避免 Cloudflare/TLS 终止点看到明文 VLESS 结构。
- ECH 本次排除（仅对 Cloudflare H2 有意义；配置后在拿不到 ECHConfig 或不支持 ECH 的网络会硬失败）。

## 目标 / 非目标

目标（仅 XHTTP+TLS，H2 与 H3）：

1. **Padding 混淆**：每节点随机生成自定义 header/key，服务端与客户端链接保持一致。
2. **VLESS encryption**：启用现有 Xray VLESS encryption 能力，服务端 `decryption` 与客户端链接 `encryption` 配对。

非目标：
- 不改 Reality、XDRIVE、KCP 等其他协议路径。
- 不添加 ECH。
- 不新增 UI/配置开关（固定启用）。
- 不改 `xPaddingBytes`、`mode`、`alpn` 等现有行为。
- 不改路径随机化/伪装站点等其他加固项。

## 设计

### 1. xPadding 混淆参数

固定值：
- `xPaddingObfsMode: true`
- `xPaddingMethod: "tokenish"`
- `xPaddingPlacement: "header"`

不写 `xPaddingBytes`（Xray 默认 `100-1000`）。

每节点随机值（`XhttpPadding::random()`）：
- `xPaddingHeader`：`X-{Noun}-{Suffix}`，可选追加 `-{两位数字}`；`Noun`、`Suffix` 取自拟真词表，保证是合法 HTTP header token（ASCII 字母/数字/连字符）。
- `xPaddingKey`：`_{word}{两位数字}`；`word` 取自常见 query 参数名词表，字符仅小写字母/数字/下划线。

同一组随机值同时写入：
- 服务端 inbound：`streamSettings.xhttpSettings` 顶层。
- 客户端分享链接：`&extra=<urlencode(JSON)>`，JSON 含上述 5 个字段（与 Xray `SplitHTTPConfig.Build()` 的 `extra` 语义一致）。

随机值在 `build_tls_xhttp_node_with_alpn` 内生成一次，再传给 inbound 构建和 link 构建，避免两端不一致。

### 2. VLESS encryption

复用 `ConfigManager::generate_vless_encryption_keys()`（调用 `xray vlessenc`，与 KCP 路径一致，取 X25519 那组密钥）。

在 `batch_create_xhttp_tls_enhanced`（async）中生成密钥对，传给节点构建器：
- 服务端 inbound：`settings.decryption = decryption`
- 客户端链接：`encryption=<urlencode(encryption)>`（替换当前 `encryption=none`）

H2 与 H3 均启用。每批次生成一组密钥（与 KCP 现有模式一致）。

### 3. 链接生成

TLS XHTTP 链接变更后：

```
vless://<uuid>@<domain>:<port>?encryption=<enc>&security=tls&sni=<sni>&fp=chrome&alpn=<alpn>&type=xhttp&host=<host>&path=<path>&mode=<mode>&extra=<extra>#<email>
```

其中 `extra` 为 URL 编码的 JSON：

```json
{
  "xPaddingObfsMode": true,
  "xPaddingMethod": "tokenish",
  "xPaddingPlacement": "header",
  "xPaddingHeader": "X-...",
  "xPaddingKey": "_..."
}
```

该路径与 Reality 双栈的 `downloadSettings extra` 无关；TLS XHTTP 目前没有 `downloadSettings`。

## 接口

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

构建器最终签名（仅 TLS XHTTP）：

```rust
fn build_tls_xhttp_inbound_with_alpn(
    tag: &str, port: i32, uuid: &str, email: &str, domain: &str,
    certs: &CertPaths, ip_version: IpVersion, path: &str, alpn: XhttpAlpn,
    decryption: &str, padding: &XhttpPadding,
) -> Value;

fn generate_client_link_tls_with_alpn(
    uuid: &str, domain: &str, port: i32, email: &str, path: &str,
    alpn: XhttpAlpn, encryption: &str, padding: &XhttpPadding,
) -> String;

fn build_tls_xhttp_node_with_alpn(
    index: usize, port: i32, uuid: &str, domain: &str, certs: &CertPaths,
    ip_version: IpVersion, path: &str, alpn: XhttpAlpn,
    decryption: &str, encryption: &str,
) -> (Value, String); // 内部 XhttpPadding::random()
```

对应的无 `_with_alpn` 包装函数透传同样新增参数（`build_tls_xhttp_node` 仍透传 `decryption`/`encryption`，内部生成随机 padding）。

## 实现改动

- `rust/aegis/src/core/xray/config.rs`
  - 新增 `XhttpPadding`。
  - 上述 TLS XHTTP 构建器/Link 生成器接入 padding 与 VLESS encryption。
  - 更新所有调用点与测试断言。
- `rust/aegis/src/core/xray/xhttp.rs`
  - `batch_create_xhttp_tls_enhanced` 生成 VLESS 密钥对并在每个节点传入。
  - 更新测试调用点。

## 测试要求

- `XhttpPadding::random()`：前缀、合法 token/参数字符、随机性（多次生成不固定）。
- 服务端 `xhttpSettings` 含 5 个 padding 字段；链接 `extra` 解码后与服务端值完全一致（H2/H3 均覆盖）。
- 服务端 `settings.decryption` 与链接 `encryption` 使用传入 key，不再出现 `encryption=none`。
- H3 既有断言（`alpn=h3`、`mode=stream-one`、tag/email）保持。
- 保留 Reality `mode=auto` 与 H2 `mode=packet-up` 回归测试。

## 兼容性与风险

- 需要的客户端/Xray-core 版本较新；旧客户端不识别 padding 字段或 VLESS encryption 会报配置错误/无法连接。
- 服务端启用后，所有客户端必须使用新生成的链接重新导入；旧链接不再有效。
- padding 混淆只能降低固定特征，不能保证绕过 CDN 检测。
- 随机 header/key 必须只含合法字符并符合 HTTP header token 规则。
