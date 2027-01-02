# ACME Cloudflare 预检 + LE staging 试跑 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `acme.sh` 真正向 Let's Encrypt 生产环境下单之前，先用一次 Cloudflare 只读 API 预检和一次 LE staging 端到端试跑拦住凭据/DNS 问题，使失败尝试的 LE 生产额度消耗为 0。

**Architecture:** 所有改动集中在 `rust/aegis/src/core/security/acme.rs`（预检判定 / 探针 / staging 参数 / `issue_cert_for_operation` 接线）与 `rust/aegis/src/core/paths.rs`（新增 staging 配置家目录常量）。失败一律返回已有的 `AcmeCommandError`，消息层不改。

**Tech Stack:** Rust 2024 / `reqwest`（`rustls-no-provider`）/ `serde_json` / `tokio::process::Command` / acme.sh 3.1.7 / Cloudflare API v4。

**Spec:** `docs/superpowers/specs/2027-01-02-acme-cloudflare-preflight-design.md`

## Global Constraints

- 本期只做 Cloudflare（`DnsProvider::Cloudflare`）；Route53 一律跳过预检与试跑。
- acme.sh 相关值：`ACME_SERVER = "letsencrypt"`（生产）、staging 用 `--server letsencrypt_test`；`acme::HOME = "/root/.acme.sh"`；staging 配置家目录 `"/root/.acme.sh-staging"`。
- 生产命令超时保持 `COMMAND_TIMEOUT = 120s`；staging 超时 300s；预检 HTTP 超时 10s。
- 凭据环境变量名只能用 `DnsProvider::Cloudflare.credential_names()` 的 `("CF_Token", "CF_Zone_ID")`。
- 不新增 i18n key；`localized_acme_failure` / `needs_credential_reentry` 不改。
- `reqwest` 客户端必须在 `install_crypto_provider()` 之后构建（测试里要显式调用）。
- 每次提交前：`cargo fmt`、`cargo clippy --offline --lib --tests`、相关 `cargo test --offline --lib`。

## Review Focus

1. 预检 HTTP 真实调用（URL 拼接、`Authorization: Bearer` 头）：拼错会变成"永远通过"或"永远 403 把用户锁在凭据步骤"。→ Task 1 的本地假 HTTP 服务器测试钉住请求行与头。
2. 续期时域名 conf 读不到 `CF_Token`/`CF_Zone_ID`：必须跳过预检而不是 panic 或返回错误。→ Task 2 的 `stored_cloudflare_credentials_at` 空 conf 测试。
3. staging 里已有同域名 conf 时 `--issue` 会 "Domains not changed. Skipping… Add '--force'"（仅当 staging 里已成功签发、`Le_NextRenewTime` 已写入；失败过的域名重跑不会 skip，2027-01-02 实测）：漏 `--force` 会让 staging 在成功过一次后永远"成功"。→ Task 3 的参数测试断言包含 `--force`。
4. staging 状态不许污染生产 acme.sh 域名状态（`Le_*` 字段）：`--home` 与 `--config-home` 必须分离。→ Task 3 参数测试断言两者不同且分别等于 `/root/.acme.sh` 与 `/root/.acme.sh-staging`。
5. 预检返回 429/5xx 不能当成凭据错误（否则让用户白改 token）。→ Task 1 分类测试断言 429/502 → `AcmeFailureKind::Network`。

---

### Task 1: Cloudflare 预检判定与探针

**Files:**
- Modify: `rust/aegis/src/core/security/acme.rs`
- Test: 同文件 `mod tests`

**Interfaces:**
- Produces:
  - `const CLOUDFLARE_API_BASE: &str = "https://api.cloudflare.com/client/v4";`
  - `const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);`
  - `fn cloudflare_preflight_kind(status: u16, body: &str) -> Option<AcmeFailureKind>` — `None` 表示通过；`Some(kind)` 表示预检失败
  - `async fn cloudflare_zone_probe(base_url: &str, token: &str, zone_id: &str) -> Option<AcmeFailureKind>` — 真实发起 `GET {base_url}/zones/{zone_id}`，`Authorization: Bearer {token}`

- [ ] **Step 1: 写失败测试**（追加到 `mod tests`）

```rust
#[test]
fn cloudflare_preflight_classifies_zone_probe_results() {
    let cases = [
        (200, r#"{"success":true,"errors":[],"result":{"id":"z"}}"#, None),
        (403, r#"{"success":false,"errors":[{"code":9109,"message":"Invalid access token"}]}"#, Some(AcmeFailureKind::Authentication)),
        (200, r#"{"success":false,"errors":[{"code":1000,"message":"Invalid API Token"}]}"#, Some(AcmeFailureKind::Authentication)),
        // 2027-01-02 服务器实测：token 有效但 zone 不在其 scope 内时 CF 返回 400 + 1001。
        (400, r#"{"success":false,"errors":[{"code":1001,"message":"Invalid zone identifier"}]}"#, Some(AcmeFailureKind::Scope)),
        (200, r#"{"success":false,"errors":[{"code":7003,"message":"No route for the URI"}]}"#, Some(AcmeFailureKind::Scope)),
        (429, r#"{"success":false,"errors":[]}"#, Some(AcmeFailureKind::Network)),
        (502, "bad gateway", Some(AcmeFailureKind::Network)),
    ];
    for (status, body, expected) in cases {
        assert_eq!(cloudflare_preflight_kind(status, body), expected);
    }
}

#[tokio::test]
async fn cloudflare_zone_probe_sends_bearer_token_to_zone_endpoint() {
    crate::bootstrap::install_crypto_provider();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = r#"{"success":true,"errors":[],"result":{"id":"zone-id"}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.ok();
        request
    });
    let base = format!("http://{addr}/client/v4");
    let kind = cloudflare_zone_probe(&base, "test-token", "zone-id").await;
    let request = server.await.unwrap();
    assert_eq!(kind, None);
    assert!(request.starts_with("GET /client/v4/zones/zone-id HTTP/1.1"), "{request}");
    assert!(request.to_ascii_lowercase().contains("authorization: bearer test-token"), "{request}");
}
```

- [ ] **Step 2: 跑测试确认红**：`cd rust/aegis && cargo test --offline --lib cloudflare_` → 报 `cannot find function cloudflare_preflight_kind`。

- [ ] **Step 3: 实现**（`acme.rs`，放在 `classify_acme_failure` 附近）

- `cloudflare_preflight_kind`：先用 `serde_json::from_str::<serde_json::Value>(body)` 取 `success`/`errors[0].code`。判定顺序：非 2xx 或解析失败 → `Network`（但 4xx 且能解析 `success == false` 走下面分支）；`success == true` → `None`；`code ∈ {9109, 1000}` 或 message 含 `invalid access token`/`invalid api token` → `Authentication`；其余 → `Scope`。429/5xx 先判为 `Network`（在凭据分支之前）。
- `cloudflare_zone_probe`：`reqwest::Client::builder().timeout(PREFLIGHT_TIMEOUT).build()`，`GET {base_url}/zones/{zone_id}` + `.bearer_auth(token)`；`send()` 出错或读 body 出错 → `Some(Network)`；否则 `cloudflare_preflight_kind(status.as_u16(), &body)`。
- 测试里需要 `use tokio::io::{AsyncReadExt, AsyncWriteExt};`（若未在 tests 模块导入）。

- [ ] **Step 4: 跑测试确认绿**：`cargo test --offline --lib cloudflare_` → 2 passed。

- [ ] **Step 5: Commit**

```bash
git add rust/aegis/src/core/security/acme.rs
git commit -m "feat(acme): add cloudflare zone preflight probe"
```

---

### Task 2: 存档凭据读取 + 预检接入签发/续期

**Files:**
- Modify: `rust/aegis/src/core/security/acme.rs`

**Interfaces:**
- Consumes: Task 1 的 `CLOUDFLARE_API_BASE`、`cloudflare_zone_probe`
- Produces:
  - `fn stored_cloudflare_credentials_at(domain: &str, acme_home: &Path) -> Option<(String, String)>` — 读 `ecc_domain_config_path_at(domain, acme_home)`，用 `assignment_value` 取 `CF_Token` 与 `CF_Zone_ID`，任一为空返回 `None`
  - `fn stored_cloudflare_credentials(domain: &str) -> Option<(String, String)>` — 传 `Path::new(acme::HOME)`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn stored_cloudflare_credentials_reads_domain_config() {
    let dir = tempfile::tempdir().unwrap();
    let domain_dir = dir.path().join("example.com_ecc");
    std::fs::create_dir_all(&domain_dir).unwrap();
    std::fs::write(
        domain_dir.join("example.com.conf"),
        "Le_Domain='example.com'\nCF_Token='tok'\nCF_Zone_ID='zone'\n",
    )
    .unwrap();
    assert_eq!(
        stored_cloudflare_credentials_at("example.com", dir.path()),
        Some(("tok".to_string(), "zone".to_string()))
    );
    assert_eq!(stored_cloudflare_credentials_at("other.com", dir.path()), None);
}
```

（`ecc_domain_config_path_at` 的文件名规则若不叫 `example.com.conf`，以该函数实际返回的路径为准写文件。）

- [ ] **Step 2: 跑测试确认红**：`cargo test --offline --lib stored_cloudflare_credentials` → 未定义。

- [ ] **Step 3: 实现并在 `issue_cert_for_operation` 里接线**

在 `issue_cert_for_operation` 中 `let commands = certificate_commands(...)` 之前插入：

```rust
if matches!(provider, DnsProvider::Cloudflare) {
    let credentials = credentials
        .map(|(token, zone)| (token.to_string(), zone.to_string()))
        .or_else(|| stored_cloudflare_credentials(&domain));
    if let Some((token, zone_id)) = credentials
        && let Some(kind) =
            cloudflare_zone_probe(CLOUDFLARE_API_BASE, &token, &zone_id).await
    {
        return Err(AcmeCommandError::new(kind).into());
    }
}
```

- [ ] **Step 4: 跑测试确认绿**：`cargo test --offline --lib stored_cloudflare_credentials` → passed；`cargo test --offline --lib` 全量（除既有的 `core::sni::selector::tests::t4_drawing_does_not_write_state_file`，该失败在 clean HEAD 上同样存在）。

- [ ] **Step 5: Commit**

```bash
git add rust/aegis/src/core/security/acme.rs
git commit -m "feat(acme): preflight cloudflare credentials before acme.sh runs"
```

---

### Task 3: LE staging 试跑

**Files:**
- Modify: `rust/aegis/src/core/paths.rs`、`rust/aegis/src/core/security/acme.rs`

**Interfaces:**
- Consumes: Task 2 接线的凭据（`token` / `zone_id`）
- Produces:
  - `paths::acme::STAGING_CONFIG_HOME: &str = "/root/.acme.sh-staging"`
  - `const STAGING_SERVER: &str = "letsencrypt_test";`
  - `const STAGING_TIMEOUT: Duration = Duration::from_secs(300);`
  - `fn staging_issue_args_at(domain: &str, home: &Path, config_home: &Path) -> Result<Vec<String>>`
  - `async fn run_staging_issue(domain: &str, token: &str, zone_id: &str) -> Result<()>`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn staging_issue_args_target_staging_and_isolate_config_home() {
    let args = staging_issue_args_at(
        "example.com",
        Path::new(acme::HOME),
        Path::new(acme::STAGING_CONFIG_HOME),
    )
    .unwrap();
    for expected in [
        "--issue", "--server", STAGING_SERVER, "--dns", "dns_cf", "--force",
        "--home", acme::HOME, "--config-home", acme::STAGING_CONFIG_HOME, "example.com",
    ] {
        assert!(args.iter().any(|arg| arg == expected), "missing {expected}: {args:?}");
    }
    assert!(!args.iter().any(|arg| arg == "--install-cert"));
    assert_ne!(acme::HOME, acme::STAGING_CONFIG_HOME);
}
```

- [ ] **Step 2: 跑测试确认红**。

- [ ] **Step 3: 实现**

- `paths.rs` 的 `pub mod acme` 里加 `pub const STAGING_CONFIG_HOME: &str = "/root/.acme.sh-staging";`，并在 `test_acme_paths` 里加一条 `assert_eq!(acme::STAGING_CONFIG_HOME, "/root/.acme.sh-staging");`。
- `staging_issue_args_at` 返回：
  `--issue --server {STAGING_SERVER} --keylength ec-256 --dns dns_cf -d {domain} --force --home {home} --config-home {config_home}`（`home`/`config_home` 用 `to_string_lossy()`）。
- `run_staging_issue`：`tokio::fs::create_dir_all(config_home)` → `run_command_with_timeout(acme::BIN, &arg_refs, &[("CF_Token", token), ("CF_Zone_ID", zone_id)], STAGING_TIMEOUT).await`；失败原样 `?` 上抛（`run_command_inner` 已把它包成 `AcmeCommandError`）；成功后 `tighten_acme_permissions()`。
- 在 `issue_cert_for_operation` 的 Task 2 那段里，预检通过后、离开 `if let Some((token, zone_id))` 之前插入：
  ```rust
  run_staging_issue(&domain, &token, &zone_id).await?;
  ```

- [ ] **Step 4: 跑测试确认绿**：`cargo test --offline --lib staging_issue_args` 与 `cargo test --offline --lib test_acme_paths` 均 passed。

- [ ] **Step 5: Commit**

```bash
git add rust/aegis/src/core/paths.rs rust/aegis/src/core/security/acme.rs
git commit -m "feat(acme): validate cloudflare dns-01 flow on letsencrypt staging first"
```

---

## 部署与验证（代码合并后）

- `cargo build --release --target x86_64-unknown-linux-gnu`（`RUSTFLAGS="--remap-path-prefix $ROOT=/project -C target-cpu=generic"`），备份旧 `/etc/wwps/aegis/aegis` 后替换并 `systemctl restart wwps-aegis`，跑 `server-acceptance.sh` smoke。
- 真实回归：服务器上给一个域名重新走 Bot 签发流程，故意先输一份失效 `API_TOKEN,ZONE_ID`，确认返回 `ACME-AUTH`/`ACME-SCOPE` 且 LE 侧没有新增 failed authorization（`acme.sh` 日志里没有 `Error creating new order`）。
