//! XDNS 官方模式：自有域名 + NS 委派 + UDP 53。
//!
//! 与普通 mKCP 遮罩不同，XDNS 是**独立节点流程**：客户端把 QUIC 流量塞进
//! TXT 查询，经公共解析器打到用户自己的权威 NS（即本机 UDP 53）。
//! 规范：`docs/design/2026-12-02-xdns-official-mode-spec.md`。

use anyhow::Result;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use std::path::Path;

use super::config::{ConfigManager, Proto, run_wwps_core_cmd};
use crate::core::paths::xray;
use crate::core::types::{BatchCreationResult, IpVersion};

/// XDNS 官方模式要求的最低核心版本：`v26.10.21` 起才有对象格式 + DoH/h3。
pub const XDNS_MIN_CORE_VERSION: (u32, u32, u32) = (26, 10, 21);
pub const XDNS_PORT: i32 = 53;
/// `types:[16]` @ `edns0:1232` 推导出的 MTU，保留作为行为锚点（`server_mtu()` 的默认值）。
pub const XDNS_SERVER_MTU: i32 = 900;
pub const XDNS_SERVER_TTI: i32 = 200;
pub const XDNS_TTL: i32 = 200;
pub const XDNS_EDNS0: i32 = 1232;
pub const XDNS_DEFAULT_EDNS0: i32 = XDNS_EDNS0;
pub const XDNS_RR_TYPE_TXT: i32 = 16;
pub const XDNS_DEFAULT_TYPES: [i32; 1] = [XDNS_RR_TYPE_TXT];
/// 一个 `domains` 条目最多承载的域名数（实测 26.11.9 的 `names[]` 多值可用）。
pub const XDNS_MAX_DOMAINS: usize = 3;
/// 上游 JSON 层**不校验** `types`（写错就是静默零吞吐），白名单由我们自己把关。
pub const XDNS_ALLOWED_TYPES: [i32; 4] = [1, 5, 16, 28];
pub const XDNS_MTU_MIN: i32 = 300;
pub const XDNS_MTU_MAX: i32 = 1400;
/// 非 base32 字母表（需核心包含 XTLS/Xray-core#7457；正式版会静默忽略）。
pub const XDNS_ALPHABET_NON_BASE32: &str = "v9u8t0s1rqponmlkjihgfedcba765432";

/// XDNS 上游解析器预设（规范 §6.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XdnsResolver {
    Udp,
    Doh2,
    Doh3,
    /// 阿里 DoH：墙内可达，只出 h2（h3 未验证）。
    DohAli,
    /// 腾讯 DoH：墙内可达，只出 h2（h3 未验证）。
    DohPub,
}

impl XdnsResolver {
    pub const ALL: [XdnsResolver; 5] = [
        Self::Udp,
        Self::Doh2,
        Self::Doh3,
        Self::DohAli,
        Self::DohPub,
    ];

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "udp" => Some(Self::Udp),
            "doh2" => Some(Self::Doh2),
            "doh3" => Some(Self::Doh3),
            "doh_ali" => Some(Self::DohAli),
            "doh_pub" => Some(Self::DohPub),
            _ => None,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Doh2 => "doh2",
            Self::Doh3 => "doh3",
            Self::DohAli => "doh_ali",
            Self::DohPub => "doh_pub",
        }
    }

    pub fn i18n_key(&self) -> &'static str {
        match self {
            Self::Udp => "xray.xdns_resolver_udp",
            Self::Doh2 => "xray.xdns_resolver_doh2",
            Self::Doh3 => "xray.xdns_resolver_doh3",
            Self::DohAli => "xray.xdns_resolver_doh_ali",
            Self::DohPub => "xray.xdns_resolver_doh_pub",
        }
    }

    /// 国内解析器：能穿过墙，但能看到全部 QNAME（= 整条隧道内容）。
    pub fn is_domestic(&self) -> bool {
        matches!(self, Self::DohAli | Self::DohPub)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Udp => "UDP 1.1.1.1",
            Self::Doh2 => "DoH h2",
            Self::Doh3 => "DoH h3",
            Self::DohAli => "AliDNS DoH h2",
            Self::DohPub => "DNSPod DoH h2",
        }
    }

    /// `finalmask` 里 `resolvers` 数组的一项（规范 §6.3 逐字）。
    pub fn settings_json(&self) -> Value {
        match self {
            Self::Udp => json!({"addrs": ["udp://1.1.1.1:53"]}),
            // https:// 必须带 tlsConfig.serverName。
            Self::Doh2 => json!({
                "addrs": ["https://dns.google/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.google"}
            }),
            // h3 的 alpn 必须恰好是 ["h3"]。
            Self::Doh3 => json!({
                "addrs": ["https://dns.google/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.google", "alpn": ["h3"]},
                "quicConfig": {}
            }),
            // 国内 DoH 只出 h2：h3 未实测，不给。
            Self::DohAli => json!({
                "addrs": ["https://dns.alidns.com/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.alidns.com"}
            }),
            Self::DohPub => json!({
                "addrs": ["https://doh.pub/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "doh.pub"}
            }),
        }
    }
}

/// 一个 XDNS 节点的完整可调参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdnsSpec {
    /// 1..=`XDNS_MAX_DOMAINS`，顺序即写进 `names[]` 的顺序。
    pub domains: Vec<String>,
    pub resolver: XdnsResolver,
    /// 上游只拿它做 qtype 过滤；默认 TXT。
    pub types: Vec<i32>,
    pub edns0: i32,
    /// `None` = base32（默认）。非 None 必须 32 个唯一 `a-z0-9`。
    pub alphabet: Option<&'static str>,
}

impl XdnsSpec {
    pub fn new(domains: Vec<String>, resolver: XdnsResolver) -> Self {
        Self {
            domains,
            resolver,
            types: XDNS_DEFAULT_TYPES.to_vec(),
            edns0: XDNS_DEFAULT_EDNS0,
            alphabet: None,
        }
    }

    /// 上游 JSON 层不校验 `types`/`alphabet`，所以这里必须拦死。
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.domains.is_empty() || self.domains.len() > XDNS_MAX_DOMAINS {
            return Err(format!(
                "域名数量必须为 1..={XDNS_MAX_DOMAINS} 个，当前 {} 个",
                self.domains.len()
            ));
        }
        for domain in &self.domains {
            validate_domain_syntax(domain)?;
        }
        if self.types.is_empty() {
            return Err("types 至少要有一个记录类型（推荐 [16]）".to_string());
        }
        for rr_type in &self.types {
            if !XDNS_ALLOWED_TYPES.contains(rr_type) {
                return Err(format!("不支持的记录类型 {rr_type}（只允许 1/5/16/28）"));
            }
        }
        if self.edns0 != 0 && !(512..=4096).contains(&self.edns0) {
            return Err(format!("edns0 必须为 0 或 512..=4096，当前 {}", self.edns0));
        }
        if let Some(alphabet) = self.alphabet {
            validate_alphabet(alphabet)?;
        }
        Ok(())
    }

    /// 由「记录类型 × edns0」容量表取最小值再减 32；300..=1400。
    pub fn server_mtu(&self) -> i32 {
        let capacity = xdns_downlink_capacity(&self.types, self.edns0);
        (capacity as i32)
            .saturating_sub(32)
            .clamp(XDNS_MTU_MIN, XDNS_MTU_MAX)
    }
}

/// 单个域名的**语法级**校验：只挡明显的手误，语义/字符集仍由
/// `AcmeManager::validate_domain` 复核（调用方负责）。
fn validate_domain_syntax(domain: &str) -> std::result::Result<(), String> {
    if domain.is_empty() {
        return Err("域名不能为空".to_string());
    }
    if !domain.is_ascii() {
        return Err(format!("域名 {domain} 只能包含 ASCII 字符"));
    }
    if domain.contains("://") {
        return Err(format!("域名 {domain} 不要带协议前缀（只填主机名）"));
    }
    if domain.contains('/') {
        return Err(format!("域名 {domain} 不要带路径"));
    }
    if domain.contains(':') {
        return Err(format!("域名 {domain} 不要带端口"));
    }
    if domain.chars().any(char::is_whitespace) {
        return Err(format!("域名 {domain} 不能含空格"));
    }
    if domain.len() > 253 {
        return Err(format!("域名 {domain} 超过 253 字符"));
    }
    if !domain.contains('.') {
        return Err(format!("域名 {domain} 至少要有两级（形如 t.example.com）"));
    }
    for label in domain.split('.') {
        if label.is_empty() {
            return Err(format!("域名 {domain} 含空的 label"));
        }
        if label.len() > 63 {
            return Err(format!("域名 {domain} 的 label 超过 63 字符"));
        }
    }
    Ok(())
}

fn validate_alphabet(alphabet: &str) -> std::result::Result<(), String> {
    let bytes = alphabet.as_bytes();
    if bytes.len() != 32 {
        return Err(format!("alphabet 必须是 32 个字符，当前 {}", bytes.len()));
    }
    let mut seen = [false; 36];
    for &byte in bytes {
        let slot = match byte {
            b'a'..=b'z' => (byte - b'a') as usize,
            b'0'..=b'9' => 26 + (byte - b'0') as usize,
            _ => return Err(format!("alphabet 只能含 a-z0-9，出现了 {}", byte as char)),
        };
        if seen[slot] {
            return Err(format!("alphabet 存在重复字符 {}", byte as char));
        }
        seen[slot] = true;
    }
    Ok(())
}

/// 输入解析：逗号（半角/全角）或空白分隔，去空、去重保序，1..=3 个。
pub fn split_xdns_domains(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut domains: Vec<String> = Vec::new();
    for token in input.split(|c: char| c == ',' || c == '，' || c.is_whitespace()) {
        let token = token.trim();
        if token.is_empty() || domains.iter().any(|kept| kept == token) {
            continue;
        }
        domains.push(token.to_string());
    }
    if domains.is_empty() {
        return Err("请至少输入一个域名".to_string());
    }
    if domains.len() > XDNS_MAX_DOMAINS {
        return Err(format!(
            "最多 {XDNS_MAX_DOMAINS} 个域名，当前 {} 个",
            domains.len()
        ));
    }
    for domain in &domains {
        validate_domain_syntax(domain)?;
    }
    Ok(domains)
}

/// 单类型单档容量（官方文档容量表，不反推上游公式——实测对不上）。
fn capacity_for_type(rr_type: i32, edns0: i32) -> Option<usize> {
    let large = edns0 >= XDNS_EDNS0;
    match rr_type {
        // CNAME 视域名长度而定，保守取 A 值。
        1 | 5 => Some(if large { 174 } else { 39 }),
        16 => Some(if large { 932 } else { 215 }),
        28 => Some(if large { 492 } else { 117 }),
        _ => None,
    }
}

/// 配置里所有记录类型的**最小值**；空 `types` 按 TXT 处理。
pub fn xdns_downlink_capacity(types: &[i32], edns0: i32) -> usize {
    let types = if types.is_empty() {
        &XDNS_DEFAULT_TYPES[..]
    } else {
        types
    };
    types
        .iter()
        .filter_map(|rr_type| capacity_for_type(*rr_type, edns0))
        .min()
        .unwrap_or_else(|| capacity_for_type(XDNS_RR_TYPE_TXT, edns0).unwrap_or(0))
}

impl ConfigManager {
    /// `finalmask.udp` 数组里的那一项（规范 §6.1）。
    pub fn build_xdns_mask_json(spec: &XdnsSpec) -> Value {
        let mut domain = json!({
            "names": spec.domains,
            "types": spec.types,
            "edns0": spec.edns0,
        });
        // 只有显式配置时才写；默认（base32）不出现该键。
        if let Some(alphabet) = spec.alphabet {
            domain["alphabet"] = json!(alphabet);
        }
        json!({
            "type": "xdns",
            "settings": {
                "domains": [domain],
                "resolvers": [spec.resolver.settings_json()],
                "extraPoll": 1
            }
        })
    }

    /// 完整 XDNS inbound：在 mKCP alone 基础上换成 xdns 遮罩，并按 spec 推导 MTU。
    pub fn build_xdns_inbound(
        tag: &str,
        uuid: &str,
        email: &str,
        ip_version: IpVersion,
        spec: &XdnsSpec,
        decryption: &str,
    ) -> Value {
        // 复用 mKCP inbound 骨架（listen/settings/sniffing 完全一致），只覆写三处。
        let mut inbound =
            Self::build_kcp_inbound(tag, XDNS_PORT, uuid, email, ip_version, &[], decryption);
        let stream = &mut inbound["streamSettings"];
        stream["finalmask"]["udp"] = json!([Self::build_xdns_mask_json(spec)]);
        stream["kcpSettings"]["mtu"] = json!(spec.server_mtu());
        stream["kcpSettings"]["tti"] = json!(XDNS_SERVER_TTI);
        inbound
    }

    /// vless 链接。规范 §6.2：**不携带** MTU/TTI，客户端靠提示手动设置。
    #[allow(clippy::too_many_arguments)]
    pub fn generate_xdns_client_link(
        uuid: &str,
        host: &str,
        email: &str,
        ip_version: IpVersion,
        spec: &XdnsSpec,
        encryption: &str,
    ) -> String {
        let finalmask = json!({"udp": [Self::build_xdns_mask_json(spec)]});
        let fm_encoded = utf8_percent_encode(
            &serde_json::to_string(&finalmask).unwrap(),
            NON_ALPHANUMERIC,
        )
        .to_string();

        let fmt_host = if ip_version.is_ipv6_primary() {
            format!("[{}]", host)
        } else {
            host.to_string()
        };
        let encoded_email = utf8_percent_encode(email, NON_ALPHANUMERIC).to_string();
        let encoded_encryption = utf8_percent_encode(encryption, NON_ALPHANUMERIC).to_string();

        format!(
            "vless://{}@{}:{}?encryption={}&type=kcp&security=none&fm={}#{}",
            uuid, fmt_host, XDNS_PORT, encoded_encryption, fm_encoded, encoded_email
        )
    }

    /// 生成单个 XDNS 节点并落盘。
    ///
    /// 懒决策：不新增 `Proto::Xdns`，复用 `Proto::Kcp` 的 `batch_kcp_*` 文件名，
    /// 节点身份靠 `XDNS-` tag 识别。
    pub async fn create_xdns_node(
        spec: &XdnsSpec,
        ip_version: IpVersion,
    ) -> Result<BatchCreationResult> {
        // 上游不校验 types/alphabet，生成前必须自己拦。
        spec.validate().map_err(anyhow::Error::msg)?;

        let uuid = Self::generate_wwps_uuid().await?;
        let (decryption, encryption) = Self::generate_vless_encryption_keys().await?;
        let uuid_short = Self::uuid_short_prefix(&uuid);

        let (ip, ipv6) = tokio::join!(
            crate::core::system::SystemMonitor::get_public_ip(),
            crate::core::system::SystemMonitor::get_public_ipv6(),
        );
        let (host, _) = Self::resolve_public_hosts(ip_version, ip, ipv6)?;

        let tag = format!("XDNS-{}", uuid_short);
        let email = format!("{}-vless-xdns-{}", uuid_short, spec.resolver.code());

        if let Err(e) =
            crate::core::system::maintenance::MaintenanceManager::allow_port(XDNS_PORT as u16).await
        {
            log::warn!("XDNS: 放行 UDP {} 失败（继续生成节点）: {}", XDNS_PORT, e);
        }

        let inbound = Self::build_xdns_inbound(&tag, &uuid, &email, ip_version, spec, &decryption);
        let link =
            Self::generate_xdns_client_link(&uuid, &host, &email, ip_version, spec, &encryption);

        Self::create_standalone_config(vec![inbound], vec![link], Proto::Kcp).await
    }
}

/// 解析 `wwps-core version` 输出里的第一个 `X.Y.Z`。
///
/// 形如 `Xray 26.10.21 (go1.24.0 linux/amd64)` 或 `wwps-core 26.10.21`；
/// 前后缀（`v`、`-dev`）不影响，只要三段数字本身连续。
pub(crate) fn parse_core_version(output: &str) -> Option<(u32, u32, u32)> {
    for token in output.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let (Ok(major), Ok(minor), Ok(patch)) = (
            parts[0].parse::<u32>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<u32>(),
        ) else {
            continue;
        };
        return Some((major, minor, patch));
    }
    None
}

/// 手写三段版本比较：`actual` 是否严格小于 `min`。
pub(crate) fn version_is_older(actual: (u32, u32, u32), min: (u32, u32, u32)) -> bool {
    actual.0 < min.0
        || (actual.0 == min.0 && (actual.1 < min.1 || (actual.1 == min.1 && actual.2 < min.2)))
}

/// 预检失败原因。
///
/// 为什么是类型而不是 `anyhow`：三种失败各有一条 i18n 文案（规范 §7 表格），
/// UI 层要按原因选键；把中文写进 core 会让 en/ja 用户看到中文提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XdnsPreflightError {
    /// 核心版本过低或读不出（附带读到的版本号/原因）。
    CoreVersion(String),
    /// UDP 53 被占用。
    PortBusy,
    /// 已存在 XDNS 节点。
    Exists,
}

impl std::fmt::Display for XdnsPreflightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (major, minor, patch) = XDNS_MIN_CORE_VERSION;
        match self {
            Self::CoreVersion(actual) => write!(
                f,
                "核心版本 {actual} 低于 XDNS 最低要求 {major}.{minor}.{patch}"
            ),
            Self::PortBusy => {
                write!(
                    f,
                    "UDP 53 被占用（常见：systemd-resolved / AdGuard Home / dnsmasq）"
                )
            }
            Self::Exists => write!(f, "已存在 XDNS 节点，请先删除后再创建"),
        }
    }
}

impl std::error::Error for XdnsPreflightError {}

/// 阻断项 1：核心版本必须 ≥ `26.10.21`。
pub(crate) async fn check_core_version() -> Result<(), XdnsPreflightError> {
    let output = run_wwps_core_cmd(&["version"])
        .await
        .map_err(|e| XdnsPreflightError::CoreVersion(format!("无法读取（{e}）")))?;
    let Some(version) = parse_core_version(&output) else {
        return Err(XdnsPreflightError::CoreVersion(format!(
            "无法解析（{}）",
            output.trim()
        )));
    };
    if version_is_older(version, XDNS_MIN_CORE_VERSION) {
        let (major, minor, patch) = version;
        return Err(XdnsPreflightError::CoreVersion(format!(
            "{major}.{minor}.{patch}"
        )));
    }
    Ok(())
}

/// UDP 端口能否绑定。抽成独立函数是为了测试能用临时端口，不碰真实 53。
pub(crate) async fn udp_bind_ok(addr: &str) -> bool {
    tokio::net::UdpSocket::bind(addr).await.is_ok()
}

/// 阻断项 2：UDP 53 可用（先 IPv4，再 IPv6）。
pub(crate) async fn check_udp_port_53() -> Result<(), XdnsPreflightError> {
    if udp_bind_ok("0.0.0.0:53").await || udp_bind_ok("[::]:53").await {
        return Ok(());
    }
    Err(XdnsPreflightError::PortBusy)
}

/// 目录里是否已有 XDNS 节点（`XDNS-` tag 或 UDP 53 入站）。
pub(crate) fn dir_has_xdns(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(|entry| entry.ok()).any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.ends_with("_inbounds.json") || name.starts_with("00_") {
            return false;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            return false;
        };
        let Ok(config) = serde_json::from_str::<Value>(&content) else {
            return false;
        };
        config["inbounds"]
            .as_array()
            .map(|inbounds| inbounds.iter().any(inbound_is_xdns))
            .unwrap_or(false)
    })
}

fn inbound_is_xdns(inbound: &Value) -> bool {
    inbound["tag"]
        .as_str()
        .map(|tag| tag.starts_with("XDNS-"))
        .unwrap_or(false)
        || inbound["port"].as_i64() == Some(XDNS_PORT as i64)
}

/// 阻断项 3：同一公网 IP 只允许 1 个 XDNS 节点。
pub(crate) async fn check_existing_xdns() -> Result<(), XdnsPreflightError> {
    if dir_has_xdns(Path::new(xray::CONF_DIR)) {
        return Err(XdnsPreflightError::Exists);
    }
    Ok(())
}

/// XDNS 生成前的预检：任一阻断项失败即返回 Err。
///
/// 非阻断提示（`#7507` 安全警告、NS/A 未命中）不在这里拼中文，
/// 由 UI 层用 `xray.xdns_warn_*` 文案发送，保证三语言一致。
pub async fn preflight_xdns() -> Result<(), XdnsPreflightError> {
    check_core_version().await?;
    check_udp_port_53().await?;
    check_existing_xdns().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::IpVersion;
    use percent_encoding::percent_decode_str;
    use serde_json::json;

    const DOMAIN: &str = "t.example.com";
    const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";
    const EMAIL: &str = "550e8400-vless-xdns-udp";
    const DECRYPTION: &str = "wwps-decryption-test-key.native.600s.Zm9vYmFy";
    const ENCRYPTION: &str = "wwps-encryption-test-key.native.0rtt.Zm9vYmFy";

    fn spec_of(domains: &[&str], resolver: XdnsResolver) -> XdnsSpec {
        XdnsSpec::new(domains.iter().map(|d| (*d).to_string()).collect(), resolver)
    }

    fn default_spec(resolver: XdnsResolver) -> XdnsSpec {
        spec_of(&[DOMAIN], resolver)
    }

    #[test]
    fn test_xdns_resolver_presets_match_spec() {
        assert_eq!(
            XdnsResolver::Udp.settings_json(),
            json!({"addrs": ["udp://1.1.1.1:53"]})
        );
        assert_eq!(
            XdnsResolver::Doh2.settings_json(),
            json!({
                "addrs": ["https://dns.google/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.google"}
            })
        );
        assert_eq!(
            XdnsResolver::Doh3.settings_json(),
            json!({
                "addrs": ["https://dns.google/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.google", "alpn": ["h3"]},
                "quicConfig": {}
            })
        );
        assert_eq!(
            XdnsResolver::DohAli.settings_json(),
            json!({
                "addrs": ["https://dns.alidns.com/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "dns.alidns.com"}
            })
        );
        assert_eq!(
            XdnsResolver::DohPub.settings_json(),
            json!({
                "addrs": ["https://doh.pub/dns-query"],
                "worker": 32,
                "tlsConfig": {"serverName": "doh.pub"}
            })
        );
    }

    /// 国内 DoH 只出 h2：带了 alpn/quicConfig 就说明写错档了。
    #[test]
    fn test_xdns_domestic_resolvers_are_h2_only() {
        for resolver in [XdnsResolver::DohAli, XdnsResolver::DohPub] {
            let settings = resolver.settings_json();
            assert_eq!(settings["worker"], 32, "{resolver:?}");
            let server_name = settings["tlsConfig"]["serverName"]
                .as_str()
                .unwrap_or_default();
            let addr = settings["addrs"][0].as_str().unwrap_or_default();
            assert!(addr.starts_with("https://"), "{addr}");
            assert!(
                addr.contains(server_name),
                "{resolver:?} 的 serverName 应与 URL host 一致"
            );
            assert!(
                settings.get("quicConfig").is_none(),
                "{resolver:?} 不能带 quicConfig"
            );
            assert!(
                settings["tlsConfig"].get("alpn").is_none(),
                "{resolver:?} 不能带 alpn"
            );
        }
    }

    #[test]
    fn test_xdns_resolver_code_roundtrip() {
        assert_eq!(XdnsResolver::ALL.len(), 5);
        for resolver in XdnsResolver::ALL {
            assert_eq!(XdnsResolver::from_code(resolver.code()), Some(resolver));
            assert!(!resolver.label().is_empty());
        }
        assert_eq!(XdnsResolver::from_code("udp"), Some(XdnsResolver::Udp));
        assert_eq!(XdnsResolver::from_code("doh2"), Some(XdnsResolver::Doh2));
        assert_eq!(XdnsResolver::from_code("doh3"), Some(XdnsResolver::Doh3));
        assert_eq!(
            XdnsResolver::from_code("doh_ali"),
            Some(XdnsResolver::DohAli)
        );
        assert_eq!(
            XdnsResolver::from_code("doh_pub"),
            Some(XdnsResolver::DohPub)
        );
        assert_eq!(XdnsResolver::from_code("tcp"), None);
        assert_eq!(XdnsResolver::from_code(""), None);
        assert_eq!(XdnsResolver::Udp.label(), "UDP 1.1.1.1");
        assert_eq!(XdnsResolver::Doh2.label(), "DoH h2");
        assert_eq!(XdnsResolver::Doh3.label(), "DoH h3");
    }

    #[test]
    fn test_xdns_resolver_i18n_keys() {
        let keys: Vec<&str> = XdnsResolver::ALL.iter().map(|r| r.i18n_key()).collect();
        assert_eq!(
            keys,
            vec![
                "xray.xdns_resolver_udp",
                "xray.xdns_resolver_doh2",
                "xray.xdns_resolver_doh3",
                "xray.xdns_resolver_doh_ali",
                "xray.xdns_resolver_doh_pub",
            ]
        );
    }

    #[test]
    fn test_xdns_resolver_is_domestic() {
        assert!(!XdnsResolver::Udp.is_domestic());
        assert!(!XdnsResolver::Doh2.is_domestic());
        assert!(!XdnsResolver::Doh3.is_domestic());
        assert!(XdnsResolver::DohAli.is_domestic());
        assert!(XdnsResolver::DohPub.is_domestic());
    }

    #[test]
    fn test_xdns_split_domains_accepts_all_separators() {
        assert_eq!(
            split_xdns_domains("a.com,b.com").unwrap(),
            vec!["a.com", "b.com"]
        );
        assert_eq!(
            split_xdns_domains("a.com b.com").unwrap(),
            vec!["a.com", "b.com"]
        );
        assert_eq!(
            split_xdns_domains("a.com，b.com").unwrap(),
            vec!["a.com", "b.com"]
        );
        assert_eq!(split_xdns_domains("t.example.com").unwrap().len(), 1);
        // 混杂分隔符 + 换行。
        assert_eq!(
            split_xdns_domains(" a.com,\nb.com ， \tc.org ").unwrap(),
            vec!["a.com", "b.com", "c.org"]
        );
    }

    #[test]
    fn test_xdns_split_domains_dedupes_in_order() {
        assert_eq!(
            split_xdns_domains(" a.com , a.com ").unwrap(),
            vec!["a.com"]
        );
        assert_eq!(
            split_xdns_domains("a.com,b.com,a.com").unwrap(),
            vec!["a.com", "b.com"]
        );
    }

    #[test]
    fn test_xdns_split_domains_rejects() {
        assert!(split_xdns_domains("").is_err(), "空串必须报错");
        assert!(split_xdns_domains("   ,  ").is_err(), "只有分隔符必须报错");
        assert!(
            split_xdns_domains("a.com,b.com,c.org,d.net").is_err(),
            "超过 3 个必须报错"
        );
        assert!(
            split_xdns_domains("http://x/y").is_err(),
            "带 scheme/path 必须报错"
        );
        assert!(split_xdns_domains("a.com:8443").is_err(), "带端口必须报错");
        assert!(split_xdns_domains("localhost").is_err(), "缺 . 必须报错");
        assert!(
            split_xdns_domains(&format!("{}.com", "a".repeat(64))).is_err(),
            "label 超 63 必须报错"
        );
        // 报错文案是中文（UI 直接展示）。
        let err = split_xdns_domains("a.com,b.com,c.org,d.net").unwrap_err();
        assert!(err.contains('个'), "{err}");
    }

    #[test]
    fn test_xdns_spec_validate_accepts_defaults() {
        let spec = default_spec(XdnsResolver::Udp);
        assert_eq!(spec.types, vec![16]);
        assert_eq!(spec.edns0, XDNS_DEFAULT_EDNS0);
        assert_eq!(spec.alphabet, None);
        assert_eq!(spec.validate(), Ok(()));

        // edns0:0 表示交给上游默认，合法。
        let mut spec = default_spec(XdnsResolver::Udp);
        spec.edns0 = 0;
        assert_eq!(spec.validate(), Ok(()));

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.edns0 = 512;
        assert_eq!(spec.validate(), Ok(()));

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.alphabet = Some(XDNS_ALPHABET_NON_BASE32);
        assert_eq!(spec.validate(), Ok(()));

        let spec = spec_of(&["a.com", "b.com", "c.org"], XdnsResolver::DohPub);
        assert_eq!(spec.validate(), Ok(()));
    }

    #[test]
    fn test_xdns_spec_validate_rejects() {
        let mut spec = default_spec(XdnsResolver::Udp);
        spec.types = vec![99];
        assert!(spec.validate().is_err(), "types:[99] 必须拦");

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.types = vec![];
        assert!(spec.validate().is_err(), "空 types 必须拦");

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.edns0 = 5000;
        assert!(spec.validate().is_err(), "edns0:5000 必须拦");

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.edns0 = 500;
        assert!(spec.validate().is_err(), "edns0:500 必须拦");

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.alphabet = Some("v9u8t0s1rqponmlkjihgfedcba76543");
        assert!(spec.validate().is_err(), "31 字符 alphabet 必须拦");

        let mut spec = default_spec(XdnsResolver::Udp);
        spec.alphabet = Some("v9u8t0s1rqponmlkjihgfedcba765433");
        assert!(spec.validate().is_err(), "重复字符 alphabet 必须拦");

        let spec = spec_of(&["a.com", "b.com", "c.org", "d.net"], XdnsResolver::Udp);
        assert!(spec.validate().is_err(), "4 个域名必须拦");

        let spec = spec_of(&[], XdnsResolver::Udp);
        assert!(spec.validate().is_err(), "0 个域名必须拦");

        let spec = spec_of(&["http://x/y"], XdnsResolver::Udp);
        assert!(spec.validate().is_err(), "带 scheme 的域名必须拦");
    }

    #[test]
    fn test_xdns_downlink_capacity_table() {
        // edns0 >= 1232 一档
        assert_eq!(xdns_downlink_capacity(&[1], 1232), 174);
        assert_eq!(xdns_downlink_capacity(&[5], 1232), 174, "CNAME 保守取 A 值");
        assert_eq!(xdns_downlink_capacity(&[16], 1232), 932);
        assert_eq!(xdns_downlink_capacity(&[28], 1232), 492);
        // edns0 < 1232（含 512）一档
        assert_eq!(xdns_downlink_capacity(&[1], 512), 39);
        assert_eq!(xdns_downlink_capacity(&[5], 512), 39);
        assert_eq!(xdns_downlink_capacity(&[16], 512), 215);
        assert_eq!(xdns_downlink_capacity(&[28], 512), 117);
        // 空 types 按 TXT
        assert_eq!(xdns_downlink_capacity(&[], 1232), 932);
        // 取最小值
        assert_eq!(xdns_downlink_capacity(&[16, 1], 1232), 174);
        assert_eq!(xdns_downlink_capacity(&[16, 28], 1232), 492);
    }

    #[test]
    fn test_xdns_server_mtu_is_derived() {
        let txt = default_spec(XdnsResolver::Udp);
        assert_eq!(txt.server_mtu(), 900, "TXT@1232 必须锁死 900");
        assert_eq!(txt.server_mtu(), XDNS_SERVER_MTU);

        for rr_type in [1, 28] {
            let mut spec = default_spec(XdnsResolver::Udp);
            spec.types = vec![rr_type];
            assert!(
                spec.server_mtu() < 900,
                "type {rr_type} 的 MTU 必须小于 900（实际 {}）",
                spec.server_mtu()
            );
            assert!(spec.server_mtu() >= XDNS_MTU_MIN);
        }

        let mut a_only = default_spec(XdnsResolver::Udp);
        a_only.types = vec![1];

        let mut both = default_spec(XdnsResolver::Udp);
        both.types = vec![16, 1];
        assert_eq!(
            both.server_mtu(),
            a_only.server_mtu(),
            "多类型取最小值 ⇒ 结果等于最保守的单一类型"
        );
        assert!(
            both.server_mtu() < txt.server_mtu(),
            "A+TXT 必须比纯 TXT 更小"
        );
        assert_eq!(
            both.server_mtu(),
            XDNS_MTU_MIN,
            "A 记录容量 174-32=142 低于下限，落到 300"
        );

        // edns0 掉到 512 一档后 TXT 容量 215-32=183 → 下限 300。
        let mut small = default_spec(XdnsResolver::Udp);
        small.edns0 = 512;
        assert_eq!(small.server_mtu(), XDNS_MTU_MIN);
    }

    #[test]
    fn test_xdns_mask_json_shape() {
        let mask = ConfigManager::build_xdns_mask_json(&default_spec(XdnsResolver::Doh2));
        assert_eq!(mask["type"], "xdns");
        assert_eq!(
            mask["settings"]["domains"],
            json!([{"names": [DOMAIN], "types": [16], "edns0": 1232}])
        );
        assert_eq!(
            mask["settings"]["resolvers"],
            json!([XdnsResolver::Doh2.settings_json()])
        );
        assert_eq!(mask["settings"]["extraPoll"], 1);
    }

    #[test]
    fn test_xdns_mask_json_multi_domain_keeps_order() {
        let spec = spec_of(
            &["t.example.com", "t2.example.org", "t3.example.net"],
            XdnsResolver::DohAli,
        );
        let mask = ConfigManager::build_xdns_mask_json(&spec);
        let domains = mask["settings"]["domains"].as_array().expect("domains");
        assert_eq!(domains.len(), 1, "多域名写进同一个 domains 条目");
        assert_eq!(
            domains[0]["names"],
            json!(["t.example.com", "t2.example.org", "t3.example.net"]),
            "names 顺序必须与输入一致"
        );
        assert_eq!(domains[0]["types"], json!([16]));
        assert_eq!(domains[0]["edns0"], 1232);
        assert!(
            domains[0].get("alphabet").is_none(),
            "alphabet=None 时 JSON 里不能出现该键"
        );
        assert_eq!(
            mask["settings"]["resolvers"],
            json!([XdnsResolver::DohAli.settings_json()]),
            "resolvers 仍然只有一项"
        );
    }

    #[test]
    fn test_xdns_mask_json_carries_alphabet_when_set() {
        let mut spec = default_spec(XdnsResolver::Udp);
        spec.alphabet = Some(XDNS_ALPHABET_NON_BASE32);
        let mask = ConfigManager::build_xdns_mask_json(&spec);
        let alphabet = mask["settings"]["domains"][0]["alphabet"]
            .as_str()
            .expect("alphabet 键必须存在");
        assert_eq!(alphabet, XDNS_ALPHABET_NON_BASE32);
        assert_eq!(alphabet.chars().count(), 32);
    }

    #[test]
    fn test_xdns_mask_json_carries_custom_types_and_edns0() {
        let mut spec = default_spec(XdnsResolver::Udp);
        spec.types = vec![16, 28];
        spec.edns0 = 0;
        let mask = ConfigManager::build_xdns_mask_json(&spec);
        assert_eq!(mask["settings"]["domains"][0]["types"], json!([16, 28]));
        assert_eq!(mask["settings"]["domains"][0]["edns0"], 0);
    }

    #[test]
    fn test_xdns_inbound_base_shape() {
        let spec = default_spec(XdnsResolver::Udp);
        let inbound = ConfigManager::build_xdns_inbound(
            "XDNS-550e8400",
            UUID,
            EMAIL,
            IpVersion::IPv4,
            &spec,
            DECRYPTION,
        );

        assert_eq!(inbound["listen"], "0.0.0.0");
        assert_eq!(inbound["port"], 53);
        assert_eq!(inbound["protocol"], "vless");
        assert_eq!(inbound["tag"], "XDNS-550e8400");
        assert_eq!(inbound["settings"]["clients"][0]["id"], UUID);
        assert_eq!(inbound["settings"]["clients"][0]["email"], EMAIL);
        assert_eq!(inbound["settings"]["decryption"], DECRYPTION);

        let stream = &inbound["streamSettings"];
        assert_eq!(stream["network"], "kcp");
        assert_eq!(stream["security"], "none");
        assert!(stream.get("tlsSettings").is_none());
        assert_eq!(stream["kcpSettings"]["mtu"], 900);
        assert_eq!(stream["kcpSettings"]["tti"], 200);
        assert_eq!(stream["kcpSettings"]["uplinkCapacity"], 5);
        assert_eq!(stream["kcpSettings"]["downlinkCapacity"], 20);
        assert_eq!(stream["kcpSettings"]["cwndMultiplier"], 1);
        assert_eq!(stream["kcpSettings"]["maxSendingWindow"], 2097152);

        let udp = stream["finalmask"]["udp"].as_array().expect("udp 数组");
        assert_eq!(udp.len(), 1, "独立流程只有 xdns 一项");
        assert_eq!(udp[0], ConfigManager::build_xdns_mask_json(&spec));

        assert_eq!(inbound["sniffing"]["enabled"], true);
        assert_eq!(
            inbound["sniffing"]["destOverride"],
            json!(["http", "tls", "quic"])
        );
        assert_eq!(inbound["sniffing"]["metadataOnly"], false);
    }

    #[test]
    fn test_xdns_inbound_mtu_follows_spec() {
        let mut spec = default_spec(XdnsResolver::Udp);
        spec.types = vec![1];
        let inbound = ConfigManager::build_xdns_inbound(
            "XDNS-1",
            UUID,
            EMAIL,
            IpVersion::IPv4,
            &spec,
            DECRYPTION,
        );
        assert_eq!(
            inbound["streamSettings"]["kcpSettings"]["mtu"],
            json!(spec.server_mtu())
        );
        assert!(spec.server_mtu() < 900);
        assert_eq!(inbound["streamSettings"]["kcpSettings"]["tti"], 200);
    }

    #[test]
    fn test_xdns_inbound_ipv6_listen() {
        for ip_version in [IpVersion::IPv6, IpVersion::SplitStackV6Primary] {
            let inbound = ConfigManager::build_xdns_inbound(
                "XDNS-550e8400",
                UUID,
                EMAIL,
                ip_version,
                &default_spec(XdnsResolver::Udp),
                DECRYPTION,
            );
            assert_eq!(inbound["listen"], "::", "{ip_version:?} 应监听 ::");
        }
    }

    #[test]
    fn test_xdns_client_link_carries_finalmask() {
        let spec = default_spec(XdnsResolver::Doh3);
        let link = ConfigManager::generate_xdns_client_link(
            UUID,
            "203.0.113.1",
            EMAIL,
            IpVersion::IPv4,
            &spec,
            ENCRYPTION,
        );

        assert!(
            link.starts_with(&format!("vless://{UUID}@203.0.113.1:53?")),
            "{link}"
        );
        assert!(link.contains("type=kcp"));
        assert!(link.contains("security=none"));
        assert!(!link.contains("security=tls"));
        // 规范 §6.2：链接不携带 MTU/TTI。
        assert!(!link.contains("mtu="), "{link}");
        assert!(!link.contains("tti="), "{link}");
        assert!(link.ends_with(&format!(
            "#{}",
            utf8_percent_encode(EMAIL, NON_ALPHANUMERIC)
        )));

        let fm_encoded = link
            .split("&fm=")
            .nth(1)
            .and_then(|rest| rest.split('#').next())
            .expect("链接必须带 fm=");
        let fm_decoded = percent_decode_str(fm_encoded).decode_utf8().unwrap();
        let fm: Value = serde_json::from_str(&fm_decoded).unwrap();
        assert_eq!(
            fm,
            json!({"udp": [ConfigManager::build_xdns_mask_json(&spec)]})
        );
    }

    #[test]
    fn test_xdns_client_link_brackets_ipv6_host() {
        let link = ConfigManager::generate_xdns_client_link(
            UUID,
            "2001:db8::1",
            EMAIL,
            IpVersion::IPv6,
            &default_spec(XdnsResolver::Udp),
            ENCRYPTION,
        );
        assert!(
            link.starts_with(&format!("vless://{UUID}@[2001:db8::1]:53?")),
            "{link}"
        );
    }

    #[test]
    fn test_xdns_parse_core_version_forms() {
        for (output, expected) in [
            ("Xray 26.10.21 (go1.24.0 linux/amd64)", Some((26, 10, 21))),
            ("wwps-core 26.11.9\n", Some((26, 11, 9))),
            ("v26.9.30", Some((26, 9, 30))),
            ("Xray 26.10.21-dev", Some((26, 10, 21))),
            ("no version here", None),
        ] {
            assert_eq!(parse_core_version(output), expected, "输出: {output}");
        }
    }

    #[test]
    fn test_xdns_version_is_older() {
        assert!(!version_is_older((26, 10, 21), XDNS_MIN_CORE_VERSION));
        assert!(!version_is_older((27, 0, 0), XDNS_MIN_CORE_VERSION));
        assert!(!version_is_older((26, 11, 0), XDNS_MIN_CORE_VERSION));
        assert!(version_is_older((26, 10, 20), XDNS_MIN_CORE_VERSION));
        assert!(version_is_older((26, 9, 30), XDNS_MIN_CORE_VERSION));
        assert!(version_is_older((25, 99, 99), XDNS_MIN_CORE_VERSION));
    }

    #[tokio::test]
    async fn test_xdns_udp_bind_ok() {
        // 端口 0 让内核挑一个空闲端口，测试不依赖 53 是否被占用。
        assert!(udp_bind_ok("127.0.0.1:0").await);
        assert!(!udp_bind_ok("256.0.0.1:0").await);
    }

    fn make_temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("aegis-xdns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_inbounds(dir: &std::path::Path, name: &str, inbound: Value) {
        let content = serde_json::to_string_pretty(&json!({"inbounds": [inbound]})).unwrap();
        std::fs::write(dir.join(name), content).unwrap();
    }

    /// 三种阻断原因都必须有可读文案，并且互不相同（UI 按原因选 i18n 键）。
    #[test]
    fn test_xdns_preflight_error_display_is_distinct() {
        let cases = [
            XdnsPreflightError::CoreVersion("26.9.30".to_string()),
            XdnsPreflightError::PortBusy,
            XdnsPreflightError::Exists,
        ];
        let texts: Vec<String> = cases.iter().map(|e| e.to_string()).collect();
        for (i, text) in texts.iter().enumerate() {
            assert!(!text.trim().is_empty(), "{:?} 文案为空", cases[i]);
        }
        for i in 0..texts.len() {
            for j in (i + 1)..texts.len() {
                assert_ne!(
                    texts[i], texts[j],
                    "文案重复: {:?} / {:?}",
                    cases[i], cases[j]
                );
            }
        }
        assert!(texts[0].contains("26.9.30"), "{}", texts[0]);
        assert!(texts[1].contains("53"), "{}", texts[1]);
    }

    #[test]
    fn test_xdns_dir_has_xdns_detects_tag_and_port() {
        let dir = make_temp_dir("tag");
        write_inbounds(
            &dir,
            "batch_kcp_aaaabbbb_inbounds.json",
            json!({"tag": "XDNS-aaaa", "port": 53}),
        );
        assert!(dir_has_xdns(&dir));
        std::fs::remove_dir_all(&dir).unwrap();

        let dir = make_temp_dir("port");
        write_inbounds(
            &dir,
            "batch_kcp_ccccdddd_inbounds.json",
            json!({"tag": "KCP-1-cccc", "port": 53}),
        );
        assert!(dir_has_xdns(&dir), "port 53 的入站也算已有 XDNS");
        std::fs::remove_dir_all(&dir).unwrap();

        let dir = make_temp_dir("clean");
        write_inbounds(
            &dir,
            "batch_kcp_eeeeffff_inbounds.json",
            json!({"tag": "KCP-1-eeee", "port": 12345}),
        );
        assert!(!dir_has_xdns(&dir));
        assert!(!dir_has_xdns(&dir.join("missing")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
