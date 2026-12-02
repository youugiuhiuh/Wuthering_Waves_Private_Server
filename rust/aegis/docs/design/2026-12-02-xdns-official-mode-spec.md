# SPEC: XDNS 官方模式（自有域名 + NS 委派 + UDP 53）

- 日期：2026-12-02
- 状态：Draft
- 范围：`rust/aegis`
- 关联：PR #526（mKCP 改用 VLESS Encryption）之后的后续工作

---

## 1. 目标与背景

当前 aegis 的 XDNS 只是 `KcpMask` 里的一个普通遮罩：

```json
{"domains":["www.baidu.com"],"resolvers":["www.baidu.com+udp://1.1.1.1:53"]}
```

它存在两个独立问题：

1. **格式已过期**：Xray `v26.9.30` 起 XDNS 改为对象格式，当前字符串格式会被直接拒绝。
2. **部署模型不成立**：官方 XDNS 需要“客户端 → 公共解析器 → 用户自己的权威 NS”，而 aegis 使用的是公共域名 `www.baidu.com` + 随机高位端口，查询会被送到百度 NS，永远到不了服务器。

本规范决定采用**官方模式**：用户提供自有域名，完成 NS/A 委派，服务端监听 UDP 53，XDNS 作为独立节点流程，不再混入普通 mKCP 批量遮罩。

上游参考：

- 官方文档：https://xtls.github.io/en/config/transports/finalmask.html
- 文档源码：https://github.com/XTLS/Xray-docs-next/blob/main/docs/config/transports/finalmask.md
- 格式变更：`v26.9.30`（#6718）、`v26.10.21`（#7090 + #7140 DoH/h3）
- 安全修复：`#7507`（未认证畸形 UDP 查询可打崩进程，当前正式版尚未包含）

---

## 2. 非目标

- 不自动申请/托管域名，不自动修改用户 DNS 服务商的 NS/A 记录。
- 不自动停止 `systemd-resolved`、AdGuard、dnsmasq 等占用 53 端口的服务。
- v1 不支持 XDNS 与 Noise/Salamander/Sudoku 等额外遮罩叠加；只做 mKCP + XDNS + VLESS Encryption。
- 不支持一次生成多个 XDNS 节点；同一公网 IP 只允许 1 个。

---

## 3. 已确认决策

| 决策 | 选择 |
|---|---|
| 入口 | **独立入口**，类似 XHTTP TLS 的 `u_xhttp_batch_init`；从普通 ext 遮罩列表移除 `xd` |
| 域名输入 | 走**消息网关** `handle_message`，复用 `DomainInputState` |
| 解析器 | 域名校验通过后，按钮选择 `UDP` / `DoH h2` / `DoH h3` |
| IP 版本 | 自动探测（与 `run_standalone_xhttp_tls` 一致） |
| 记录类型 | `types:[16]`（TXT，吞吐最好） |
| EDNS0 | `1232`（TXT 应答约 932 字节） |
| 服务端 MTU | `900` |
| TTI | `200` |
| extraPoll | `1` |
| NS/A 预检 | v1 只提示、不阻断；自动检测后续再做 |
| 最低核心版本 | `26.10.21`（对象格式 + DoH）；`#7507` 未进正式版期间只警告 |

---

## 4. 部署前提

XDNS 节点必须满足：

1. 用户拥有一个 zone，例如 `t.example.com`；
2. `a.example.com` A 记录 → 本机公网 IP；
3. `t.example.com` NS 记录 → `a.example.com`；
4. 服务端 UDP **53** 可达；
5. 同一公网 IP 只能有 1 个 XDNS 节点；
6. 客户端 MTU 建议 130（面板常用 77），TTI 200；
7. 核心版本 ≥ `26.10.21`。

> 设置 A 记录的主机不能是 NS 记录主机的子域。

---

## 5. 对话流程

```text
KCP 菜单
 └─ 📡 XDNS 节点（需自有域名）            u_xdns_init
      ├─ 前提说明 + [开始配置] [返回]       u_xdns_begin
      ├─ 请输入域名：t.example.com          ← 消息网关 handle_message
      ├─ 校验通过 → 选择解析器：
      │    [UDP 1.1.1.1] [DoH h2] [DoH h3]  u_xdns_resolver:*
      └─ 生成 1 个节点 → 链接 + 客户端提示
```

### 5.1 状态机

| 步骤 | 触发 | 状态 | 动作 |
|---|---|---|---|
| 1 | `u_xdns_init` | 无 | 显示前提 + 开始/返回 |
| 2 | `u_xdns_begin` | `start_domain_input(Xdns, AwaitDomain)` | 发“请输入域名” |
| 3 | 用户文本 | `AwaitDomain` | 校验域名 → 存 `domain` → `AwaitXdnsResolver` → 发解析器按钮 |
| 4 | `u_xdns_resolver:udp\|doh2\|doh3` | `AwaitXdnsResolver` | 读取域名 → `take_domain_input` → `run_standalone_xdns` |
| 5 | 生成 | 无 | 预检 → 写配置 → reload → 发链接 |

超时沿用 `domain_timeout_status`，建议 120 秒；超时清理状态并提示重新开始。

### 5.2 消息网关改动

`src/shared/handlers/message.rs`：

```rust
if let Some(domain_state) = state.domain_input_snapshot(target_str).await {
    match domain_state.source {
        DomainFlowSource::Xdns => {
            // 仅使用 AwaitDomain：
            // 1. 超时检查
            // 2. AcmeManager::validate_domain
            // 3. transition(AwaitDomain -> AwaitXdnsResolver, Some(domain))
            // 4. 发送 UDP / DoH h2 / DoH h3 按钮
            return Ok(MessageAction::Handled);
        }
        DomainFlowSource::CustomAllowlist => { /* 既有 */ }
        DomainFlowSource::CustomAllowlistCheck => { /* 既有 */ }
        DomainFlowSource::Standalone | DomainFlowSource::OneClick => {}
    }
    // 原有 ACME 步骤...
}
```

新增枚举：

```rust
// core/types.rs
pub enum DomainFlowSource {
    Standalone,
    OneClick,
    CustomAllowlist,
    CustomAllowlistCheck,
    Xdns,
}

pub enum DomainInputStep {
    AwaitDomain,
    AwaitProvider,
    AwaitCredentials(DnsProvider),
    Processing,
    AwaitXdnsResolver,
}
```

`shared/dispatch.rs` 的 `DomainReady` source match 增加：

```rust
DomainFlowSource::Xdns => {}
```

XDNS 的生成由 `u_xdns_resolver:*` 回调直接触发，不走 `MessageAction::DomainReady`。

### 5.3 回调与生成

`src/shared/handlers/xray.rs`：

```rust
async fn handle_xdns_init(event) -> HandlerResult;
async fn handle_xdns_begin(event, state) -> HandlerResult;
async fn handle_xdns_resolver(event, state, data) -> HandlerResult;
pub async fn run_standalone_xdns(
    domain: String,
    resolver: XdnsResolver,
    adapter: Arc<dyn BotAdapter>,
    target: TargetId,
) -> anyhow::Result<()>;
```

`run_standalone_xdns` 参照 `run_standalone_xhttp_tls`：

1. 自动探测 IP 版本（IPv4 / IPv6 / 双栈）。
2. 预检（见第 7 节）。
3. 调 `ConfigManager::create_xdns_node(domain, resolver, ip_version)`。
4. 发送链接、配置文件路径、客户端 MTU/TTI 提示。
5. 可选：60 秒后删除敏感消息（沿用 XHTTP 行为）。

---

## 6. 配置规范

### 6.1 服务端

```json
{
  "listen": "0.0.0.0",
  "port": 53,
  "protocol": "vless",
  "tag": "XDNS-1-xxxx",
  "settings": {
    "clients": [{ "id": "<uuid>", "email": "<email>" }],
    "decryption": "mlkem768x25519plus.native.600s...."
  },
  "streamSettings": {
    "network": "kcp",
    "security": "none",
    "finalmask": {
      "udp": [{
        "type": "xdns",
        "settings": {
          "domains": [{
            "names": ["t.example.com"],
            "types": [16],
            "edns0": 1232
          }],
          "resolvers": [{ "addrs": ["udp://1.1.1.1:53"] }],
          "extraPoll": 1
        }
      }]
    },
    "kcpSettings": {
      "mtu": 900,
      "tti": 200,
      "uplinkCapacity": 5,
      "downlinkCapacity": 20,
      "cwndMultiplier": 1,
      "maxSendingWindow": 2097152
    }
  },
  "sniffing": {
    "enabled": true,
    "destOverride": ["http", "tls", "quic"],
    "metadataOnly": false
  }
}
```

说明：

- `xdns` 必须是 `udp` 列表最后一项；独立流程只有它一个，天然满足。
- 服务端只使用 `domains`；`resolvers` 在服务端被忽略，但保留同一条 JSON 便于复制。
- `types:[16]` 与 `edns0:1232` 对应 TXT 应答约 932 字节，MTU 取 900。

### 6.2 客户端链接

```text
vless://<uuid>@<server-ip>:53
  ?encryption=<percent-encoded>
  &type=kcp
  &security=none
  &fm=<percent-encoded {"udp":[{"type":"xdns","settings":{...}}]}>
  #<email>
```

链接不携带 mKCP MTU/TTI 时，消息中提示：

> 客户端 MTU 建议 130（面板常用 77），TTI 200。

### 6.3 解析器预设

| 模式 | JSON |
|---|---|
| UDP | `{"addrs":["udp://1.1.1.1:53"]}` |
| DoH h2 | `{"addrs":["https://dns.google/dns-query"],"worker":32,"tlsConfig":{"serverName":"dns.google"}}` |
| DoH h3 | `{"addrs":["https://dns.google/dns-query"],"worker":32,"tlsConfig":{"serverName":"dns.google","alpn":["h3"]},"quicConfig":{}}` |

约束：

- `https://` 必须带 `tlsConfig.serverName`；
- h3 的 `alpn` 必须恰好为 `["h3"]`；
- 域前置时 URL host 与 `serverName` 可以不同；
- `tcp://` 在旧版本存在发送 bug，v1 不提供该预设。

---

## 7. 预检与错误

生成前必须通过：

| 检查 | 实现 | 失败行为 |
|---|---|---|
| 域名语法 | `AcmeManager::validate_domain` | 提示非法域名，保持 `AwaitDomain` |
| UDP 53 | `UdpSocket::bind(("0.0.0.0", 53))`，IPv6 再试 `("::", 53)` | 提示端口占用，列出 systemd-resolved/AdGuard/dnsmasq |
| 核心版本 | `wwps-core version` + 版本比较 | `< 26.10.21` 直接拒绝 |
| 已有 XDNS | 检查 `XDNS-` tag / 53 入站 | 拒绝并提示先删除 |

不阻断但需提示：

- `#7507` 未进入正式 release 之前，XDNS 暴露在公网 53 存在被打崩风险。
- NS/A 记录未命中本机 IP：提示用户检查，允许继续。
- 53 被系统 DNS 占用：只提示，不自动停服务。

失败时不得写配置文件、不得 `reload_core`。

---

## 8. 代码改动清单

| 文件 | 改动 |
|---|---|
| `src/core/xray/xdns.rs`（新） | `XdnsResolver`、`build_xdns_inbound`、`generate_xdns_client_link`、`create_xdns_node`、版本/端口预检 |
| `src/core/xray/mod.rs` | 注册 `xdns` 模块 |
| `src/core/types.rs` | `DomainFlowSource::Xdns`、`DomainInputStep::AwaitXdnsResolver` |
| `src/shared/handlers/message.rs` | XDNS 域名输入分支；ACME step match 增加新变体 |
| `src/shared/handlers/xray.rs` | `u_xdns_*` 回调、`run_standalone_xdns`、KCP 菜单入口 |
| `src/shared/dispatch.rs` | `DomainReady` source match 增加 `Xdns` |
| `src/core/xray/kcp_mask.rs` | 删除 `KcpMask::Xdns` 及其 29 处引用/测试；`all_variants` 14→13 |
| `src/core/xray/config.rs` | `test_kcp_mask_brief_all_variants` 断言 14→13 |
| `src/core/xray/kcp.rs` | 删除 `test_kcp_finalmask_xdns` |
| `src/resources/i18n/{en,zh,ja}.yml` | XDNS 文案；ext 分类计数 (3)→(2) |
| `tools/test_kcp_finalmask.py` | 移除 xdns，或拆出 `tools/test_xdns.py` |

---

## 9. 测试计划

### 单元测试

- `xdns.rs`：UDP / DoH h2 / DoH h3 的 mask JSON；链接 `fm`；域名校验；版本比较。
- `message.rs`：XDNS + `AwaitDomain` 合法域名 → `AwaitXdnsResolver`；非法域名提示；超时清理。
- `xray.rs`：`u_xdns_resolver:*` 回调解析。
- `kcp_mask.rs` / `config.rs`：变体数 13，删除 XDNS 测试后全绿。

### 配置验证

- `xray convert pb` 接受生成的完整服务端配置（Xray 26.11.9）。
- 可选：`tools/test_xdns.py` 覆盖 UDP / DoH h2 / h3。

### 手动端到端

需要真实域名 + NS/A + 公网 53：

1. 配置 A/NS 记录。
2. 生成节点。
3. 客户端导入链接，设置 MTU 130 / TTI 200。
4. `curl` / 浏览器验证。
5. 删除节点后确认 53 防火墙规则回收。

### 质量门

```bash
cargo fmt
cargo clippy --lib --all-features -- -D warnings
cargo nextest run --cargo-profile fast-test
cargo test --doc
```

> 全量 `clippy --all-targets` 仍会被既有的 `src/main/runtime.rs:26` 与 `goldberg` 依赖问题挡住，与本需求无关。

---

## 10. 发布与分支

- 当前 `feat/kcp-vless-encryption`（PR #526）仍在进行，改动了 `kcp.rs`。
- 本需求建议从 #526 拉 stack 分支，或等 #526 合并后从 `main` 拉 `feat/xdns-official-mode`。
- 合并前确认：
  - 普通 KCP 遮罩列表不再出现 `xd`；
  - XDNS 只允许单节点；
  - 53 端口失败时不会留下半成品配置；
  - i18n 三语言键一致。

---

## 11. 后续可选项

- NS/A 自动检测（DoH JSON）与一键复检。
- 国内 DoH 预设（`dns.alidns.com`、`doh.pub`）。
- 允许 XDNS + Noise/Salamander 叠加（需要重新引入 MTU 扣减逻辑）。
- 客户端 MTU/TTI 写入链接（取决于目标客户端支持）。
- 等 `#7507` 进入正式 release 后移除安全警告。
