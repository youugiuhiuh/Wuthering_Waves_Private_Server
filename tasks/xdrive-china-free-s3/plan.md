# Implementation Plan: XDRIVE 中国区新增 3 个海外免费 S3 后端

Source spec: `rust/aegis/docs/design/2026-12-03-xdrive-china-free-s3-providers-spec.md`

## Overview

在中国区 XDRIVE 菜单新增 Tigris、Filebase、IBM COS 三个免费 S3 后端。只改 aegis，不改 Xray 引擎；复用 `XdriveConfig::new_s3()`；Tigris 推荐，Filebase/IBM 标注“较慢/实验性”。

## Baseline (worktree `feat/xdrive-china-free-s3`)

- `cargo test -p aegis xdrive`: **60 passed, 0 failed**
- `cargo fmt --all --check`: **clean**
- `cargo clippy --all-targets --all-features -- -D warnings`: **pre-existing red**
  - `src/main/runtime.rs:26` `unreachable call` (BotCommands derive)
  - `Cargo.toml:42` unused dependency `goldberg`
  - 口径：**不新增** clippy 警告/错误，不顺手修基线。

## Architecture Decisions

- 3 个 provider 都走 `XdriveService::S3`，不新增枚举。
- 复用 `new_s3(endpoint, region, bucket, ak, sk, path_style, folder)`。
- `state.rs` 不改：3 个 provider 都从默认 `_ => XdriveWizardStep::Bucket` 开始。
- 只改 `xray.rs` 中国区子菜单，IR/RU/Global 不动。
- Filebase / IBM 的按钮与文案必须带“较慢/实验性”。

## Task List

### Wave 1（可并行，文件不重叠）

- [ ] Task 1：`xdrive.rs` 常量 + 构建器 + 单元测试
- [ ] Task 2：i18n 三语言按钮/步骤文案

### Wave 2（依赖 Wave 1；彼此文件不重叠）

- [ ] Task 3：`message.rs` 向导分支 + 向导测试
- [ ] Task 4：`xray.rs` 中国区菜单/首段提示 + 菜单测试

### Wave 3（串行收尾）

- [ ] Task 5：全量验证、diff 审查、提交

## Task 1：`xdrive.rs` 常量 + 构建器 + 单元测试

**Description:** 在 `rust/aegis/src/core/xray/xdrive.rs` 顶部加 3 个 endpoint 常量，并加 3 个预设构建器，内部复用 `new_s3`。先写失败测试，再实现。

**Acceptance criteria:**
- [ ] `TIGRIS_S3_ENDPOINT = "https://t3.storage.dev"`
- [ ] `FILEBASE_S3_ENDPOINT = "https://s3.filebase.io"`
- [ ] `IBM_COS_S3_ENDPOINT = "https://s3.ap.cloud-object-storage.appdomain.cloud"`
- [ ] `new_tigris(bucket, ak, sk, folder)`：region `auto`，path_style `false`
- [ ] `new_filebase(...)`：region `auto`，path_style `true`
- [ ] `new_ibm_cos(...)`：region `ap`，path_style `true`
- [ ] 三个构建器都调用 `validate()` 通过
- [ ] Tigris 点号桶名自动回退 `path_style = true`
- [ ] 不修改其他文件

**Verification:**
- [ ] 先跑新增测试确认 RED
- [ ] 实现后 `cargo test -p aegis xdrive` GREEN
- [ ] `cargo fmt --all --check` 通过

**Dependencies:** None

**Files likely touched:**
- `rust/aegis/src/core/xray/xdrive.rs`

**Estimated scope:** Small (1 file)

---

## Task 2：i18n 三语言按钮/步骤文案

**Description:** 在 `zh.yml` / `en.yml` / `ja.yml` 增加 3 个按钮、9 个步骤提示，并更新 `xdrive_region_cn`。Filebase / IBM 明确写“较慢/实验性”。

**Acceptance criteria:**
- [ ] 新增 key：`xdrive_btn_tigris`、`xdrive_btn_filebase`、`xdrive_btn_ibm`
- [ ] 新增 key：`xdrive_guide_tigris_step1..3`、`xdrive_guide_filebase_step1..3`、`xdrive_guide_ibm_step1..3`
- [ ] 更新 `xdrive_region_cn`，不再写死旧列表
- [ ] 三语言 key 都存在且非空
- [ ] Filebase / IBM 文案含“较慢/实验性”语义
- [ ] 不修改 `.rs` 文件

**Verification:**
- [ ] `python3` 读取三份 YAML，确认 key 集合一致
- [ ] 目测中文/英文/日文无空值

**Dependencies:** None

**Files likely touched:**
- `rust/aegis/src/resources/i18n/zh.yml`
- `rust/aegis/src/resources/i18n/en.yml`
- `rust/aegis/src/resources/i18n/ja.yml`

**Estimated scope:** Small (3 files, text only)

---

## Task 3：`message.rs` 向导分支 + 向导测试

**Description:** 在 `XdriveWizardStep::Bucket` / `AccessKey` / `SecretKey` 三个 match 中增加 3 个 provider 的分支，最终调用 Task 1 的构建器。补向导流程测试。

**Acceptance criteria:**
- [ ] Bucket 后提示：Tigris/Filebase/IBM 各自 step2
- [ ] AccessKey 后提示：各自 step3
- [ ] SecretKey 后构建：`new_tigris` / `new_filebase` / `new_ibm_cos`
- [ ] 测试覆盖 3 个 provider 的完整流程，断言 endpoint/region/path_style
- [ ] 不修改其他文件

**Verification:**
- [ ] 先跑新增测试确认 RED
- [ ] 实现后 `cargo test -p aegis xdrive` GREEN
- [ ] `cargo fmt --all --check` 通过

**Dependencies:** Task 1

**Files likely touched:**
- `rust/aegis/src/shared/handlers/message.rs`

**Estimated scope:** Medium (1 file, but tests)

---

## Task 4：`xray.rs` 中国区菜单/首段提示 + 菜单测试

**Description:** 在 `handle_xdrive_region_submenu` 的 `"cn"` 分支加 3 个按钮；在 `handle_xdrive_provider_prompt` 加 3 个 step1 文案。补菜单/i18n 测试。

**Acceptance criteria:**
- [ ] 中国区子菜单含 `u_xdrive_p:tigris`、`u_xdrive_p:filebase`、`u_xdrive_p:ibm`
- [ ] 3 个按钮文案分别在 `zh/en/ja` 非空
- [ ] `handle_xdrive_provider_prompt` 能为 3 个 provider 返回 step1
- [ ] 不修改其他文件

**Verification:**
- [ ] 先跑新增测试确认 RED
- [ ] 实现后 `cargo test -p aegis xray` GREEN
- [ ] `cargo fmt --all --check` 通过

**Dependencies:** Task 1, Task 2

**Files likely touched:**
- `rust/aegis/src/shared/handlers/xray.rs`

**Estimated scope:** Small (1 file)

---

## Task 5：全量验证、diff 审查、提交

**Description:** 跑 fmt/clippy/测试，确认没有新增 clippy 报警；按 ≤200 行/提交拆分；提交 spec、代码、i18n。

**Acceptance criteria:**
- [ ] `cargo fmt --all --check` 通过
- [ ] `cargo clippy --all-targets --all-features -- -D warnings` 不新增错误/警告（基线仍红）
- [ ] `cargo test -p aegis xdrive` 通过
- [ ] `cargo test -p aegis xray` 通过
- [ ] `cargo nextest run -p aegis`（或 `cargo test -p aegis`）通过
- [ ] 每个提交 ≤200 行 patch
- [ ] 提交信息符合仓库风格

**Verification:**
- [ ] 记录命令与结果
- [ ] `git diff --stat` 审查
- [ ] 代码审查（`code-review-and-quality`）

**Dependencies:** Task 1-4

**Files likely touched:** none (除非修失败)

**Estimated scope:** Small

---

## Parallelization

| Wave | Tasks | 并发安全 |
|---|---|---|
| 1 | Task 1 + Task 2 | `xdrive.rs` vs 3 个 yml，不重叠 |
| 2 | Task 3 + Task 4 | `message.rs` vs `xray.rs`，不重叠 |
| 3 | Task 5 | 串行 |

## Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Xray 手写 SigV4 与 Filebase `auto` / IBM `ap` 不兼容 | Med | 真实账号手动验证；失败则回退“自定义 S3”，不阻塞 Tigris |
| 三份 i18n key 不一致 | High | Task 2 用脚本比对 key 集合；Task 4 测试三语言非空 |
| `message.rs` 分支漏掉导致走到自定义 S3 | High | Task 3 测试断言 endpoint/region/path_style |
| clippy 基线已红，误判新问题 | Med | 只对比“新增”警告；不修基线 |
| diff 超过 200 行 | Low | 按 Wave/文件拆提交 |

## Open Questions

- Filebase / IBM 按钮文案最终用“较慢”还是“实验性”；当前 spec 两者都写。
- IBM `ap` + region=`ap` 的真实 SigV4 兼容性需要账号实测。
