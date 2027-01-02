# ACME 阶段提示与失败文案 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 Bot 用户看见「预检通过 → 试跑中」「试跑通过 → 正式签发中」两条进度，并在失败时知道失败发生在哪一阶段、有没有消耗 LE 生产额度、下一步做什么。

**Architecture:** `acme.rs` 增加阶段事件（进度回调）与阶段错误（`AcmeStageError{kind, stage}`）；`message.rs` 用回调发进度、按阶段选标题、按 kind 追加下一步提示；6 个新 i18n key 写进 zh/en/ja 三个 yml 并加入 key 存在性测试列表。

**Tech Stack:** Rust 2024，`std::future::Future` + `std::pin::Pin`（无需新依赖），`rust-i18n` 的 `t!`，`anyhow`。

**Spec:** `docs/superpowers/specs/2027-01-02-acme-stage-hints-design.md`

## Global Constraints

- 只改这些文件：`rust/aegis/src/core/security/acme.rs`、`rust/aegis/src/shared/handlers/message.rs`、`rust/aegis/src/core/i18n.rs`（仅 `domain_translation_keys_exist` 的 key 列表）、`rust/aegis/src/resources/i18n/{zh,en,ja}.yml`。
- 预检/试跑失败必须仍返回 `Err` 且**先于**任何生产 `--issue`/`--renew` 命令；进度回调只能在预检通过之后、试跑通过之后调用。
- `AcmeFailureKind` 判定逻辑与现有 `AcmeCommandError` 语义不变；新增阶段信息是附加层。
- 新 key 名固定为：`domain.cert_preflight_ok`、`domain.cert_trial_ok`、`domain.cert_fail_preflight`、`domain.cert_fail_trial`、`domain.cert_fail_next_step`、`domain.cert_fail_reenter_creds`。
- 新文案（verbatim）：
  - zh：`凭据校验通过，正在 Let's Encrypt 测试环境试跑...` / `试跑通过，正在正式签发...` / `凭据预检失败（未向 Let's Encrypt 下单，未消耗签发额度）: %{0}` / `测试环境试跑失败（未向 Let's Encrypt 下单，未消耗签发额度）: %{0}` / `下一步：请稍后重新发送域名重试。` / `下一步：请按上述格式重新输入 API_TOKEN,ZONE_ID。`
  - en：`Credentials verified, running a Let's Encrypt staging dry-run...` / `Staging dry-run passed, issuing the production certificate...` / `Credential preflight failed (no order placed with Let's Encrypt, no issuance quota consumed): %{0}` / `Let's Encrypt staging dry-run failed (no order placed with Let's Encrypt, no issuance quota consumed): %{0}` / `Next step: resend the domain later to retry.` / `Next step: re-enter API_TOKEN,ZONE_ID in the format above.`
  - ja：`認証情報の確認に成功しました。Let's Encrypt ステージング環境でテスト発行を実行中...` / `ステージング検証に成功しました。本番証明書を発行中...` / `認証情報の事前確認に失敗しました（Let's Encrypt への注文なし、発行クォータ未消費）: %{0}` / `ステージング環境のテスト発行に失敗しました（Let's Encrypt への注文なし、発行クォータ未消費）: %{0}` / `次の手順：しばらくしてからドメインを再送して再試行してください。` / `次の手順：上記の形式で API_TOKEN,ZONE_ID を再入力してください。`
- 不新增依赖（用 `std::future::Future`/`std::pin::Pin`，不要引入 `futures` crate）。
- 每个 task 提交前：`cargo fmt`、`cargo clippy --offline --lib --tests`、相关 `cargo test --offline --lib`；全量 `cargo test --offline --lib` 里已知既有失败 `core::sni::selector::tests::t4_drawing_does_not_write_state_file` 不算回归。

## Review Focus

1. 进度回调的调用位置：必须在预检通过后、`run_staging_issue` 之前，和试跑通过后、生产 `execute_acme_sequence` 之前；漏调/错序会让用户看到错阶段。→ Task 1 用可注入假 `progress` 的测试（把 CF 分支拆出纯编排函数或在无凭据路径断言不调用）至少钉住「无凭据时不发事件」。
2. 回调失败不得吞掉也不得继续：`progress(...).await?` 的错误要向上传播。→ Task 1 测试回调返回 `Err` 时 `Err` 传出。
3. `certificate_failure_text` 的三种阶段标题 + 两类下一步必须全覆盖：Preflight/Trial/Production/无阶段，凭据类/非凭据类。→ Task 2 表驱动测试。
4. 新 key 必须在 zh/en/ja 同时存在，否则 `domain_translation_keys_exist` 或运行时 `t!` 缺 key。→ Task 2 把 6 个 key 加进 `core/i18n.rs` 列表并跑该测试。
5. `AwaitDomain` 分支仍要在凭据类失败后追加 `provider_credential_guidance(provider)`（不能因为新文案把旧指南丢掉）。→ Task 2 测试 `include_guidance=true` 时文本含凭据指南、`false` 时含 `cert_fail_reenter_creds`。

---

### Task 1: 阶段事件与阶段错误（acme.rs）

**Files:**
- Modify: `rust/aegis/src/core/security/acme.rs`
- Test: 同文件 `mod tests`

**Interfaces:**
- Produces:
  - `pub(crate) enum AcmeStageEvent { TrialStarting, ProductionStarting }`（`Debug, Clone, Copy, PartialEq, Eq`）
  - `pub(crate) enum AcmeFailureStage { Preflight, Trial, Production }`（同上 derive）
  - `pub(crate) struct AcmeStageError { kind: AcmeFailureKind, stage: AcmeFailureStage }`，方法 `new(kind, stage)`、`kind() -> AcmeFailureKind`、`stage() -> AcmeFailureStage`，实现 `fmt::Display`（输出 `format!("{}/{}", kind.code, stage_label)`，label 为 `preflight`/`trial`/`production`）与 `std::error::Error`
  - `pub(crate) type AcmeStageFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;`
  - `pub(crate) type AcmeProgress<'a> = &'a (dyn Fn(AcmeStageEvent) -> AcmeStageFuture<'a> + Send + Sync);`
  - `pub(crate) fn acme_error_kind(error: &anyhow::Error) -> Option<AcmeFailureKind>`（先 `AcmeStageError`，再 `AcmeCommandError`）
  - 签名变更：`AcmeManager::issue_cert(domain, provider, credentials: Option<(&str, &str)>, progress: Option<AcmeProgress<'_>>) -> Result<CertPaths>`；`AcmeManager::issue_cert_for_operation(domain, provider, credentials, operation, progress: Option<AcmeProgress<'_>>) -> Result<CertPaths>`
- Consumes（改动前已存在）：`AcmeFailureKind`、`AcmeCommandError::new/kind`、`cloudflare_zone_probe`、`run_staging_issue`、`execute_acme_sequence`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn stage_error_keeps_kind_and_reports_stage() {
    let staged: anyhow::Error =
        AcmeStageError::new(AcmeFailureKind::Authentication, AcmeFailureStage::Preflight).into();
    assert_eq!(acme_error_kind(&staged), Some(AcmeFailureKind::Authentication));
    assert_eq!(
        staged.downcast_ref::<AcmeStageError>().map(|e| e.stage()),
        Some(AcmeFailureStage::Preflight)
    );
    let plain: anyhow::Error = AcmeCommandError::new(AcmeFailureKind::Scope).into();
    assert_eq!(acme_error_kind(&plain), Some(AcmeFailureKind::Scope));
    assert_eq!(acme_error_kind(&anyhow::anyhow!("boom")), None);
    assert!(staged.to_string().contains("preflight"));
}
```

- [ ] **Step 2: 跑红**：`cd rust/aegis && cargo test --offline --lib stage_error_keeps_kind_and_reports_stage` → 编译失败（未定义类型）。

- [ ] **Step 3: 实现**

- 在 `acme.rs` 顶部加 `use std::future::Future; use std::pin::Pin;`（若已有 `std::fmt` 复用 `fmt`）。
- 按 Interfaces 定义两个枚举、`AcmeStageError`（带 `Display`/`Error`）、两个 type alias、`acme_error_kind`。
- 私有助手：`fn stage_error(stage: AcmeFailureStage, error: anyhow::Error) -> anyhow::Error` ——
  `let kind = acme_error_kind(&error).unwrap_or(AcmeFailureKind::Unknown); AcmeStageError::new(kind, stage).into()`。
- 改 `issue_cert_for_operation` 的 CF 分支：
  ```rust
  if let Some((token, zone_id)) = credentials {
      if let Some(kind) = cloudflare_zone_probe(CLOUDFLARE_API_BASE, &token, &zone_id).await {
          return Err(AcmeStageError::new(kind, AcmeFailureStage::Preflight).into());
      }
      if let Some(progress) = progress {
          progress(AcmeStageEvent::TrialStarting).await?;
      }
      run_staging_issue(&domain, &token, &zone_id)
          .await
          .map_err(|error| stage_error(AcmeFailureStage::Trial, error))?;
      if let Some(progress) = progress {
          progress(AcmeStageEvent::ProductionStarting).await?;
      }
  }
  ```
- 生产命令失败带阶段：`command_result.map_err(|error| stage_error(AcmeFailureStage::Production, error))?;`
  以及结尾 `bail!("ACME command produced invalid certificate material")` 改为
  `return Err(stage_error(AcmeFailureStage::Production, anyhow::anyhow!("ACME command produced invalid certificate material")));`
- `issue_cert` 把新参数透传给 `issue_cert_for_operation`。
- 更新现有对 `issue_cert_for_operation` / `issue_cert` 的调用（`shared/handlers/message.rs` 两处先传 `None`，Task 2 会改为真实回调）与 `mod tests` 里的调用点。

- [ ] **Step 4: 跑绿**：`cargo test --offline --lib stage_error_keeps_kind_and_reports_stage` → 1 passed；`cargo test --offline --lib` 全量（除既有 SNI 失败）；`cargo clippy --offline --lib --tests` 无新 warning。

- [ ] **Step 5: Commit**（branch `acme-cert-hints`，不 push）

```bash
git add rust/aegis/src/core/security/acme.rs rust/aegis/src/shared/handlers/message.rs
git commit -m "feat(acme): add stage events and stage-tagged failures"
```

---

### Task 2: 进度消息、阶段标题、下一步提示 + i18n（message.rs / yml / i18n.rs）

**Files:**
- Modify: `rust/aegis/src/shared/handlers/message.rs`、`rust/aegis/src/core/i18n.rs`、`rust/aegis/src/resources/i18n/{zh,en,ja}.yml`

**Interfaces:**
- Consumes（Task 1 产出）：`AcmeStageEvent`、`AcmeFailureStage`、`AcmeStageError`、`AcmeProgress`、`AcmeStageFuture`、`acme_error_kind`
- Produces（message.rs 内）：
  - `fn acme_stage_message(event: AcmeStageEvent) -> String`
  - `fn certificate_failure_text(error: &anyhow::Error, provider: DnsProvider, include_guidance: bool) -> String`

- [ ] **Step 1: 写失败测试**（message.rs `mod tests`，与既有 `localized_acme_failure` 同类测试放一起）

```rust
#[test]
fn certificate_failure_text_names_stage_and_next_step() {
    let provider = DnsProvider::Cloudflare;
    let preflight: anyhow::Error =
        AcmeStageError::new(AcmeFailureKind::Authentication, AcmeFailureStage::Preflight).into();
    let text = certificate_failure_text(&preflight, provider, true);
    assert!(text.contains(&t!("domain.cert_fail_preflight", "0" => localized_acme_failure(&preflight)).to_string()));
    assert!(text.contains(&provider_credential_guidance(provider)));

    let trial: anyhow::Error =
        AcmeStageError::new(AcmeFailureKind::Dns, AcmeFailureStage::Trial).into();
    let text = certificate_failure_text(&trial, provider, false);
    assert!(text.contains("ACME-DNS"));
    assert!(text.contains(&t!("domain.cert_fail_next_step").to_string()));

    let credential_trial: anyhow::Error =
        AcmeStageError::new(AcmeFailureKind::Scope, AcmeFailureStage::Trial).into();
    let text = certificate_failure_text(&credential_trial, provider, false);
    assert!(text.contains(&t!("domain.cert_fail_reenter_creds").to_string()));

    let production: anyhow::Error =
        AcmeStageError::new(AcmeFailureKind::Network, AcmeFailureStage::Production).into();
    let text = certificate_failure_text(&production, provider, false);
    assert!(text.contains(&t!("domain.cert_fail", "0" => localized_acme_failure(&production)).to_string()));
}

#[test]
fn acme_stage_messages_use_progress_keys() {
    assert_eq!(
        acme_stage_message(AcmeStageEvent::TrialStarting),
        t!("domain.cert_preflight_ok").to_string()
    );
    assert_eq!(
        acme_stage_message(AcmeStageEvent::ProductionStarting),
        t!("domain.cert_trial_ok").to_string()
    );
}
```

- [ ] **Step 2: 跑红**：`cargo test --offline --lib certificate_failure_text_names_stage_and_next_step`（未定义函数 / 缺 key）。

- [ ] **Step 3: 实现**

1. `resources/i18n/{zh,en,ja}.yml`：在 `domain:` 段（`cert_fail:` 附近）按 Global Constraints 的 verbatim 文案新增 6 个 key。
2. `rust/aegis/src/core/i18n.rs`：把 6 个 key（`"domain.cert_preflight_ok"` 等）加入 `domain_translation_keys_exist` 的 `keys` 数组。
3. `message.rs`：
   - `acme_failure_kind(error)` 改为委托 `crate::core::security::acme::acme_error_kind(error)`（保持 `localized_acme_failure` 行为不变：拿 kind 选 kind 文案）。
   - 新增 `fn acme_stage_message(event: AcmeStageEvent) -> String`（按 Interfaces）。
   - 新增 `fn certificate_failure_text(error: &anyhow::Error, provider: DnsProvider, include_guidance: bool) -> String`：
     - kind 句子 = 既有 `localized_acme_failure(error)`；
     - 标题 = `AcmeStageError::stage()` 为 `Preflight` → `t!("domain.cert_fail_preflight", "0" => 句子)`；`Trial` → `t!("domain.cert_fail_trial", "0" => 句子)`；其他（含 `Production`/无阶段）→ `t!("domain.cert_fail", "0" => 句子)`；
     - 末尾追加一段（`\n\n` 分隔）：`needs_credential_reentry(error)` 时，`include_guidance` 为真追加 `provider_credential_guidance(provider)`，否则追加 `t!("domain.cert_fail_reenter_creds")`；否则追加 `t!("domain.cert_fail_next_step")`。
   - 两个调用点改为构造回调并发进度：
     - `AwaitDomain` 分支（`issue_cert_for_operation` 调用处）：`progress` 闭包捕获 `adapter`/`target`，`Box::pin(async move { adapter.send_message(target, MessageContent { text: acme_stage_message(event), markup: None }).await.map(|_| ()) })`；`Err(e)` 分支发 `certificate_failure_text(&e, provider, true)`，状态转移逻辑不变（`needs_credential_reentry(&e)` 决定 `AwaitCredentials(provider)` 还是 `AwaitDomain`）。
     - `AwaitCredentials(selected_provider)` 分支（`issue_cert` 调用处）：同样回调；`Err(e)` 分支发 `certificate_failure_text(&e, selected_provider, false)`，状态转移不变。
   - 移除现在在 `Err` 分支里手写的 `t!("domain.cert_fail", "0" => localized_acme_failure(&e))` 与 `provider_credential_guidance` 拼接（已并入 `certificate_failure_text`）。

- [ ] **Step 4: 跑绿**：
  `cargo test --offline --lib certificate_failure_text_names_stage_and_next_step`
  `cargo test --offline --lib acme_stage_messages_use_progress_keys`
  `cargo test --offline --lib domain_translation_keys_exist`
  各 1 passed；全量 `cargo test --offline --lib`（除既有 SNI 失败）；`cargo clippy --offline --lib --tests` 无新 warning。

- [ ] **Step 5: Commit**

```bash
git add rust/aegis/src/shared/handlers/message.rs rust/aegis/src/core/i18n.rs rust/aegis/src/resources/i18n/zh.yml rust/aegis/src/resources/i18n/en.yml rust/aegis/src/resources/i18n/ja.yml
git commit -m "feat(bot): show acme preflight/staging progress and stage-specific failure hints"
```

---

## 部署与验证（代码合并后）

- `cargo build --release --target x86_64-unknown-linux-gnu`（`RUSTFLAGS="--remap-path-prefix $ROOT=/project -C target-cpu=generic"`），备份旧 `/etc/wwps/aegis/aegis` 后替换并 `systemctl restart wwps-aegis`，跑 `server-acceptance.sh` smoke。
- 真实回归：Bot 里输入域名 + 一份失效 `API_TOKEN,ZONE_ID`，应看到「凭据预检失败（未向 Let's Encrypt 下单…）…下一步：请按上述格式重新输入 API_TOKEN,ZONE_ID」，且 LE 无新 failed authorization；再输入有效凭据，应依次出现「凭据校验通过，正在…试跑」「试跑通过，正在正式签发」两条进度。
