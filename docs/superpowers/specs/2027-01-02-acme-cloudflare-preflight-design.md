# ACME 签发前置预检（Cloudflare 预检 + LE staging 试跑）设计

## 为什么做

`acme.sh --issue/--renew` 一调用就向 Let's Encrypt 下单，凭据错了或 TXT 写不进去时，
LE 已经记了一次失败。2027-01-02 `ajimi.sayori.online` 事故就是这样烧掉一整轮额度的：
存活的 `CF_Token` 已失效 → 连续 5 次授权失败 → 触发
"Authorization Failures per Identifier per Account"（生产 5 次/域名/小时）→ 限流 1 小时，
而且失败在分类器里落成 ACME-UNKNOWN，用户只看到"原始输出已隐藏"。

要在**真正打生产 LE 之前**把问题拦下来，让一次失败尝试的 LE 生产额度消耗为 0。

## 目标 / 非目标

目标：
- Cloudflare 凭据与 Zone 是否匹配，用一个本地只读 HTTP 请求判定（10s 内出结果）。
- DNS-01 全链路（TXT 记录写入/查询/清理）先在 Let's Encrypt **staging** 上跑通，再打生产。
- 失败一律映射成已有的 `AcmeCommandError`，消息层复用现有 `domain.acme_*` 文案与
  `needs_credential_reentry` 重输凭据逻辑 —— 本期不改消息层。

非目标：Route53 的预检/试跑（用户明确本期只做 Cloudflare）；不做开关；不加缓存；
不改 `DOMAIN` 输入状态机。

反面目标（做了就算失败）：任何预检步骤消耗 LE 生产额度；预检改动生产 acme.sh 的域名状态
（`Le_Domain` / `Le_API` / `Le_OrderFinalize` 等）。

## 已核实的约束（web + 事故机 acme.sh 3.1.7 源码）

| 事实 | 来源 |
|---|---|
| `--server letsencrypt_test` 是 LE staging 别名，映射到 `https://acme-staging-v02.api.letsencrypt.org/directory` | acme.sh wiki Server 页；acme.sh:43 |
| `--home` 决定 `LE_WORKING_DIR`，`_findHook` 从这里找 `dnsapi/*.sh` | acme.sh:5112-5132 |
| `--config-home` 是 `CERT_HOME`，放 `account.conf` 与域名 conf | acme.sh:3456/9632 |
| `--issue` 遇到 config-home 里同域名同域名集时会 "Domains not changed. Skipping… Add '--force'" | acme.sh:5623，本机 `--cron` 输出印证 |
| CF API v4 `GET /zones/{zone_id}`：200 + `"success": true` 为通过；实证错误码 9109 `Invalid access token`、1000 `Invalid API Token`；4XX 例 7003 `No route for the URI` | Cloudflare API 文档 + 事故机实测 |
| LE staging failed-validation 额度 200/h（生产 5/h），官方推荐集成测试用 staging | letsencrypt.org staging 文档 |
| reqwest 走 `rustls-no-provider`，必须先 `install_crypto_provider()` | `tests/rustls_crypto_provider.rs` |

## 方案（A+B，只做 Cloudflare）

**A. Cloudflare 预检**：`GET https://api.cloudflare.com/client/v4/zones/{zone_id}`，
`Authorization: Bearer <CF_Token>`，超时 10s。

**B. LE staging 试跑**：预检过了之后跑
`acme.sh --issue --server letsencrypt_test --keylength ec-256 --dns dns_cf -d <domain> --force --home /root/.acme.sh --config-home /root/.acme.sh-staging`，
环境变量带 `CF_Token` / `CF_Zone_ID`；不带 `--install-cert`，staging 证书不落到 `/root/cert`。
过了才走原来的 `certificate_commands`（生产 `--issue`/`--renew` + `--install-cert`）。

## 我的决定（需要你检查的部分）

- 预检判定：2xx 且 `success == true` → 通过；`errors[0].code` 为 9109/1000 或 message 含
  `invalid access token` / `invalid api token` → `Authentication`；其余 4xx / `success:false`
  （含 7003）→ `Scope`；非 JSON / 5xx / 429 / 网络错 / 超时 → `Network`（不打生产，让用户稍后重试）。
- staging 失败**一律中止**，不再打生产：staging 自身抖动也会挡住一次生产签发，
  换来的是绝不烧生产额度。
- staging 状态目录固定用 `/root/.acme.sh-staging`（`paths.rs` 新增常量）：复用同一个 staging
  账户和已签发的 staging 状态，避免每次 `--issue` 都注册新 LE 账户；`dnsapi` 仍从 `--home` 读。
- staging 超时 300s（TXT 传播），生产命令沿用 120s。
- 凭据来源：首次签发用消息层传入的 `credentials`；续期从域名 conf 读 `CF_Token`/`CF_Zone_ID`
  （沿用 `assignment_value` 的解析口径）；两者都拿不到就跳过 A+B（保持现状，不新增失败路径）。
- 不新增 i18n key：预检/staging 失败都映射到已有的 `ACME-AUTH/SCOPE/NETWORK/DNS/UNKNOWN` 文案。

## 留给实现者的已知缺口

- staging 失败时用户看到的文案仍是"证书申请失败: …"，看不出是试跑阶段（沿用文案，可接受）。
- 预检只验 token+zone 匹配，不验域名 NS 是否真的托管在这个 zone 下。
- 预检真实 HTTP 调用（URL 拼接、`Authorization` 头）需要一条本地假 HTTP 服务器测试钉住。
