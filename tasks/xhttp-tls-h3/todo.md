# TODO: XHTTP TLS H3（QUIC 原生节点）

Source spec: `rust/aegis/docs/design/2026-12-04-xhttp-tls-h3-spec.md`
Plan: `tasks/xhttp-tls-h3/plan.md`
Branch: `feat/xhttp-tls-h3`
Baseline: `c33fb05` → 1471 passed, 1 skipped（`cargo nextest run --cargo-profile fast-test`）

> 并发边界：
> - 组 A 可并行：T1（`config.rs`）｜ T2（`firewall.rs` + `maintenance.rs`）
> - 组 B 可并行：T3（`xhttp.rs` + `ops.rs` + `xray.rs` 调用点）｜ T4（`types.rs` + `message.rs` + `dispatch.rs` + `xray.rs`）
> - **T3 与 T4 都碰 `xray.rs` 的不同位置，禁止同时派发到两个写者**；实际执行时按 T3 → T4 串行，或只让 T3 写 `xray.rs` 调用点后再派 T4。
> - T5 依赖 T3+T4；T6 最后。

## Phase 0 — 基线

- [x] B0 基线测试干净：`c33fb05` → 1471 passed, 1 skipped
  - Verify：`cargo nextest run --cargo-profile fast-test`
  - 失败则停，先查基线，不带病开工

## Phase 1 — Foundation（组 A）

- [x] T1 config 构建器支持 H3 — `4c46f89` + `0043eda`，review Approved
  - Acceptance：`XhttpAlpn`；H3 inbound `alpn=["h3"]`、`minVersion=1.3`、`mode=stream-one`、`maxIncomingStreams=4096`；H3 link `alpn=h3&mode=stream-one`；H2 回归通过
  - Verify：`cargo nextest run -E 'test(tls_xhttp)' --cargo-profile fast-test`
  - Files：`src/core/xray/config.rs`
  - Deps：— ｜ Size：M

- [x] T2 防火墙与 UDP 端口探测 — `950b0d0`，review Approved
  - Acceptance：`add_udp_port` 两后端均 UDP；`is_udp_port_available` 只认 UDP；`is_port_available` 不变
  - Verify：`cargo nextest run -E 'test(udp_port) | test(port_available)' --cargo-profile fast-test`
  - Files：`src/core/security/firewall.rs`、`src/core/system/maintenance.rs`
  - Deps：— ｜ Size：S

## Checkpoint A

- [x] T1、T2 聚焦测试全绿
- [x] H3 JSON 人工比对 spec §6.1（最终审查另用 `xray -test` 验证 Configuration OK）
- [x] 人工 review 后进入 Core

## Phase 2 — Core（组 B，串行写 xray.rs）

- [x] T3 生成路径按 alpn 分派 — `739c9c5`，review Approved
  - Acceptance：`batch_create_xhttp_tls_enhanced(..., alpn)`；H3 UDP 检查/回退/`allow_udp_port`；H2 行为不变
  - Verify：`cargo nextest run -E 'test(xhttp)' --cargo-profile fast-test`
  - Files：`src/core/xray/xhttp.rs`、`src/shared/handlers/ops.rs`、`src/shared/handlers/xray.rs`
  - Deps：T1,T2 ｜ Size：M

- [x] T4 域名流程接入 XhttpH3 — `26e9dc6`，review Approved
  - Acceptance：`DomainFlowSource::XhttpH3`；`parse_domain_source("xhttp_h3")`；ACME 路径；`DomainReady` 传真实 source；无 match 遗漏
  - Verify：`cargo nextest run -E 'test(domain_source) | test(xhttp_domain)' --cargo-profile fast-test`
  - Files：`src/core/types.rs`、`src/shared/handlers/message.rs`、`src/shared/dispatch.rs`、`src/shared/handlers/xray.rs`
  - Deps：T3（同文件边界）｜ Size：M

## Checkpoint B

- [x] T3、T4 聚焦测试全绿
- [x] `cargo check --lib` 通过
- [x] 人工确认 source=H3 时生成分支正确（`alpn_for_source` 测试 + 最终审查）

## Phase 3 — UI & Copy

- [x] T5 入口、前置说明、结果文案 — `d7550b6` + `2fd552d`，review Approved
  - Acceptance：菜单按钮；§4.1 前置说明；继续进域名；§4.2 结果文案；三语键一致
  - Verify：`cargo nextest run -E 'test(xhttp_h3) | test(i18n)' --cargo-profile fast-test`
  - Files：`src/shared/handlers/xray.rs`、`src/resources/i18n/{zh,en,ja}.yml`
  - Deps：T3,T4 ｜ Size：M

## Checkpoint C

- [x] 三语 key 一致，无原始 key 泄漏
- [x] H2 回归全绿
- [x] H3 配置无 H2 字段污染

## Phase 4 — Verify

- [x] T6 全量质量门 — fmt/clippy/nextest 1488/doc 全过
  - `cargo fmt`
  - `cargo clippy --lib --all-features -- -D warnings`
  - `cargo nextest run --cargo-profile fast-test`
  - `cargo test --doc`
  - 手工端到端（灰云域名 + UDP 443 + 客户端导入）

## 手工端到端（合并前，需真实 VPS；本 worktree 未执行）

- [ ] 域名灰云 A/AAAA → 本机，证书已签发
- [ ] `ss -lunp | grep 443` 可见 wwps-core
- [ ] H2 同机存在时，H3 仍拿到 443/UDP
- [ ] 删除最后一个使用 443 的节点后，TCP/UDP 规则回收
