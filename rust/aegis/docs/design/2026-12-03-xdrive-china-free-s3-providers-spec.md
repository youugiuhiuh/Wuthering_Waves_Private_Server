# SPEC: XDRIVE 中国区新增 3 个海外免费 S3 后端 — V1

> **状态更新（2026-12）**：`tigris` 已从代码移除。其免费额度只有 10,000 Class A/月，而 XDRIVE 引擎写死的 `collectLoop`（`sessionTTL/2` = 150s）本身就有 17,280 次/月 LIST，无论 `maxPollIntervalMs` 取多大都必然超额，无法在免费档内运行。`filebase` 与 `ibm` 保留。

## 1. Objective (目标与背景)

在 `rust/aegis` 的 XDRIVE 中国区菜单中新增 3 个「外国公司、永久免费、中国大陆实测可直连」的 S3 兼容后端：

| Provider ID | 展示名 | Endpoint | SigV4 Region | Path-Style | 免费额度 | 大陆实测 |
|---|---|---|---|---|---|---|
| `tigris` | Tigris | `https://t3.storage.dev` | `auto` | false（点号桶自动回退 true） | 5GB + 出站免费 | ✅ 6/6，0.6–2.6s |
| `filebase` | Filebase | `https://s3.filebase.io` | `auto` | true | 5GB + 对象出站免费 | ⚠️ 5/6，1.3–9.0s |
| `ibm` | IBM COS | `https://s3.ap.cloud-object-storage.appdomain.cloud` | `ap` | true | 25GB/月 | ⚠️ 5/6，2.0–7.0s |

目标用户：中国区用 XDRIVE 中转、希望使用海外免费对象存储、不想承担国内云流量费用的用户。

**不是**“只能中国连接”。XDRIVE 的地区菜单只是 UI 分类，不是技术限制。实测数据（Globalping 中国大陆 6 个 probe，HTTPS HEAD 根路径；403/405/501 均为服务端正常拒绝根路径，不代表不可用）：

| Endpoint | 中国大陆 | 伊朗（TCP 443） | 俄罗斯（TCP 443） | 结论 |
|---|---|---|---|---|
| `t3.storage.dev`（Tigris） | **6/6 可达**，0.6–2.6s | 87–438ms | 43–390ms | ✅ 推荐 |
| `s3.filebase.io`（Filebase） | 5/6 可达，1.3–9.0s；1 次 TLS 超时 | 164–187ms | 45–115ms | ⚠️ 慢，实验性 |
| `s3.ap.cloud-object-storage.appdomain.cloud`（IBM） | 5/6 可达，2.0–7.0s；1 次 ECONNRESET | 631–1449ms | 567–648ms | ⚠️ 慢，实验性 |
| `s3.ap-northeast-1.idrivee2.com`（IDrive 东京） | **0/6，TCP 超时** | 406–495ms | **TCP 超时** | ❌ 大陆/俄罗斯不可用 |
| `s3.ap-southeast-1.idrivee2.com`（IDrive 新加坡） | **0/6，TCP 超时** | 322–358ms | **TCP 超时** | ❌ 大陆/俄罗斯不可用 |
| `s3.tebi.io`（Tebi） | NXDOMAIN | NXDOMAIN | NXDOMAIN | ❌ 服务已失效 |

对照基线（现有菜单）：

| Endpoint | 中国大陆 | 结论 |
|---|---|---|
| `r2.cloudflarestorage.com`（R2） | 5/6 可达，0.6–1.9s | ✅ 已有 |
| `s3.us-west-004.backblazeb2.com`（B2） | 6/6 可达，0.6–6.5s | ✅ 已有 |
| `endpoint.4everland.co`（4EVERLAND） | 6/6 可达，0.8–2.3s | ✅ 已有 |
| `objectstorage.ap-tokyo-1.oraclecloud.com`（Oracle） | 6/6 可达，0.4–4.1s | ✅ 已有（国际通用） |

**结论**：IDrive e2 大陆两个区都连不上，从本版移除；Tebi 域名失效，移除。最终只加 Tigris、Filebase、IBM COS 三个。Filebase/IBM 能通但延迟明显高于 Tigris，UI 上要标注“较慢/实验性”。

---

## 2. Tech Stack (技术栈)

- Rust（edition 以 `rust/aegis/Cargo.toml` 为准）
- 现有 XDRIVE 数据模型：`XdriveConfig` / `XdriveService` / `S3Config`
- 现有 Telegram 内联键盘向导：`XdriveWizardStep` + `XdriveWizardSession`
- i18n：`rust/aegis/src/resources/i18n/{zh,en,ja}.yml`
- 无新增依赖、无 Xray 引擎改动

---

## 3. Commands (执行与验证命令)

```bash
cd rust/aegis

# 格式化
cargo fmt --all --check

# 静态检查
cargo clippy --all-targets --all-features -- -D warnings

# 单元测试（按名称过滤）
cargo test --package aegis xdrive
cargo test --package aegis xray

# 全量测试（若环境有 nextest）
cargo nextest run --package aegis
```

---

## 4. Project Structure (涉及项目结构)

```text
rust/aegis/
├── src/
│   ├── core/xray/xdrive.rs                 # 新增 3 个 provider 的常量 / 构建器 / 单元测试
│   ├── app/state.rs                        # start_xdrive_wizard 的 provider -> 首步映射（默认 Bucket 即可）
│   ├── shared/handlers/message.rs          # 向导输入处理与最终配置构建
│   ├── shared/handlers/xray.rs             # 中国区子菜单按钮 + provider 首段提示
│   └── resources/i18n/{zh,en,ja}.yml       # 按钮、步骤提示文案
├── tests/                                  # 如已有端到端测试，按现有模式补
└── docs/design/
    └── 2026-12-03-xdrive-china-free-s3-providers-spec.md  # 本规范
```

---

## 5. Code Style (代码风格)

沿用现有预设构建器写法；优先复用 `XdriveConfig::new_s3()`，不新增重复的 `new_*` 大段构造器。

```rust
// 常量放在 xdrive.rs 顶部，避免魔法字符串散落
pub const TIGRIS_S3_ENDPOINT: &str = "https://t3.storage.dev";
pub const FILEBASE_S3_ENDPOINT: &str = "https://s3.filebase.io";
pub const IBM_COS_S3_ENDPOINT: &str = "https://s3.ap.cloud-object-storage.appdomain.cloud";

// 复用 new_s3：path_style 参数为“优先值”，非 DNS 兼容桶名会自动回退 true
let cfg = XdriveConfig::new_s3(
    TIGRIS_S3_ENDPOINT,
    "auto",
    bucket,
    ak,
    sk,
    false,
    "aegis-xdrive",
);
```

命名约定：
- provider ID：`tigris` / `filebase` / `ibm`
- 回调数据：`u_xdrive_p:tigris` 等
- i18n key：`xdrive_btn_tigris`、`xdrive_guide_tigris_step1/2/3`；Filebase / IBM 同样 3 步

---

## 6. Architecture & Technical Design (架构与技术设计)

### 6.1 数据模型

不新增枚举变体。3 个 provider 都使用现有：

```rust
XdriveService::S3
S3Config { endpoint, region, bucket, path_style }
```

### 6.2 Provider 参数

| Provider | Endpoint | Region | Path-Style | 说明 |
|---|---|---|---|---|
| Tigris | `https://t3.storage.dev` | `auto` | `false` | 默认 virtual-hosted；非 DNS 桶名自动回退 path-style；预设参数见 6.2.1 |
| Filebase | `https://s3.filebase.io` | `auto` | `true` | 单全球 endpoint，region 用 `auto` 签名 |
| IBM COS | `https://s3.ap.cloud-object-storage.appdomain.cloud` | `ap` | `true` | 亚太跨区域 endpoint；如需固定区域可后续用自定义 S3 |

> **新增平台流程（强制）**：不要直接复用 `new_s3()` 的通用默认值。先把平台部署到服务器并确认 bucket / AK / SK 可读写，再用真实 XDRIVE 隧道做 `segmentBytes` / `concurrency` / `flushInterval` / `pollInterval` / `maxPollInterval` / `eagerWindow` 的单参数 A/B，最后按「吞吐 + TTFB + 请求/带宽成本」选出黄金平衡线，再写入该平台的 preset。

#### 6.2.1 Tigris 预设调参

基于 RackNerd（美国）同机、真实 XDRIVE 隧道（临时 server/client + SOCKS + 10MB 本地 HTTP 源）做单参数 A/B；每档 warm-up 1 次，测 3~5 次取中位数。

| 参数 | 黄金值 | A/B 依据 |
|---|---|---|
| `segmentBytes` | **2MB** | 256KB 4.90 / 512KB 7.79 / 1MB 9.24 / 2MB 9.42 / 4MB 9.93 / 8MB 9.88 / 16MB 8.60 MB/s；2MB 的 TTFB 0.598s 最好，4MB 吞吐略高但 TTFB 0.858s |
| `concurrency` | **16** | 2MB 下 c8 9.27 / c16 12.75 / c32 10.23 MB/s |
| `flushIntervalMs` | **30ms** | 10/30/50/100ms 在噪声内；30ms 与 R2 一致，首包更低 |
| `pollIntervalMs` | **50ms** | 20/50/100ms 的 bulk 吞吐都在 9–10MB/s；20ms 会翻倍 LIST 成本 |
| `maxPollIntervalMs` | **300000ms** | 为留在免费额度内：空载 LIST ≈ 8.64k/月 < 10k；代价是空闲唤醒最长约 5 分钟。A/B 中 3000ms 的冷启动 TTFB 为 1.85s；300000ms 未做 5 分钟长空闲实测 |
| `eagerWindowMs` | **5000ms** | warm 后空闲 5s 再取 1MB：1s 4.43s、3s 2.06s、5s 0.66s |

最终组合 A/B：old（1MB/c8/eager3000）8.82MB/s / TTFB 0.803s；new（2MB/c16/eager5000）**10.24MB/s / 0.609s**（+16% / -24%）。这组 A/B 用 `maxPoll=3000ms` 测的是 bulk 吞吐；`maxPoll` 不影响活跃期吞吐，只影响空闲唤醒与 LIST 成本。

> Tigris 免费额度是 **10k Class A + 100k Class B/月**，而 XDRIVE 的 LIST 走 Class A。本版默认 `maxPoll=300000ms`（5 分钟），空载 LIST ≈ 8.64k/月，留在免费额度内；代价是新连接在长时间空闲后最长约 5 分钟才被唤醒。若更看重响应速度，可把 `maxPollIntervalMs` 改回 3000ms（~86.4 万次/月，约 $4.3/月）或使用付费套餐。

#### 6.2.2 Filebase 预设调参

同样用真实 XDRIVE 隧道；吞吐用 50MB 负载测稳定态，冷启动用 1MB。

| 参数 | 黄金值 | A/B 依据 |
|---|---|---|
| `segmentBytes` | **4MB** | 10MB：1MB 6.22 / 2MB 6.29 / 4MB 7.65 / 8MB 7.11 / 16MB 6.97 MB/s；50MB：1MB 9.94 vs 4MB 18.97 MB/s |
| `concurrency` | **8** | 50MB：c8 18.91 / c16 18.44 / c32 17.49 MB/s |
| `flushIntervalMs` | **30ms** | 50MB：10ms 19.61 / 30ms 18.97 MB/s；30ms TTFB 1.129s 略优于 10ms 的 1.170s |
| `pollIntervalMs` | **50ms** | 20/50/100ms 在 17.8–19.6MB/s 噪声内 |
| `maxPollIntervalMs` | **3000ms** | 10s 空闲冷启动 TTFB：1s 2.05s、3s 2.22s、5s 4.99s、10s 6.18s |
| `eagerWindowMs` | **5000ms** | warm 后空闲 5s 再取 1MB：1s 4.72s、3s 2.43s、5s 0.62s |

最终组合 A/B（50MB）：old（1MB/c8/flush50/maxPoll2000/eager2000）9.94MB/s；new（4MB/c8/flush30/maxPoll3000/eager5000）**18.97MB/s**（约 1.9×），TTFB 1.449s → 1.129s。

### 6.3 向导流程

三个 provider 都是 3 步：

```text
选择 provider
  -> step1：输入 Bucket
  -> step2：输入 Access Key ID
  -> step3：输入 Secret Access Key
  -> 构建配置并创建节点
```

`start_xdrive_wizard` 不需要新增分支，走默认 `_ => XdriveWizardStep::Bucket`。

`message.rs` 需要在以下位置增加分支：
- `XdriveWizardStep::Bucket` 的提示选择：3 个 provider 各自的 step2
- `XdriveWizardStep::AccessKey` 的提示选择：3 个 provider 各自的 step3
- `XdriveWizardStep::SecretKey` 的最终构建：3 个 provider 各自的 endpoint/region/path_style

### 6.4 菜单

在 `handle_xdrive_region_submenu` 的 `"cn"` 分支新增 3 个按钮：

```text
☁️ Tigris (5G免费/出站免费/大陆实测可用)
🧊 Filebase (5G免费/出站免费/较慢)
🏛️ IBM COS (25G/月免费/较慢)
```

保留现有 R2 / 4EVERLAND / B2 / OneDrive 按钮。更新 `xdrive_region_cn` 的摘要文案，避免仍写死旧列表。

> Filebase / IBM 的按钮文案必须带“较慢”或“实验性”，不能与 Tigris 并列成同等推荐。

### 6.5 i18n

`zh.yml`、`en.yml`、`ja.yml` 三份都要新增：

- `xdrive_btn_tigris` / `xdrive_btn_filebase` / `xdrive_btn_ibm`
- `xdrive_guide_tigris_step1..3`
- `xdrive_guide_filebase_step1..3`
- `xdrive_guide_ibm_step1..3`
- 更新 `xdrive_region_cn`

文案要求：
- 明确写出免费额度与是否需要信用卡
- 明确写出去哪里创建 bucket / access key
- Filebase / IBM 标注“较慢/实验性”，并说明“适合小流量/备用”
- 不承诺“伊朗/俄罗斯一定可注册”；只在需要时提示“网络可达，账号受服务商条款限制”

---

## 7. Testing Strategy (测试策略)

### 7.1 单元测试（`xdrive.rs`）

- `test_new_tigris_preset`：service=S3、endpoint、region=`auto`、path_style=false、secrets、`validate()` 通过
- `test_new_filebase_preset`：endpoint、region=`auto`、path_style=true、`validate()` 通过
- `test_new_ibm_cos_preset`：endpoint、region=`ap`、path_style=true、`validate()` 通过
- `test_tigris_dotted_bucket_falls_back_to_path_style`：含点号桶名时 path_style=true

### 7.2 菜单与 i18n 测试（`xray.rs`）

- 中国区子菜单包含 3 个新回调：`u_xdrive_p:tigris`、`u_xdrive_p:filebase`、`u_xdrive_p:ibm`
- 3 个新按钮文案在 `zh` / `en` / `ja` 均非空
- 更新后的 `xdrive_region_cn` 在三语言均非空

### 7.3 向导测试（`message.rs`）

沿用现有 mock adapter 测试模式，至少覆盖：
- Tigris：Bucket -> AK -> SK -> 生成 `XdriveService::S3` 配置，endpoint/region 正确
- Filebase：同上
- IBM：同上

### 7.4 手动连通性验证（不作为 CI 门禁）

在真实账号可用时，至少手动验证：
- Tigris：上传/下载一个小对象
- Filebase：上传/下载
- IBM COS：`ap` 跨区域 endpoint 上传/下载

如果 Xray 手写 SigV4 与某家不兼容，记录到 spec 的 Open Questions，并回退为“自定义 S3”入口，不阻塞其他 provider。

---

## 8. Boundaries (边界)

- **Always**
  - 只使用现有 `XdriveService::S3` 与 `new_s3`
  - 所有新 provider 都调用 `validate()`
  - 三语言文案齐全
  - 先写失败测试，再写实现（TDD）
  - 提交前跑 `cargo fmt` / `clippy` / 相关测试

- **Ask First**
  - 新增依赖
  - 修改 Xray 引擎或 `XdriveService` 枚举
  - 修改现有 R2 / B2 / 4EVERLAND / OneDrive 的默认参数
  - 把新 provider 挂到 IR/RU 菜单
  - 把 Oracle 等已有 provider 复制到中国区菜单

- **Never**
  - 提交真实 AK/SK 或账号凭据
  - 把“试用”标成“永久免费”
  - 删除现有 provider 按钮
  - 在没有实测的情况下承诺“伊朗/俄罗斯账号一定可用”
  - 把 Filebase / IBM 标成“推荐/高速”而不写“较慢”

---

## 9. Success Criteria (验收标准)

1. 中国区菜单出现 3 个新按钮，回调分别能启动对应向导。
2. 向导按 3 步流程正确收集 bucket、AK、SK。
3. 最终生成的 `XdriveConfig`：
   - Tigris：`https://t3.storage.dev`，region `auto`，path_style=false（点号桶自动回退）
   - Filebase：`https://s3.filebase.io`，region `auto`，path_style=true
   - IBM COS：`https://s3.ap.cloud-object-storage.appdomain.cloud`，region `ap`，path_style=true
4. `validate()` 对上述配置全部通过。
5. `zh` / `en` / `ja` 三语言文案齐全，无空 key。
6. 新增单元测试与向导测试通过；现有 XDRIVE 测试不回归。
7. `cargo fmt --all --check` 与 `cargo clippy --all-targets --all-features -- -D warnings` 通过。

---

## 10. Out of Scope (Deferred)

- **IDrive e2**：中国大陆 0/6、俄罗斯 TCP 超时；不加入本版。
- **Tebi**：`s3.tebi.io` 已 NXDOMAIN，服务不可用，移除。
- **伊朗 / 俄罗斯菜单**：本版只挂中国区。Tigris / Filebase / IBM 网络层可达伊朗/俄罗斯，但账号受服务商条款与制裁限制，是否挂 IR/RU 等有当地实测后再定。
- **IBM COS 俄罗斯**：IBM 已退出俄罗斯业务，不承诺俄罗斯账号可用。
- **Cloudflare R2 俄罗斯**：Cloudflare 2022 年暂停俄罗斯业务，且 2025 年有俄罗斯封锁 Cloudflare 的报道；不在本版改动。
- **Oracle 中国区快捷入口**：Oracle 免费 10G、大陆 6/6 可达，但已在“国际通用”菜单；本版不复制按钮。
- **付费 provider**：Wasabi / DigitalOcean Spaces / Linode / Vultr / Hetzner / MEGA S4 全部不做。
- **试用 provider**：Storj / Storadera / Scaleway（仅出站免费）不做。
- **Gcore**：免费额度不明确，不做。
- **WebDAV / template 新后端**：Yandex Disk / Nextcloud / Koofr 等不在本版。
- **自动测速 / 优选 IP / 免费额度监控**：不在本版。

---

## 11. Assumptions (假设)

1. 上述 3 家的免费额度在 2026-12 仍然有效；实现前以官网为准再确认一次。
2. Xray 手写 SigV4 能兼容这 3 家的标准 S3 API；若不兼容，回退为自定义 S3，不阻塞其他 provider。
3. IBM COS 的 `ap` 跨区域 endpoint 接受 SigV4 region=`ap`；若不接受，改为 `jp-tok` 区域 endpoint。
4. 用户已有各家的 bucket / access key；本版不做自动注册或 OAuth。
5. “中国区”是推荐分组，不是网络限制；IR/RU 用户仍可手动选择中国区菜单。
6. Filebase / IBM 的 2–9 秒延迟在 XDRIVE 轮询模型下仍可工作，但只适合小流量/备用；如果实测不可用，回退为“实验性”并保留 Tigris。

---

## 12. Open Questions

1. IBM COS `ap` 跨区域 endpoint + region=`ap` 是否与 Xray SigV4 完全兼容？需要真实账号实测。
2. Filebase `region=auto` 是否接受 Xray 的 canonical request 签名？需要真实账号实测。
3. Filebase / IBM 的按钮是否直接写“实验性”，还是写“较慢”？当前 spec 写“较慢/实验性”。
4. Tigris 的 `path_style=false` 对含点号桶名会自动回退；是否需要为 Tigris 增加“始终 path-style”选项？当前不做。
