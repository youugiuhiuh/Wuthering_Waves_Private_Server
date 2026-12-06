# SPEC: 配置删除浏览器（按协议分组 + 可识别标签 + 稳定身份）

**状态**: 待实现
**作者**: agent + 用户
**日期**: 2026-12-06
**分支**: `feat/config-delete-browser`

---

## 0. 问题

用户在「Xray-core 管理 → 删除管理 → 指定配置删除」和「Sing-box 删除管理 → 指定配置删除」两屏里
无法判断该删哪一条，且存在**删错文件的真实缺陷**。

三处根因（均已在 `main@69fc04b` 上核实）：

| # | 位置 | 现象 |
| :-- | :--- | :--- |
| R1 | `core/xray/config.rs:188` `list_inbound_files_in` | 纯 `read_dir`，顺序 = 文件系统顺序，不排序 |
| R2 | `shared/handlers/xray.rs:1720`、`shared/handlers/singbox.rs:1206` | 按钮只有一个裸文件名 `batch_reality_a1b2_inbounds.json`，无时间、无协议、无端口、无 SNI，用户无从辨认 |
| R3 | `shared/handlers/xray.rs:1727`、`singbox.rs:1211` | callback 携带**数组下标**，点击后**重新 readdir 再 `get(idx)`**（`xray.rs:1801`、`singbox.rs:1244`）→ 期间任何文件增删都会删掉另一个配置 |

另有两处并发/规模缺陷顺带解决：
- xray 列表 `.take(50)` 静默截断，无提示、无分页，且下标继续偏移（`xray.rs:1720`）。
- 确认页只有文件名，看不到要释放哪些端口 / hop 段（`xray.rs:1843`）。

## 1. 目标

1. **A — 标签可识别**：每条显示 `:443 VLESS-Reality · www.example.com`（协议 + 端口 + SNI/主机），而不是裸文件名。
2. **B — 两级 + 分组**：首屏按协议/类型分组（≤6 行，含条数与最新时间），进组后分页（8 条/页）看单条。
3. **稳定身份**：所有文件级 callback 携带**文件名**而非下标，彻底消除 R3。
4. xray 文件名补批次时间戳，消除对 mtime 的依赖（批量重跑会刷新 mtime，见 §3.2）。

## 2. 非目标

- **不使用 mtime 作为时间来源**（xray 补时间戳后不需要；sing-box 本来就有）。
- **不做 per-inbound 流量统计**（仓库只有整网卡收发，`core/system/monitor.rs:47`；要 per-inbound 得开 xray stats API 或解析 access log，另立项）。
- **不迁移/重命名既有配置文件**。旧名文件继续可见、可删，只是排序时归到组末尾。
- **不改** `platform == Matrix` 分支、不改 `shared/` 之外的平台抽象、不动 `PlatformCapabilities`。
- **不改** 现有「按数量删除」与「删除全部」两条流程的语义（只改入口跳转与确认文案）。
- **不动** Matrix poll 的 20 选项 / 64 字符上限机制（分组后天然在上限内，§5.3 给出预算）。

## 3. 事实基础

### 3.1 文件名方案

| 核 | 当前格式 | 时间信息 | 批次 ID |
| :-- | :--- | :--- | :--- |
| xray | `batch_{proto}_{uuid_short}_inbounds.json`（`core/xray/config.rs:390`） | ❌ 无 | ❌ 无 |
| sing-box | `batch_{proto}_{ts}_{rand8}.json`（`core/singbox/config.rs:513`） | ✅ `ts` (Unix 秒) | ✅ 同一次生成共享 `ts` |

proto → 前缀映射（xray `core/xray/config.rs:292`）：`reality` / `xhttp` / `kcp` / `xray_hysteria2` / `xdrive`。
sing-box proto（`core/singbox/config.rs:510`）：`hysteria2` → `batch_hy2_`，`tuic` → `batch_tuic_`，其余 `batch_{proto}_`。

### 3.2 为什么 xray 要补时间戳

`delete_configurations_by_count` 用 mtime 排序（`xray/config.rs:1216`），但批量生成每跑一次都会重写文件、
刷新 mtime —— **mtime 是「最后一次重新生成时间」，不是创建时间**。把时间写进文件名后：字典序 = 时间序、
复制/备份/迁移不丢、与 sing-box 对齐。

### 3.3 时间戳插入的兼容性（已核实，零风险）

全仓**没有任何代码从文件名反解 uuid 或 proto**。唯一的按类型过滤是
`list_inbound_files_by_proto`（`xray/config.rs:302`）用 `starts_with(prefix)`，插入 `_{ts}` 后仍成立。
`xdns::dir_has_xdns`（`core/xray/xdns.rs:523`）只用 `ends_with("_inbounds.json")` + `starts_with("00_")`。
`generate_secure_batch_filename` 全部 6 个调用方（trace_path inbound 已确认：`create_standalone_config`、
`create_xdrive_node`、`batch_create_kcp`、`batch_create_reality_vision_enhanced`、
`batch_create_xhttp_reality_enhanced`、`batch_create_xhttp_tls_enhanced`）只是把返回串透传给写文件。

## 4. 数据模型（纯函数，新模块 `src/shared/config_browser.rs`）

```rust
/// 分组身份。取自文件名前缀，与 proto 一一对应；未知前缀归 Other。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigGroup { Reality, Xhttp, Kcp, XrayHysteria2, Xdrive, Hy2, Tuic, Other }

pub struct Entry {
    pub name: String,        // 完整 basename，例如 batch_reality_1758970000_a1b2_inbounds.json
    pub group: ConfigGroup,
    pub ts: Option<i64>,     // 文件名中的 Unix 秒；旧名文件为 None
    pub label: String,       // 可识别标签，见 §5.1（读文件后填充）
}

/// 按前缀解析分组与时间戳。不读文件、不碰磁盘。
pub fn parse_entry(name: &str) -> (ConfigGroup, Option<i64>);

/// 组内排序：ts 降序（新的在前），None 排末尾，同 ts 按名字升序。
pub fn sort_entries(entries: &mut [Entry]);

/// 按组聚合，组序固定（§5.2 的枚举顺序），空组不出现。
pub fn group_entries(entries: Vec<Entry>) -> Vec<(ConfigGroup, Vec<Entry>)>;

pub const PAGE_SIZE: usize = 8;

pub struct Page<'a> { pub items: &'a [Entry], pub page: usize, pub total_pages: usize }

/// 页码 1 起算，越界收敛到末页。返回的条目在本页内的相对下标即按钮顺序。
pub fn paginate(entries: &[Entry], page: usize) -> Page<'_>;

/// 从 inbound JSON 抽 label；两个核的 schema 不同，由 §5.1 规则统一。
pub fn label_from_config(name: &str, config: &serde_json::Value, is_singbox: bool) -> String;

/// Unix 秒 → "11-27 14:30"（本机时区），None → "—"。
pub fn format_ts(ts: Option<i64>) -> String;
```

## 5. 交互与标签规则

### 5.1 单条标签（A）

| 核 | 协议名 | 端口 | SNI/主机 |
| :-- | :--- | :--- | :--- |
| xray Reality | `VLESS-Reality` | `inbounds[0].port` | `streamSettings.realitySettings.serverNames[0]` |
| xray XHTTP | `VLESS-XHTTP` | 同上 | `streamSettings.tlsSettings.serverName`，无则 `streamSettings.xhttpSettings.path` |
| xray KCP | `VLESS-KCP` | 同上 | `streamSettings.kcpSettings.seed` |
| xray HY2 | `Hysteria2` | 同上 | 无 → 省略该段 |
| xray XDrive | `XDrive` | 同上 | 省略 |
| sing-box HY2 | `Hysteria2` | `inbounds[0].listen_port` | `tls.server_name` |
| sing-box TUIC | `TUIC` | 同上 | `tls.server_name` |

拼接：`:{port} {proto}` + ` · {sni}`（sni 缺失则省略整段）。整个 label 截断到 **56 字符**
（为日期前缀留余量，避免顶穿 Telegram 的 64 字节 callback 预算外的显示限制）。
文件名解析失败 / JSON 读不到 / 字段缺失：label 退化为 `{proto} · {name}`，**绝不 panic，绝不隐藏该条**。

### 5.2 首屏（分组）

固定组序：`Reality, XHTTP, KCP, HY2(Xray), XDrive, HY2(Sing-box), TUIC, Other`（按当前核只出现其相关的组）。
每行：`📁 Reality · 37 个 · 最新 11-27`。组内最新时间取该组 `ts` 的最大值，全为 None 时显示 `—`。
末尾一行「返回」。空目录走既有 `xray.del_mgmt_btn` / `singbox_no_files` 分支。

### 5.3 callback 协议与 64 字节预算

| 用途 | 格式 | 最坏长度 |
| :-- | :--- | :--- |
| 进组（第 1 页） | `xd:{group}` | 12 |
| 翻页 | `xp:{group}:{page}` | 16 |
| 选中文件 → 确认页 | `xf:{name}` | 3 + 54 = **57** ✓ |
| 确认删除 | `xc:{name}` | 3 + 54 = **58** ✓ |
| 删本组最旧 N 个（先确认） | `xn:{group}:{n}` | 16 |
| 删本组最旧 N 个（执行） | `xny:{group}:{n}` | 17 |
| 整组删除（先确认） | `xg:{group}` | 12 |
| 整组删除（执行） | `xgy:{group}` | 13 |

xray 最坏文件名 = `batch_xray_hysteria2_`(21) + ts(10) + `_`(1) + uuid_short(8) + `_inbounds.json`(14) = **54**。
sing-box 最坏 = `batch_hysteria2_`? 实际前缀最长 `batch_tuic_`(11)/`batch_hy2_`(10)，取 `batch_{proto}_` = 21 同为 54。
sing-box 侧 callback 前缀改用 `sd:` / `sp:` / `sf:` / `sc:` / `sny:` / `sgy:`（去掉重复的前缀即达标）。
**单测必须钉死最坏长度 ≤ 64**（§8 T1）。

### 5.4 组内页面

```
🎯 删除配置 (Reality) — 第 1/5 页 · 共 37 条
[ 🗑 11-27 14:30 · :443 VLESS-Reality · www.a.com ]
[ 🗑 11-26 09:12 · :8443 VLESS-Reality · www.b.com ]
... 共 8 条
[ ◀ 上页 ] [ 下页 ▶ ]
[ ➗ 删本组最旧 10 个 ] [ 🧨 删除本组全部 (37 个) ]
[ 返回 ]
```
最多 8 + 2 + 2 + 1 = 13 个按钮，**Matrix 20 选项上限内**（`MAX_POLL_ANSWERS = 20`）。

### 5.5 确认页（把代价摊开）

选中文件 → 确认页显示：label、完整文件名、占用端口、将释放的 hop 段（xray 用
`extract_xray_hy2_hop_ports`（`xray/config.rs:1283`）；sing-box 用
`extract_hysteria2_ports_from_config`（`singbox/config.rs`））。hop 段为空时该行显示「—」。
按钮：`✅ 确认删除` → `x c:{name}`；`返回` → `xp:{group}:{同一页}`。

**删除时若文件已不存在**（别人先删 / 定时任务清过）→ `answer_callback` 报
`xray.del_not_found` / `menu.singbox_del_fail`，**不得**回退去删别的文件。

## 6. 删除原语

| 需求 | xray（已存在） | sing-box（需新增） |
| :--- | :--- | :--- |
| 删指定文件集合 | `delete_files_at(&[PathBuf], None)`（`config.rs:1189`） | **`delete_files_at(&[PathBuf])` — 新增** |
| 删单个 | `delete_specific_configuration` | `delete_specific_configuration` |
| 删最旧 N（全局） | `delete_configurations_by_count` | `delete_by_count` |

sing-box 新增的 `delete_files_at` 必须与 xray 版语义一致：逐个删、删前读 hy2 端口、
删一个立刻释放对应 hop 段、最后**由调用方**重载服务（现状即如此：`singbox.rs:1249` 调 `reload_service`）。
端口释放逻辑复用既有 `cleanup_hysteria2_ports`，不复制。

## 7. i18n 新增 key

`xray.*`：`group_title`、`group_row`、`group_row_no_time`、`page_title`、`page_prev`、`page_next`、
`del_group_n`、`del_group_all`、`del_group_confirm`、`del_success_group`、`confirm_delete`、
`confirm_detail`、`back_to_group`、`page_overflow`。
`menu.*`（sing-box 既有命名习惯）：`singbox_group_title`、`singbox_group_row`、`singbox_page_title`、
`singbox_page_prev`、`singbox_page_next`、`singbox_del_group_n`、`singbox_del_group_all`、
`singbox_del_group_confirm`、`singbox_del_success_group`、`singbox_confirm_detail`、`singbox_back_to_group`。
三语（`en.yml` / `zh.yml` / `ja.yml`）必须同时补齐，键集合完全一致（`scripts/check-i18n*` 若存在须通过）。

## 8. 测试清单（TDD，先红后绿）

| ID | 用例 | 断言 |
| :-- | :--- | :--- |
| T1 | `callback_budget` | 最坏文件名下的 `xf:` / `xc:` / `sf:` / `sc:` 长度 ≤ 64 |
| T2 | `parse_entry` | 新名解析出 `(group, Some(ts))`；旧名解析出 `(group, None)`；`00_base.json` 等不属于任何组 |
| T3 | `sort_entries` | ts 降序、None 末尾、同 ts 按名升序；输入乱序输出确定 |
| T4 | `group_entries` | 组序固定；空组不出现；`Other` 收未知前缀 |
| T5 | `paginate` | 0 条/1 条/8 条/9 条/37 条的页数与边界；越界页收敛到末页；每页 ≤ 8 |
| T6 | `label_from_config` | xray Reality/XHTTP/HY2、sing-box HY2/TUIC 五种 schema 各 1 例；SNI 缺失省略段；JSON 坏 → 退化不 panic；超长截断到 56 |
| T7 | `format_ts` | `None → "—"`；已知 ts → 固定字符串（用 `TZ=UTC` 或注入，避免时区抖动） |
| T8 | `generate_secure_batch_filename` | 新格式 `batch_{proto}_{ts}_{uuid}_inbounds.json`；`list_inbound_files_by_proto` 对新旧名都命中 |
| T9 | `singbox_delete_files_at` | 删 2 个留 1 个；hy2 端口段被释放；不存在的路径不报错且不误删 |
| T10 | 删除 handler 端到端 | 点是 → 删的正是那一份；同名不存在 → `del_not_found` 且目录不变 |
| T11 | 组级删除 | 删最旧 N 个正是 ts 最小的 N 个；整组删除清空该组且不动别的组 |

## 9. 任务拆解（文件所有权，禁并发写同一文件）

**并行组 1（互不写同一文件）**
- **T1** `src/shared/config_browser.rs` 新建 + 单测（T1–T7）+ `shared/mod.rs` 挂模块
- **T2** `core/xray/config.rs`：`generate_secure_batch_filename` 补 ts（T8）
      　`core/singbox/config.rs`：新增 `delete_files_at`（T9）

**并行组 2（依赖 T1 的 API；互不写同一文件）**
- **T3** `shared/handlers/xray.rs` 改造（分组屏/分页/稳定身份/确认页/组级删除，T10–T11 的 xray 侧）
- **T4** `shared/handlers/singbox.rs` 改造（同上，sing-box 侧）
- **T5** `resources/i18n/{en,zh,ja}.yml` 补 §7 全部 key（三个文件同属一位写者）

**收尾（串行）**
- **T6** 全量门禁：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`（**不新增**警告；基线已有 `runtime.rs:25` UnreachableCall + goldberg unused-dep，不修）、`cargo +nightly nextest run --cargo-profile fast-test`
- **T7** Code review（`code-review-and-quality`：阻塞项/应修/nit 分级）+ 真机验收（`--matrix` 与 Telegram 各看一遍分组屏与分页）

## 10. 验收标准

1. 两屏首屏都变成 ≤6 行的协议分组，行内含条数与最新时间。
2. 进组后每页 ≤8 条，每条都能靠「端口 + 协议 + SNI」认出是哪条线路。
3. 手工 `rm` 掉一个组内文件后再点它 → 报"未找到"，目录其余文件完好（R3 回归测试）。
4. 组级「删最旧 N」删掉的确实是 ts 最小的 N 个（可用 `touch -d`/手工改名构造验证）。
5. xray 新建配置文件名含时间戳；旧格式文件仍出现在列表里、仍可删除。
6. 三语 i18n 键集合一致，无缺失 key 的运行时 `t!` 回退。
7. 门禁三条指令全绿（clippy 口径 = 不新增）。

## 11. 风险与缓解

| 风险 | 缓解 |
| :-- | :--- |
| 改文件名影响未知的下游解析 | §3.3 已用 trace_path + 全仓 grep 核实无解析点；T8 用单测锁住 `list_inbound_files_by_proto` 对新旧名均命中 |
| Telegram `callback_data` 64 字节硬限 | §5.3 预算表 + T1 单测钉死最坏长度 |
| sing-box 与 xray 的 JSON schema 差异导致 label 提取错位 | T6 五例覆盖；提取失败一律退化，不 panic |
| 组内删除与「按数量删除」语义混淆 | 组内 N 个用「本组最旧」措辞并在确认页写明条数；全局「按数量删除」入口文案不变 |
| 旧文件 ts=None 排序在末尾，用户以为丢了 | 组行显示「最新」时间；旧文件在末页可见，且 `group_row_no_time` 明确显示 `—` |
