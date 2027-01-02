# ACME 预检/试跑阶段提示与失败文案设计

## 为什么做

PR #626 已让 Cloudflare 签发/续期变成「预检 → LE staging 试跑 → 生产签发」三段，但用户侧完全看不出来：

- 试跑要 30 秒量级，期间用户只看到一条「证书即将过期，正在自动续期…」，然后长时间静默；
- 预检失败、试跑失败、正式签发失败共用同一句 `domain.cert_fail`（“证书申请失败: …”），
  用户分不清是哪一步挂的，也不知道这一步根本没向 Let's Encrypt 生产下单、没消耗签发额度；
- 失败后除了 ACME-AUTH/SCOPE 会追加凭据指南，其它类型（NETWORK/TIMEOUT/DNS/UNKNOWN）
  没有任何「下一步该做什么」的指引。

## 目标 / 非目标

目标：
- 预检通过、开始试跑前，发一条进度提示；试跑通过、开始正式签发前，再发一条。
- 失败文案能看出失败在哪一阶段（绑定位 / 试跑 / 正式签发），预检与试跑失败明确写出
  「未向 Let's Encrypt 下单，未消耗签发额度」。
- 每种失败都带一句明确的下一步：凭据类指向「重新输入 API_TOKEN,ZONE_ID」，
  其余指向「稍后重新发送域名重试」。
- zh / en / ja 三语齐全。

非目标：不改预检/试跑的判定与顺序；不改状态机（`AwaitDomain`/`AwaitCredentials` 的流转不变）；
不改 Route53 路径；不新增消息编辑/撤回等交互。

## 约束

- 仅 `rust/aegis/src/core/security/acme.rs`、`rust/aegis/src/shared/handlers/message.rs`、
  `rust/aegis/src/core/i18n.rs`（key 存在性测试的列表）、
  `rust/aegis/src/resources/i18n/{zh,en,ja}.yml`。
- 「预检/试跑失败 ⇒ 0 次生产 `acme.sh` 调用」这条保证必须仍然结构性成立：
  进度回调只能在阶段之间被调用，不能在失败分支之后继续往下走。
- `AcmeFailureKind` 分类器与既有 `AcmeCommandError` 的语义不变；新增的阶段信息是附加的。
- 进度回调错误（发消息失败）不改变签发结果的处理路径。

## 做法（唯一合理方案）

**阶段事件 + 阶段错误**（`acme.rs`）：

- `AcmeStageEvent { TrialStarting, ProductionStarting }`；
- `AcmeProgress<'a> = &'a (dyn Fn(AcmeStageEvent) -> AcmeStageFuture<'a> + Send + Sync)`，
  `AcmeStageFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>`；
- `issue_cert` / `issue_cert_for_operation` 增加 `progress: Option<AcmeProgress<'_>>` 参数；
- CF 分支：预检通过 → `progress(TrialStarting).await?` → `run_staging_issue` →
  `progress(ProductionStarting).await?`；预检失败返回 `AcmeStageError{kind, Preflight}`，
  试跑失败包成 `AcmeStageError{kind, Trial}`，生产命令失败包成 `AcmeStageError{kind, Production}`；
- 新增 `AcmeFailureStage { Preflight, Trial, Production }`、`AcmeStageError { kind, stage }`
  （实现 `Display`/`Error`，`Display` = `ACME-XXX/stage`），以及
  `pub(crate) fn acme_error_kind(&anyhow::Error) -> Option<AcmeFailureKind>`（先 `AcmeStageError`
  再 `AcmeCommandError`）。

**消息层**（`message.rs`）：

- `fn acme_stage_message(event: AcmeStageEvent) -> String` →
  `TrialStarting` = `domain.cert_preflight_ok`，`ProductionStarting` = `domain.cert_trial_ok`；
- 两个调用点构造 `progress` 闭包：`Box::pin(async move { adapter.send_message(target, …).await.map(|_| ()) })`；
- `fn certificate_failure_text(error, provider, include_guidance: bool) -> String`：
  阶段标题（`cert_fail_preflight` / `cert_fail_trial` / 既有 `cert_fail`）+ 既有按 kind 的
  `localized_acme_failure`；凭据类（AUTH/SCOPE）`include_guidance` 为真时追加
  `provider_credential_guidance(provider)`，为假时追加 `domain.cert_fail_reenter_creds`；
  其余 kind 追加 `domain.cert_fail_next_step`。
  `AwaitDomain` 分支传 `include_guidance = true`，`AwaitCredentials` 分支传 `false`。

## 我的决定（需要你检查）

- 进度提示只发两条（试跑前、正式签发前），预检前不再加第三条——原来的
  `certificate_progress_message` 已经承担「正在开始」的告知。
- 没有存档凭据（跳过预检与试跑）时不发阶段进度，行为与现在一致。
- 生产阶段的失败仍然只用既有 `domain.cert_fail` 标题（不新增第三个标题 key），
  避免无谓文案扩张。
- 进度回调失败（Telegram 发不出去）按普通失败处理，不重试发送。

## 已知缺口

- 消息层两个调用点仍然没有端到端自动化测试（要跑真实 `acme.sh`），靠纯函数测试 + 部署后实测。
- 阶段进度是三条独立消息，没有编辑同一条消息以减少刷屏。
