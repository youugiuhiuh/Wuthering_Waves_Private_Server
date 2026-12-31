# XDRIVE 统一 endpoint（对齐 Xray-core v26.12.31 / #7811）

## 背景

Xray-core v26.12.31（commit `8aedd6d`，PR #7811）重构了 XDRIVE 配置：
`remote_folder` → `endpoint`（`remoteFolder` 保留为别名，两者都写必须一致）；
S3 的 `s3.endpoint` / `s3.bucket` / `s3.pathStyle` 被删除，bucket 变成顶层 `endpoint`
里的完整 bucket URL，`s3` 只剩 `region` + `prefix`。
aegis 仍按旧 schema 生成配置，升级预检（`wwps-core run -test`）因此失败：
`S3 endpoint must be an http(s) URL without credentials, query or fragment`
（旧配置的 `remoteFolder` 是文件夹名，被新核心当成 bucket URL 校验）。

## 目标（最小完整改动）

1. `S3Config { region, prefix }`；`XdriveConfig.endpoint`（serde alias `remoteFolder` 兼容旧数据）。
2. 预设构造器签名不变（仍收 bucket），内部拼 bucket URL：
   路径寻址 `{endpoint}/{bucket}`，虚拟主机寻址 `https://{bucket}.{host}`；
   folder → `s3.prefix`，bucket URL → `endpoint`。
3. `validate()` 对齐上游 `ValidateS3Config`：
   http(s)/host/userinfo/query/fragment、bucket 路径、prefix、region、secrets。
4. 订阅链接：S3 发 `endpoint`（bucket URL）+ `region` + `prefix`，不再发 `bucket`/`pathStyle`；
   非 S3 保持 `remoteFolder=`（上游仍认的别名）。
5. 不实现新 `service: "db"`（无人要求）。

## 涉及文件

- `rust/aegis/src/core/xray/xdrive.rs`（结构体、预设、validate、向导解析、单测）
- `rust/aegis/src/core/xray/config.rs`（客户端链接 + 单测）
- `rust/aegis/src/shared/handlers/message.rs`（仅断言 `s3.path_style` 的测试）
- `rust/aegis/tests/xdrive_onedrive_template_test.rs`（字段改名）

## 验证

`cargo fmt` → `cargo clippy --all-targets --all-features -- -D warnings` →
`cargo nextest run --cargo-profile fast-test` → `cargo test --doc`。
