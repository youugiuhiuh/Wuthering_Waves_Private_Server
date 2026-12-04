# Implementation Plan: XHTTP TLS H3 — 有域名流程内选择 H2/H3

Source spec: `rust/aegis/docs/design/2026-12-04-xhttp-tls-h3-alpn-choice-delta.md`
Branch: `feat/xhttp-h3-alpn-choice`（基于 `origin/main` a5a8271）

## Overview

把 H3 从独立菜单移入 `XHTTP 批量备份 → 有域名` 与 `一键部署 → 有域名`，用户先选 H2/H3；修复结果报告被 60 秒删除的问题。不自动生成两套。

## Architecture Decisions

- H2/H3 选择通过回调 `u_xhttp_tls_alpn:<flow>:h2|h3` 传递；H3 继续用 notice + `u_xhttp_h3_begin:<flow>`。
- `DomainFlowSource` 增加 `OneClickH3`；`XhttpH3` 继续服务批量流程。`XhttpDeployMode` 不变。
- `run_one_click` 增加 `alpn: XhttpAlpn` 参数；Reality 分支忽略。
- 报告保留：敏感链接仍 60 秒删除，结果报告不加入删除列表。
- 不新增 `Proto`，不改生成器。

## Task List

## Task 1: 一键部署 H3 流程 plumbing

**Description:** 新增 `DomainFlowSource::OneClickH3`，让 `OneClickH3` 走与 `OneClick` 相同的 ACME 路径；`run_one_click` 增加 `alpn: XhttpAlpn` 参数，TLS 分支按 alpn 生成并对 H3 使用 `xray.xhttp_h3_done`；`dispatch.rs` 的 `DomainReady` 把 OneClick/OneClickH3 分别映射到 H2/H3。更新 Reality 调用点传 H2。

**Acceptance criteria:**
- [ ] `DomainFlowSource::OneClickH3` 存在，所有穷举 match 补齐
- [ ] `message.rs` 把 `OneClickH3` 纳入 ACME 路径（与 `OneClick` 相同）
- [ ] `run_one_click(..., alpn)`；Reality 分支忽略 alpn；TLS H2/H3 各自生成
- [ ] `DomainReady { source: OneClickH3 }` 传 H3；`OneClick` 传 H2
- [ ] H3 成功文案用 `xray.xhttp_h3_done`，H2 保持 `ops.deploy_created_xhttp_tls`
- [ ] `cargo check --lib` 通过

**Verification:**
- [ ] `cargo nextest run -E 'test(acme_sources) | test(one_click)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** None
**Files likely touched:** `src/core/types.rs`, `src/shared/handlers/message.rs`, `src/shared/dispatch.rs`, `src/shared/handlers/ops.rs`, `src/shared/handlers/xray.rs`（Reality 调用点）
**Estimated scope:** Medium (5 files)

## Task 2: H2/H3 选择 UI、文案与报告保留

**Description:** 删除批量菜单的独立 H3 按钮；`xhttp_domain_yes:standalone|one_click` 改为显示 H2/H3 选择；H2 进入原域名流程，H3 显示 notice 后进入 `XhttpH3`/`OneClickH3`；notice/begin 回调带 flow 上下文；`run_standalone_xhttp_tls` 只把敏感链接加入 60 秒删除列表，结果报告保留。新增三语 ALPN 文案，删除 `xray.batch_xhttp_h3`。

**Acceptance criteria:**
- [ ] 批量菜单不含独立 H3 入口
- [ ] 两条「有域名」流程先显示 H2/H3 选择
- [ ] H2 选择进入原域名输入；H3 选择先显示灰云/UDP 说明，再进入域名输入
- [ ] H3 notice 的返回回到对应的 H2/H3 选择
- [ ] 结果报告不再自动删除；敏感链接仍 60 秒删除
- [ ] zh/en/ja 键一致，新增键可渲染
- [ ] 一键部署「无域名」与 XHTTP「无域名」不变

**Verification:**
- [ ] `cargo nextest run -E 'test(xhttp_h3) | test(domain_yes) | test(i18n)' --cargo-profile fast-test`
- [ ] `cargo check --lib`

**Dependencies:** Task 1（共享 `xray.rs`）
**Files likely touched:** `src/shared/handlers/xray.rs`, `src/resources/i18n/{zh,en,ja}.yml`
**Estimated scope:** Medium (4 files)

## Task 3: 全量质量门

**Description:** 运行完整质量门并修复本分支引入的问题。

**Acceptance criteria:**
- [ ] `cargo fmt --check` 无 diff
- [ ] `cargo clippy --lib --all-features -- -D warnings` 通过（不新增基线告警）
- [ ] `cargo nextest run --cargo-profile fast-test` 全绿
- [ ] `cargo test --doc` 通过

**Dependencies:** Task 1–2
**Files likely touched:** 无
**Estimated scope:** Small

## Checkpoints

| After | Gate |
|---|---|
| Task 1 | OneClickH3 流程贯通；`cargo check --lib` |
| Task 2 | 两个入口都可选 H2/H3；报告保留；三语一致 |
| Task 3 | 可合并 |

## Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| `OneClickH3` 新变体导致 match 遗漏 | Med | 以编译器错误为清单 |
| `run_one_click` 签名改动遗漏调用点 | Med | `cargo check --lib` + grep 全部调用 |
| H3 notice 返回目标错流 | Low | notice/begin 回调带 `standalone`/`one_click` 后缀 |
| 报告删除逻辑误删结果 | High | 只把 links 消息 ID 加入删除列表；代码审查确认 |
| 一键部署 H2 行为回归 | High | H2 继续 `ops.deploy_created_xhttp_tls`；聚焦测试 |
