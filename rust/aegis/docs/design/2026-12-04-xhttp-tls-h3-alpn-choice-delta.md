# Spec Delta: XHTTP TLS H3 — 有域名流程内选择 H2/H3

- 日期：2026-12-04
- 状态：Proposed
- 基线：`2026-12-04-xhttp-tls-h3-spec.md`
- 范围：`rust/aegis`

> 2026-12-05 更新：一键部署「有域名」已改为固定 H2+H3 双栈，不再选择；
> 见 `2026-12-05-one-click-dual-stack.md`。批量备份流程仍按本 spec。

---

## 1. 目标

把 H3 从独立菜单入口移入两条已有的「有域名」流程，并让用户先选 H2 / H3：

1. `批量创建管理 → XHTTP 批量备份 → 有域名`
2. `一键部署 → 有域名`

同时修复：生成完成后结果报告被 60 秒自动删除，用户只看到进度消息。

## 2. 当前行为

- 独立菜单按钮「XHTTP TLS H3 (QUIC)」→ `u_xhttp_h3_init` → 只生成 H3。
- `XHTTP 批量备份 → 有域名` → 只生成 H2。
- `一键部署 → 有域名` → 只生成 H2。
- `run_standalone_xhttp_tls` 把**结果报告**和敏感链接一起加入 60 秒删除列表。
- 一键部署的 `run_one_click` 固定 H2。

## 3. 新行为

### 3.1 XHTTP 批量备份（有域名）

```text
XHTTP 批量备份
 ├─ 有域名 → 选择传输: [H2 (TCP)] [H3 (QUIC)]      u_xhttp_tls_alpn:standalone:*
 │    ├─ H2 → 域名/ACME → DomainFlowSource::Standalone → H2 节点
 │    └─ H3 → H3 前置说明 → 继续 → DomainFlowSource::XhttpH3 → H3 节点
 └─ 无域名 → Reality XHTTP（不变）
```

- 删除批量菜单里的独立 H3 按钮与 `xray.batch_xhttp_h3` 文案。
- H3 前置说明复用 `xray.xhttp_h3_notice`，返回按钮回到 H2/H3 选择。

### 3.2 一键部署（有域名）

```text
一键部署
 ├─ 有域名 → 选择传输: [H2 (TCP)] [H3 (QUIC)]      u_xhttp_tls_alpn:one_click:*
 │    ├─ H2 → DomainFlowSource::OneClick → run_one_click(..., H2)
 │    └─ H3 → H3 前置说明 → 继续 → DomainFlowSource::OneClickH3 → run_one_click(..., H3)
 └─ 无域名 → Reality 一键部署（不变）
```

- 新增 `DomainFlowSource::OneClickH3`，让选择结果穿过 ACME 状态机。
- `run_one_click` 增加 `alpn: XhttpAlpn` 参数；Reality 分支忽略它。
- H3 的步骤 4 结果文案复用 `xray.xhttp_h3_done`；H2 保持 `ops.deploy_created_xhttp_tls`。

### 3.3 报告保留

- 只把敏感链接消息加入 60 秒删除列表。
- 结果报告（`xhttp_h3_done` / `tls_batch_done`）不再自动删除。
- 进度消息保持现状。

### 3.4 文案

新增三语键：

- `xray.xhttp_tls_alpn_title`：`请选择 TLS XHTTP 传输`
- `xray.xhttp_tls_alpn_h2`：`H2 (TCP)`
- `xray.xhttp_tls_alpn_h3`：`H3 (QUIC)`

删除 `xray.batch_xhttp_h3`。复用 `xhttp_h3_notice` / `xhttp_h3_continue` / `xhttp_h3_done`。

## 4. 成功标准

- 批量菜单不再有独立 H3 入口。
- 两条「有域名」流程都先出现 H2 / H3 选择；选哪个就只生成哪个，不自动生成两套。
- H3 在进入域名输入前显示灰云 / UDP / 客户端前置说明。
- 一键部署「无域名」与 XHTTP「无域名」行为不变。
- 结果报告在生成后保留；敏感链接仍在 60 秒后删除。
- H2 配置/链接/文案不变。
- zh/en/ja 键一致。

## 5. 边界

- 不做橙云自动检测；H3 仍只提示。
- 不引入 nginx/Caddy。
- 不生成 H2+H3 两套（用户选择一套）。
- 不改 `batch_create_xhttp_tls_enhanced` / `build_tls_xhttp_*`。
- 不改 sing-box。

## 6. 代码触点

| 文件 | 改动 |
|---|---|
| `src/core/types.rs` | `DomainFlowSource::OneClickH3` |
| `src/shared/handlers/message.rs` | ACME 来源纳入 `OneClickH3` |
| `src/shared/dispatch.rs` | `DomainReady` 的 `OneClickH3` → `run_one_click(..., H3)`；`OneClick` → H2 |
| `src/shared/handlers/ops.rs` | `run_one_click(..., alpn)`；TLS 分支按 alpn 生成与出文案 |
| `src/shared/handlers/xray.rs` | 移除独立 H3 菜单；有域名后 H2/H3 选择；notice/begin 带上下文；报告保留 |
| `src/resources/i18n/{zh,en,ja}.yml` | ALPN 选择文案；删除独立 H3 菜单文案 |

## 7. 测试

- `message.rs`：`OneClickH3` 走 ACME 路径。
- `xray.rs`：
  - `xhttp_domain_yes:standalone` / `:one_click` 显示 H2/H3 选择，而不是直接进入域名输入。
  - H2 选择 → 对应 source + `domain.input_prompt`。
  - H3 选择 → notice；继续 → `XhttpH3` / `OneClickH3` + prompt。
  - 批量菜单不含 `u_xhttp_h3_init`。
  - 三语 ALPN 文案可渲染。
- 报告保留：代码检查 + 手工确认；链接仍删除。
- 全量门禁：`cargo fmt --check`、`clippy --lib --all-features -- -D warnings -A deprecated`、`nextest --cargo-profile fast-test`、`cargo test --doc`。

> 基线说明：`origin/main` 的 rustls 0.23.48 在 `bootstrap.rs` / `warp_probe.rs` / `tls_probe.rs` 引入 6 条 deprecation；本分支未新增 clippy 告警，因此门禁用 `-A deprecated` 排除该已知基线。
