# Implementation Plan: blackhole outbound → freedom firewall block

Source spec: 无（Xray-core `infra/conf/blackhole.go` 弃用警告）

## Overview
aegis 生成/自愈的 `00_base.json` 中 `blocked` outbound 从已弃用的 `blackhole` 改为 `freedom` + `firewall: [{action:"block"}]`，对旧配置做幂等迁移。

## Task List
- [x] Task 1: `ensure_base_config` 新建配置直接生成 freedom firewall block；自愈函数迁移旧 blackhole（保留 tag）；更新/新增单测。
  - 验收：新配置无 blackhole；旧 blackhole 迁移为 freedom+firewall 且 tag 不变；幂等；direct 迁移行为不变。
  - 验证：`cargo nextest run --cargo-profile fast-test patch_base_outbounds`
  - 依赖：无
  - 文件：`rust/aegis/src/core/xray/config.rs`

### Checkpoint
- [x] `cargo fmt`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo nextest run --cargo-profile fast-test`、`cargo test --doc`
- [x] `code-review-and-quality` 自查

## Risks
| Risk | Impact | Mitigation |
|------|--------|------------|
| 旧版 Xray（如官方 26.11.9）不认识 `firewall`，会静默把 blocked 当 direct | High | 本项目服务端已运行支持 firewall 的 main 构建；不可降级到 26.11.9 及更早版本 |
