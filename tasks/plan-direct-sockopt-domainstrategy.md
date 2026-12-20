# Implementation Plan: 迁移 freedom.domainStrategy → streamSettings.sockopt.domainStrategy

Source spec: 无（Xray-core `infra/conf/xray.go` 弃用警告）

## Overview
aegis 生成/自愈的 `00_base.json` 里 direct outbound 使用已弃用的 `settings.domainStrategy`。改为生成并迁移到 `streamSettings.sockopt.domainStrategy`，保留无 IPv6 时强制 `UseIPv4` 的语义。

## Task List

### Phase 1
- [x] Task 1: 更新 `ConfigManager::patch_direct_outbound_ipv6`，将 legacy `settings.domainStrategy` 迁移到 `streamSettings.sockopt.domainStrategy`；无 IPv6 时确保为 `UseIPv4`；`ensure_base_config` 新配置直接生成新字段。
  - 验收：新配置无 legacy 字段；旧配置迁移后无 legacy 字段且行为不变；幂等；has_ipv6=true 且无 legacy 时不动配置。
  - 验证：`cargo nextest run --cargo-profile fast-test -p aegis patch_direct_outbound`
  - 依赖：无
  - 文件：`rust/aegis/src/core/xray/config.rs`

### Checkpoint
- [x] `cargo fmt`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo nextest run --cargo-profile fast-test`、`cargo test --doc`
- [x] `code-review-and-quality` 自查

## Risks
| Risk | Impact | Mitigation |
|------|--------|------------|
| 旧配置字段残留导致警告不消失 | Low | 自愈时删除 legacy 字段并写入 sockopt |
| 误改 blackhole 导致兼容性问题 | Med | 本次不碰 blackhole（按用户范围只改 1） |
