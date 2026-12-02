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
pub const XDNS_SERVER_MTU: i32 = 900;
pub const XDNS_SERVER_TTI: i32 = 200;
pub const XDNS_TTL: i32 = 200;
pub const XDNS_EDNS0: i32 = 1232;
pub const XDNS_RR_TYPE_TXT: i32 = 16;

/// XDNS 上游解析器预设（规范 §6.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XdnsResolver {
    Udp,
    Doh2,
    Doh3,
}

impl XdnsResolver {
    pub const ALL: [XdnsResolver; 3] = [Self::Udp, Self::Doh2, Self::Doh3];

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "udp" => Some(Self::Udp),
            "doh2" => Some(Self::Doh2),
            "doh3" => Some(Self::Doh3),
            _ => None,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Doh2 => "doh2",
            Self::Doh3 => "doh3",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Udp => "UDP 1.1.1.1",
            Self::Doh2 => "DoH h2",
            Self::Doh3 => "DoH h3",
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
        }
    }
}

impl ConfigManager {
    /// `finalmask.udp` 数组里的那一项（规范 §6.1）。
    pub fn build_xdns_mask_json(domain: &str, resolver: &XdnsResolver) -> Value {
        json!({
            "type": "xdns",
            "settings": {
                "domains": [{
                    "names": [domain],
                    "types": [XDNS_RR_TYPE_TXT],
                    "edns0": XDNS_EDNS0
                }],
                "resolvers": [resolver.settings_json()],
                "extraPoll": 1
            }
        })
    }

    /// 完整 XDNS inbound：在 mKCP alone 基础上换成 xdns 遮罩，并把 MTU/TTI 调低。
    pub fn build_xdns_inbound(
        tag: &str,
        uuid: &str,
        email: &str,
        ip_version: IpVersion,
        domain: &str,
        resolver: &XdnsResolver,
        decryption: &str,
    ) -> Value {
        // 复用 mKCP inbound 骨架（listen/settings/sniffing 完全一致），只覆写三处。
        let mut inbound =
            Self::build_kcp_inbound(tag, XDNS_PORT, uuid, email, ip_version, &[], decryption);
        let stream = &mut inbound["streamSettings"];
        stream["finalmask"]["udp"] = json!([Self::build_xdns_mask_json(domain, resolver)]);
        stream["kcpSettings"]["mtu"] = json!(XDNS_SERVER_MTU);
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
        domain: &str,
        resolver: &XdnsResolver,
        encryption: &str,
    ) -> String {
        let finalmask = json!({"udp": [Self::build_xdns_mask_json(domain, resolver)]});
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
        domain: &str,
        resolver: &XdnsResolver,
        ip_version: IpVersion,
    ) -> Result<BatchCreationResult> {
        let uuid = Self::generate_wwps_uuid().await?;
        let (decryption, encryption) = Self::generate_vless_encryption_keys().await?;
        let uuid_short = Self::uuid_short_prefix(&uuid);

        let (ip, ipv6) = tokio::join!(
            crate::core::system::SystemMonitor::get_public_ip(),
            crate::core::system::SystemMonitor::get_public_ipv6(),
        );
        let (host, _) = Self::resolve_public_hosts(ip_version, ip, ipv6)?;

        let tag = format!("XDNS-{}", uuid_short);
        let email = format!("{}-vless-xdns-{}", uuid_short, resolver.code());

        if let Err(e) =
            crate::core::system::maintenance::MaintenanceManager::allow_port(XDNS_PORT as u16).await
        {
            log::warn!("XDNS: 放行 UDP {} 失败（继续生成节点）: {}", XDNS_PORT, e);
        }

        let inbound = Self::build_xdns_inbound(
            &tag,
            &uuid,
            &email,
            ip_version,
            domain,
            resolver,
            &decryption,
        );
        let link = Self::generate_xdns_client_link(
            &uuid,
            &host,
            &email,
            ip_version,
            domain,
            resolver,
            &encryption,
        );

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
    }

    #[test]
    fn test_xdns_resolver_code_roundtrip() {
        assert_eq!(XdnsResolver::ALL.len(), 3);
        for resolver in XdnsResolver::ALL {
            assert_eq!(XdnsResolver::from_code(resolver.code()), Some(resolver));
        }
        assert_eq!(XdnsResolver::from_code("udp"), Some(XdnsResolver::Udp));
        assert_eq!(XdnsResolver::from_code("doh2"), Some(XdnsResolver::Doh2));
        assert_eq!(XdnsResolver::from_code("doh3"), Some(XdnsResolver::Doh3));
        assert_eq!(XdnsResolver::from_code("tcp"), None);
        assert_eq!(XdnsResolver::from_code(""), None);
        assert_eq!(XdnsResolver::Udp.label(), "UDP 1.1.1.1");
        assert_eq!(XdnsResolver::Doh2.label(), "DoH h2");
        assert_eq!(XdnsResolver::Doh3.label(), "DoH h3");
    }

    #[test]
    fn test_xdns_mask_json_shape() {
        let mask = ConfigManager::build_xdns_mask_json(DOMAIN, &XdnsResolver::Doh2);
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
    fn test_xdns_inbound_base_shape() {
        let inbound = ConfigManager::build_xdns_inbound(
            "XDNS-550e8400",
            UUID,
            EMAIL,
            IpVersion::IPv4,
            DOMAIN,
            &XdnsResolver::Udp,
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
        assert_eq!(
            udp[0],
            ConfigManager::build_xdns_mask_json(DOMAIN, &XdnsResolver::Udp)
        );

        assert_eq!(inbound["sniffing"]["enabled"], true);
        assert_eq!(
            inbound["sniffing"]["destOverride"],
            json!(["http", "tls", "quic"])
        );
        assert_eq!(inbound["sniffing"]["metadataOnly"], false);
    }

    #[test]
    fn test_xdns_inbound_ipv6_listen() {
        for ip_version in [IpVersion::IPv6, IpVersion::SplitStackV6Primary] {
            let inbound = ConfigManager::build_xdns_inbound(
                "XDNS-550e8400",
                UUID,
                EMAIL,
                ip_version,
                DOMAIN,
                &XdnsResolver::Udp,
                DECRYPTION,
            );
            assert_eq!(inbound["listen"], "::", "{ip_version:?} 应监听 ::");
        }
    }

    #[test]
    fn test_xdns_client_link_carries_finalmask() {
        let link = ConfigManager::generate_xdns_client_link(
            UUID,
            "203.0.113.1",
            EMAIL,
            IpVersion::IPv4,
            DOMAIN,
            &XdnsResolver::Doh3,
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
            json!({"udp": [ConfigManager::build_xdns_mask_json(DOMAIN, &XdnsResolver::Doh3)]})
        );
    }

    #[test]
    fn test_xdns_client_link_brackets_ipv6_host() {
        let link = ConfigManager::generate_xdns_client_link(
            UUID,
            "2001:db8::1",
            EMAIL,
            IpVersion::IPv6,
            DOMAIN,
            &XdnsResolver::Udp,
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
