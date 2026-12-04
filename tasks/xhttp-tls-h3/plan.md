# Implementation Plan: XHTTP TLS H3（QUIC 原生节点）

Source spec: `rust/aegis/docs/design/2026-12-04-xhttp-tls-h3-spec.md`
Worktree: `/home/ub/.local/share/opencode/worktree/652169/xhttp-tls-h3`
Branch: `feat/xhttp-tls-h3`

> `tasks/plan.md` 已被 Matrix poll 计划占用（仍有未勾选任务），本计划写在 `tasks/xhttp-tls-h3/`，不覆盖既有计划。

## Overview

在 `rust/aegis` 中新增独立可选节点类型「XHTTP TLS H3」：Xray 原生 QUIC、`alpn=["h3"]`、443/UDP、`stream-one`、`maxIncomingStreams=4096`；与现有 H2 节点并存。新增 Telegram 入口与 zh/en/ja 文案，生成时经现有 `FirewallManager` 放行 UDP。

## Architecture Decisions

- **参数化现有构建器**：新增 `XhttpAlpn { H2, H3 }`，不复制一套 H2/H3 构建函数；`Proto` 不新增变体，H3 仍归 `batch_xhttp_*`。
- **H3 由来源识别**：`DomainFlowSource::XhttpH3` 贯穿域名状态机；`XhttpDeployMode` 不变，`dispatch` 把真实 source 传给 `run_standalone_xhttp_tls`。
- **模式**：`stream-one`（官方 #4118：H3 且无上下行分离）；`maxIncomingStreams: 4096` 兜底 #7397。
- **防火墙**：新增 `add_udp_port` / `is_udp_port_available`；不把 `sync_firewall_with_configs` 改成协议级二元组（见 spec §7.1）。
- **文案**：入口前置说明 + 结果警告；三语键必须一致。

## Dependency Graph

```text
Task 1 config builders ──┐
                         ├──> Task 3 generation path ──┐
Task 2 firewall/port ────┘                            ├──> Task 5 UI + copy ──> Task 6 verify
Task 4 flow plumbing ─────────────────────────────────┘
```

- 并行组 A：Task 1 ｜ Task 2（不同文件）
- 组 B：Task 3 → Task 4（两者都碰 `xray.rs`，按顺序执行，不并发写）
- 串行：Task 5 依赖 Task 3+4；Task 6 最后

## Task List

## Task 1: config 构建器支持 H3

**Description:** 在 `src/core/xray/config.rs` 引入 `XhttpAlpn { H2, H3 }`，参数化 `build_tls_xhttp_inbound`、`build_tls_xhttp_node`、`generate_client_link_tls`。H3 输出 `alpn=["h3"]`、`minVersion="1.3"`、`xhttpSettings.mode="stream-one"`、`streamSettings.finalmask.quicParams.maxIncomingStreams=4096`；链接带 `alpn=h3` 与 `mode=stream-one`。H2 输出保持现有 JSON 与链接不变。

**Acceptance criteria:**
- [ ] `XhttpAlpn` 存在，H2/H3 的 ALPN 与链接值集中定义
- [ ] H3 inbound：`alpn == ["h3"]`、`minVersion == "1.3"`、`mode == "stream-one"`、`maxIncomingStreams == 4096`、无 `realitySettings`
- [ ] H3 link 包含 `alpn=h3` 与 `mode=stream-one`，不含 `pbk=`/`sid=`/`pqv=`/`flow=`
- [ ] 现有 H2 测试语义不变并全部通过

**Verification:**
- [ ] `cargo nextest run -E 'test(tls_xhttp)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** None
**Files likely touched:** `rust/aegis/src/core/xray/config.rs`
**Estimated scope:** Medium (1 file)

## Task 2: 防火墙与 UDP 端口探测

**Description:** 扩展现有 `FirewallManager` 与 `MaintenanceManager`：新增 `add_udp_port`（ufw `allow <port>/udp`，firewalld `add_port(port,"udp")`）、`is_udp_port_available`（`netstat -unlp`，只看 UDP）、`allow_udp_port`。把 netstat 解析抽成纯函数并测试；`is_port_available` 行为不变。

**Acceptance criteria:**
- [ ] `add_udp_port` 对 ufw/firewalld 都只加 UDP
- [ ] `is_udp_port_available` 忽略同名 TCP 监听，只把 UDP 监听判为占用
- [ ] `is_port_available` 仍同时检查 TCP+UDP
- [ ] 解析函数有单元测试覆盖 TCP-only / UDP-only / 双协议

**Verification:**
- [ ] `cargo nextest run -E 'test(udp_port) | test(port_available)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** None
**Files likely touched:** `rust/aegis/src/core/security/firewall.rs`, `rust/aegis/src/core/system/maintenance.rs`
**Estimated scope:** Small (2 files)

## Task 3: 生成路径按 alpn 分派

**Description:** `batch_create_xhttp_tls_enhanced` 增加 `alpn: XhttpAlpn` 参数。H3 用 `is_udp_port_available` 检查端口，优先 443，冲突时回退随机高位 UDP 端口，并调用 `allow_udp_port`；H2 保持现有 TCP+UDP 端口检查与 `allow_port`。更新 `ops.rs` 与 `xray.rs` 的调用点（一键部署传 H2）。

**Acceptance criteria:**
- [ ] 函数签名包含 `alpn`
- [ ] H3 端口探测只看 UDP；H2 逻辑不变
- [ ] H3 生成后调用 `allow_udp_port`，H2 仍调用 `allow_port`
- [ ] 所有调用点显式传 H2/H3，不再有歧义默认

**Verification:**
- [ ] `cargo nextest run -E 'test(xhttp)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** Task 1, Task 2
**Files likely touched:** `rust/aegis/src/core/xray/xhttp.rs`, `rust/aegis/src/shared/handlers/ops.rs`, `rust/aegis/src/shared/handlers/xray.rs`
**Estimated scope:** Medium (3 files)

## Task 4: 域名流程接入 XhttpH3

**Description:** `DomainFlowSource` 新增 `XhttpH3`。`parse_domain_source("xhttp_h3")` 命中；`show_domain_choice` 的 source 字符串补分支；`message.rs` 把 `XhttpH3` 纳入 ACME 路径；`dispatch.rs` 的 `DomainReady` 使用真实 `source`（当前硬编码 `Standalone`）传给 `run_standalone_xhttp_tls`；补齐所有穷举 match。

**Acceptance criteria:**
- [ ] `DomainFlowSource::XhttpH3` 存在
- [ ] `parse_domain_source("xhttp_h3") == Some(XhttpH3)`
- [ ] H3 域名走与 Standalone 相同的 ACME 证书流程
- [ ] `DomainReady { source: XhttpH3 }` 传给 `run_standalone_xhttp_tls` 的是 H3，不是 `Standalone`
- [ ] `cargo check --lib` 无穷举遗漏

**Verification:**
- [ ] `cargo nextest run -E 'test(parse_domain_source) | test(xhttp_domain)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** Task 3（同一 `xray.rs` 写者，串行）
**Files likely touched:** `rust/aegis/src/core/types.rs`, `rust/aegis/src/shared/handlers/message.rs`, `rust/aegis/src/shared/dispatch.rs`, `rust/aegis/src/shared/handlers/xray.rs`
**Estimated scope:** Medium (4 files)

## Task 5: 入口、前置说明、结果文案

**Description:** 批量菜单新增「⚡ XHTTP TLS H3 (QUIC)」；`u_xhttp_h3_init` 显示 spec §4.1 前置说明（灰云、UDP、客户端要求）与继续/返回；`u_xhttp_h3_begin` 启动 `XhttpH3` 域名输入；`run_standalone_xhttp_tls` 在 source 为 H3 时使用 `XhttpAlpn::H3` 与 `xray.xhttp_h3_done` 结果文案。新增 zh/en/ja 文案键。

**Acceptance criteria:**
- [ ] 批量菜单出现 H3 入口
- [ ] 点击后显示灰云/UDP/客户端三点说明，继续进入域名输入，返回回到批量菜单
- [ ] 生成成功发送 H3 专属结果文案，包含灰云与 UDP 警告
- [ ] zh/en/ja 键一致且可渲染，不泄漏原始 key
- [ ] H2 入口与文案不受影响

**Verification:**
- [ ] `cargo nextest run -E 'test(xhttp_h3) | test(i18n)' --cargo-profile fast-test`
- [ ] 手工检查三语 YAML 键集合一致

**Dependencies:** Task 3, Task 4
**Files likely touched:** `rust/aegis/src/shared/handlers/xray.rs`, `rust/aegis/src/resources/i18n/zh.yml`, `rust/aegis/src/resources/i18n/en.yml`, `rust/aegis/src/resources/i18n/ja.yml`
**Estimated scope:** Medium (4 files)

## Task 6: 全量质量门

**Description:** 运行完整质量门并修复本分支引入的问题；执行手工端到端检查清单（可在无真实域名时记录为待人工验证）。

**Acceptance criteria:**
- [ ] `cargo fmt` 无 diff
- [ ] `cargo clippy --lib --all-features -- -D warnings` 通过（不新增基线告警）
- [ ] `cargo nextest run --cargo-profile fast-test` 全绿
- [ ] `cargo test --doc` 通过
- [ ] 手工 E2E 清单已记录结果或明确标注需真实域名

**Verification:**
- [ ] 上述四条命令原样执行并通过

**Dependencies:** Task 1–5
**Files likely touched:** 无（仅修复必要时）
**Estimated scope:** Small

## Checkpoints

| After | Gate |
|---|---|
| Task 1 + 2 | 构建器与防火墙原语可用；聚焦测试全绿 |
| Task 3 + 4 | 生成与流程贯通；`cargo check --lib` 通过 |
| Task 5 | 用户可见功能完成；三语键一致 |
| Task 6 | 可合并 |

## Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| `XhttpAlpn` 参数改动波及现有 H2 测试 | Med | 先跑 `tls_xhttp` 聚焦测试；H2 参数固定为 `H2`，不改 JSON 字段 |
| `DomainFlowSource` 新变体导致大量 match 编译错误 | Med | Task 4 一次性补齐，以编译器错误为清单 |
| H3 端口被 TCP 监听误判 | High | Task 2 的 `is_udp_port_available` 只解析 UDP；Task 3 仅 H3 使用 |
| UFW 未放行 UDP | High | Task 2 `add_udp_port`；手工 `ss -lunp` + 客户端验证 |
| `stream-one` 客户端兼容性 | Low | 官方示例即 stream-one；不支持时回退 H2 节点 |
| i18n 键缺失泄漏原始 key | Low | Task 5 用现有 `render_for_test` 断言 |

## Open Questions

- 无（spec 已批准）。实现中若发现 Xray 对 `minVersion=1.3` 或 `finalmask.quicParams` 有额外约束，先更新 spec 再改代码。
