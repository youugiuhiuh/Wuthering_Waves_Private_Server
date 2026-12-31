use anyhow::{Context, Result, anyhow};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rand::RngExt;
use rand::rngs::StdRng;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;

use crate::core::cmd_async::run_cmd_output;
use crate::core::paths::xray;
use crate::core::security::acme::{AcmeManager, CertPaths};
use crate::core::types::{BatchCreationResult, IpVersion};
use crate::core::xray::routing::{ROUTING_RULES, RoutingManager};

use super::reality::{REALITY_PQ_SEED, REALITY_PQ_VERIFY, reality_pq_verify_as_base64url};

/// REALITY fallback 限速参数**区间**（单位：字节 / 字节每秒）。
///
/// 为什么不是固定值：回落限速本身就是一种可识别特征。上游 PR（XTLS/Xray-core#4553）
/// 明确要求「面板/一键脚本开发者务必让这些参数随机化」。每个入站取一组区间内的
/// 随机值，避免全网 200 个入站用同一组常量。
///
/// 区间取自该 PR 的示例配置：下载前 5–10 MiB 全速、之后 192–384 KiB/s、突发 1–3 MiB/s；
/// 上传 48–96 KiB/s，不给突发。宽限足够大是为了让主动探测/真实页面加载不会在途中
/// 被降速——“加载到一半突然变慢”正是可被识别的特征。
///
/// 只作用于**未认证 fallback 连接**（xtls/reality 的 `RatelimitedConn`），
/// 已认证的 VLESS 用户流量不经过该限速器。
const FALLBACK_UPLOAD_AFTER: u64 = 0;
const FALLBACK_UPLOAD_RATE: (u64, u64) = (48 * 1024, 96 * 1024);
const FALLBACK_DOWNLOAD_AFTER: (u64, u64) = (5 * 1024 * 1024, 10 * 1024 * 1024);
const FALLBACK_DOWNLOAD_RATE: (u64, u64) = (192 * 1024, 384 * 1024);
const FALLBACK_DOWNLOAD_BURST: (u64, u64) = (1024 * 1024, 3 * 1024 * 1024);

/// 旧版本写死的默认值。**只**用于识别“这是我们的旧值，可以迁移到随机值”；
/// 与它们不相等的配置一律视为运维手工设置，不覆盖。
const LEGACY_FALLBACK_UPLOAD: (u64, u64, u64) = (64 * 1024, 256 * 1024, 1024 * 1024);
const LEGACY_FALLBACK_DOWNLOAD: (u64, u64, u64) = (1024 * 1024, 512 * 1024, 2 * 1024 * 1024);

/// 生成一组随机 fallback 限速：`(upload, download)`，每项为 `(after, rate, burst)`。
///
/// 速率对齐到 KiB、突发对齐到 256 KiB，避免出现过于取整的数字。
fn random_fallback_limits() -> ((u64, u64, u64), (u64, u64, u64)) {
    let mut r = rand::rng();
    let up_rate = r.random_range(FALLBACK_UPLOAD_RATE.0..=FALLBACK_UPLOAD_RATE.1) & !1023;
    let down_after = r.random_range(FALLBACK_DOWNLOAD_AFTER.0..=FALLBACK_DOWNLOAD_AFTER.1) & !1023;
    let down_rate = r.random_range(FALLBACK_DOWNLOAD_RATE.0..=FALLBACK_DOWNLOAD_RATE.1) & !1023;
    let down_burst =
        r.random_range(FALLBACK_DOWNLOAD_BURST.0..=FALLBACK_DOWNLOAD_BURST.1) & !((256 * 1024) - 1);
    (
        (FALLBACK_UPLOAD_AFTER, up_rate, 0),
        (down_after, down_rate, down_burst),
    )
}

/// 配置里已有的限速对象是否**正好**等于旧版本的写死值。
///
/// 要求键数也相等（只多不少都不算），这样带额外字段的手工配置不会被误迁移。
fn is_legacy_limit(value: &Value, legacy: (u64, u64, u64)) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.len() == 3
        && obj.get("afterBytes").and_then(Value::as_u64) == Some(legacy.0)
        && obj.get("bytesPerSec").and_then(Value::as_u64) == Some(legacy.1)
        && obj.get("burstBytesPerSec").and_then(Value::as_u64) == Some(legacy.2)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Proto {
    Vision,
    XHTTP,
    Kcp,
    /// Xray `hysteria` inbound (Hysteria2). Distinct from sing-box Hy2, which
    /// uses `"type": "hysteria2"` and `users[].password`; Xray uses
    /// `"protocol": "hysteria"` and `settings.users[].auth`.
    Hysteria2,
    /// Xray `xdrive` transport inbound (Object storage relay: S3/R2/GoogleDrive).
    XDrive,
}

/// XHTTP over TLS 的 ALPN 变体。
///
/// H2 走 TCP（`["h2", "http/1.1"]`），H3 让 Xray 原生监听 UDP/QUIC（`["h3"]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XhttpAlpn {
    H2,
    H3,
}

impl XhttpAlpn {
    fn alpn(self) -> Value {
        match self {
            Self::H2 => json!(["h2", "http/1.1"]),
            Self::H3 => json!(["h3"]),
        }
    }

    fn min_version(self) -> &'static str {
        match self {
            // ECH 依赖 TLS 1.3 的 EncryptedExtensions；H2 也必须 1.3。
            Self::H2 => "1.3",
            Self::H3 => "1.3",
        }
    }

    /// H2 必须显式 `packet-up`，不能依赖 `auto`。
    ///
    /// `auto` 在 TLS + H2 下会选中 `stream-up`，而 `stream-up` 需要 h2c 全双工保活；
    /// Cloudflare 回源是 HTTP/1.1 半双工，服务端一旦回包连接就被掐断（XTLS/Xray-core#4359）。
    /// H3 无上下行分离时官方推荐 `stream-one`。
    fn mode(self) -> &'static str {
        match self {
            Self::H2 => "packet-up",
            Self::H3 => "stream-one",
        }
    }

    fn link_alpn(self) -> &'static str {
        match self {
            Self::H2 => "h2",
            Self::H3 => "h3",
        }
    }
}

/// 灰云（Xray 自建）ECH 的 public_name：传给 `xray tls ech --serverName`。
pub(crate) const XHTTP_ECH_PUBLIC_NAME: &str = "cloudflare-ech.com";
/// 橙云（Cloudflare 代理）ECH：客户端经国内可达的 AliDNS DoH 查询
/// `cloudflare-ech.com` 的 HTTPS 记录 `ech=`，避免客户端直连 1.1.1.1 被阻断。
pub(crate) const XHTTP_ORANGE_ECH_DNS_URL: &str =
    "cloudflare-ech.com+https://dns.alidns.com/dns-query";

/// XHTTP TLS H2 的 ECH 来源模式。
///
/// H3（QUIC）不支持 ECH，批量生成时忽略该模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XhttpEchMode {
    None,
    Grey,
    Orange,
}

/// XHTTP 流量填充参数：把 HTTP 头和 query key 伪装成网关/部署自定义命名。
///
/// 不使用 `Cache` 等通用头词：通用头容易被中间层注入或剥离，且跨部署撞名会
/// 形成可识别指纹。header 始终追加 4 位随机小写字母数字后缀保证部署间唯一。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct XhttpPadding {
    pub header: String,
    pub key: String,
}

impl XhttpPadding {
    pub(crate) fn random() -> Self {
        const NOUNS: &[&str] = &[
            "Upload",
            "Stream",
            "Asset",
            "Chunk",
            "Manifest",
            "Segment",
            "Playback",
            "Gateway",
            "Relay",
            "Edge",
            "Content",
            "Digest",
            "Feature",
            "Deploy",
            "Build",
            "Config",
            "Profile",
            "Workspace",
            "Cursor",
            "Scope",
            "Revision",
        ];
        const SUFFIXES: &[&str] = &[
            "Token", "Id", "Key", "Tag", "Hash", "State", "Nonce", "Digest", "Epoch",
        ];
        const WORDS: &[&str] = &[
            "upload",
            "stream",
            "asset",
            "chunk",
            "manifest",
            "segment",
            "playback",
            "gateway",
            "relay",
            "edge",
            "content",
            "digest",
            "feature",
            "deploy",
            "build",
            "config",
            "profile",
            "workspace",
            "cursor",
            "scope",
            "revision",
            "session",
            "trace",
            "token",
            "view",
            "state",
        ];
        const SUFFIX_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let mut r = rand::rng();
        let noun = NOUNS[r.random_range(0..NOUNS.len())];
        let suffix = SUFFIXES[r.random_range(0..SUFFIXES.len())];
        let tag: String = (0..4)
            .map(|_| SUFFIX_CHARS[r.random_range(0..SUFFIX_CHARS.len())] as char)
            .collect();
        let header = format!("X-{noun}-{suffix}-{tag}");
        let word = WORDS[r.random_range(0..WORDS.len())];
        let key = format!("_{word}{:02}", r.random_range(0..100));
        Self { header, key }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "xPaddingObfsMode": true,
            "xPaddingMethod": "tokenish",
            "xPaddingPlacement": "header",
            "xPaddingHeader": self.header,
            "xPaddingKey": self.key,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ConfigManager;

/// Xray Inbound 构建器类型别名（方便集成与测试引用）
pub type XrayInbound = ConfigManager;

const XHTTP_PATH_BASES: &[&str] = &[
    "/events",
    "/event-stream",
    "/stream",
    "/live",
    "/updates",
    "/notifications",
    "/subscribe",
    "/subscriptions",
    "/realtime",
    "/feed",
    "/activity",
    "/changes",
    "/sync",
    "/messages",
    "/channels",
    "/sessions",
    "/presence",
    "/api/events",
    "/api/stream",
    "/api/updates",
    "/api/notifications",
    "/v1/events",
    "/v1/stream",
    "/v1/updates",
];

impl ConfigManager {
    #[allow(dead_code)]
    const CONFIG_BASE_PATH: &'static str = xray::DIR;
    pub(crate) const TIMEOUT_WWPS_CORE: Duration = Duration::from_secs(5);

    pub async fn get_clients_from_config(file_path: &str) -> Result<Vec<Value>> {
        let content = fs::read_to_string(file_path)
            .await
            .context("❌ 读取配置文件失败")?;
        let v: Value = serde_json::from_str(&content).context("❌ 解析 JSON 失败")?;

        let clients = v["inbounds"][0]["settings"]["clients"]
            .as_array()
            .or_else(|| v["inbounds"][0]["users"].as_array())
            .or_else(|| v["inbounds"][1]["settings"]["clients"].as_array())
            .cloned()
            .unwrap_or_default();

        Ok(clients)
    }

    pub async fn list_all_inbound_files() -> Result<Vec<String>> {
        Ok(Self::list_inbound_files_in(Path::new(xray::CONF_DIR)).await)
    }

    /// 目录版枚举：只认 `*_inbounds.json`，且排除 `00_` 前缀（基础配置）。
    ///
    /// 抽出来是为了让自愈逻辑能用临时目录测试，而不必碰 `/etc/wwps`。
    pub(crate) async fn list_inbound_files_in(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();

        if let Ok(mut rd) = fs::read_dir(dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                if let Some(name) = entry.file_name().to_str()
                    && name.ends_with("_inbounds.json")
                    && !name.starts_with("00_")
                {
                    out.push(entry.path().to_string_lossy().to_string());
                }
            }
        }

        out
    }

    pub async fn collect_all_ports() -> Result<std::collections::HashSet<u16>> {
        let files = Self::list_all_inbound_files().await?;
        let mut ports = std::collections::HashSet::new();
        for file in &files {
            if let Ok(content) = fs::read_to_string(file).await {
                if let Ok(json) = serde_json::from_str::<Value>(&content) {
                    Self::collect_ports_from_config(&json, &mut ports);
                }
            } else {
                log::warn!("无法读取配置文件: {}", file);
            }
        }
        Ok(ports)
    }

    /// Add every port a config actually needs open, hop ranges included.
    ///
    /// Hysteria2 hopping listens on the whole `udpHop` range even though the
    /// inbound declares only `port`, so a main port alone is not enough.
    /// `sync_firewall_with_configs` treats anything missing from this set as
    /// stale and removes it, so omitting the range made every sync delete the
    /// allowances of a live hopping config. sing-box's counterpart
    /// (`extract_ports_recursive`) already includes its hop range for exactly
    /// this reason.
    ///
    /// The range is read from `udpHop.ports` (`"10301-10399"`) rather than
    /// assumed as `port+1..port+99`, so cleanup follows whatever was written.
    pub fn collect_ports_from_config(json: &Value, ports: &mut std::collections::HashSet<u16>) {
        let Some(inbounds) = json.get("inbounds").and_then(|v| v.as_array()) else {
            return;
        };
        for inbound in inbounds {
            let Some(port) = inbound
                .get("port")
                .and_then(|v| v.as_u64())
                .and_then(|p| u16::try_from(p).ok())
            else {
                continue;
            };
            if let Some(listen) = inbound.get("listen").and_then(|v| v.as_str())
                && (listen == "127.0.0.1" || listen == "localhost")
            {
                // 本地回环入站（如 XDRIVE 内部端口）无需向外部防火墙申请开放公网端口
                continue;
            }
            if port == 0 {
                // 虚拟/本地零端口入站无需向外部防火墙申请开放公网端口
                continue;
            }
            ports.insert(port);

            let hop = inbound
                .get("streamSettings")
                .and_then(|s| s.get("finalmask"))
                .and_then(|f| f.get("quicParams"))
                .and_then(|q| q.get("udpHop"))
                .and_then(|h| h.get("ports"))
                .and_then(|p| p.as_str());
            if let Some(spec) = hop {
                Self::collect_hop_range(spec, ports);
            }
        }
    }

    /// Expand a `"START-END"` hop spec into individual ports.
    ///
    /// Malformed or reversed specs are ignored rather than guessed: the caller
    /// already inserted the main port, and inventing a range would whitelist
    /// ports nothing listens on.
    fn collect_hop_range(spec: &str, ports: &mut std::collections::HashSet<u16>) {
        let Some((start, end)) = spec.split_once('-') else {
            return;
        };
        let (Ok(start), Ok(end)) = (start.trim().parse::<u16>(), end.trim().parse::<u16>()) else {
            return;
        };
        if start > end {
            return;
        }
        ports.extend(start..=end);
    }

    /// Filename prefix identifying the batch file family for a protocol.
    ///
    /// Xray Hysteria2 deliberately does NOT reuse sing-box's prefix. sing-box
    /// writes `batch_hy2_{ts}_{rand}.json`; Xray writes `batch_xray_hysteria2_*`.
    /// A collision would make each core list the other's configs.
    pub(crate) fn batch_file_prefix(proto: Proto) -> &'static str {
        match proto {
            Proto::Vision => "batch_reality",
            Proto::XHTTP => "batch_xhttp",
            Proto::Kcp => "batch_kcp",
            Proto::Hysteria2 => "batch_xray_hysteria2",
            Proto::XDrive => "batch_xdrive",
        }
    }

    pub async fn list_inbound_files_by_proto(proto: Proto) -> Result<Vec<String>> {
        Ok(Self::list_inbound_files_by_proto_in(Path::new(xray::CONF_DIR), proto).await)
    }

    /// 目录版：按批次文件名前缀过滤（`starts_with`，不解析文件名其余部分）。
    ///
    /// 抽出来是为了让文件名兼容性（旧名 / 带时间戳名）能用临时目录测试。
    pub(crate) async fn list_inbound_files_by_proto_in(dir: &Path, proto: Proto) -> Vec<String> {
        let prefix = Self::batch_file_prefix(proto);
        Self::list_inbound_files_in(dir)
            .await
            .into_iter()
            .filter(|p| match p.rsplit('/').next() {
                Some(name) => name.starts_with(prefix),
                None => false,
            })
            .collect()
    }

    pub(crate) async fn generate_wwps_uuid() -> Result<String> {
        let stdout = run_wwps_core_cmd(&["uuid"]).await?;
        Ok(stdout.trim().to_string())
    }

    pub(crate) async fn generate_wwps_x25519() -> Result<(String, String)> {
        let stdout = run_wwps_core_cmd(&["x25519"]).await?;

        let priv_key = stdout
            .lines()
            .find(|l| l.contains("PrivateKey"))
            .and_then(|l| l.split(':').nth(1))
            .map(|s| s.trim().to_string())
            .ok_or_else(|| anyhow!("❌ 未找到 PrivateKey"))?;

        let pub_key = stdout
            .lines()
            .find(|l| l.contains("Password") || l.contains("PublicKey"))
            .and_then(|l| l.split(':').nth(1))
            .map(|s| s.trim().to_string())
            .ok_or_else(|| anyhow!("❌ 未找到 PublicKey"))?;

        Ok((priv_key, pub_key))
    }

    /// 生成 VLESS 加密/解密密钥对（通过 `xray vlessenc`）
    pub(crate) async fn generate_vless_encryption_keys() -> Result<(String, String)> {
        let stdout = run_wwps_core_cmd(&["vlessenc"]).await?;
        let mut decryption = None;
        let mut encryption = None;
        for line in stdout.lines() {
            if line.contains("\"decryption\":")
                && let Some(val) = line.split('"').nth(3)
            {
                decryption = Some(val.to_string());
            } else if line.contains("\"encryption\":")
                && let Some(val) = line.split('"').nth(3)
            {
                encryption = Some(val.to_string());
            }
            if decryption.is_some() && encryption.is_some() {
                break;
            }
        }
        match (decryption, encryption) {
            (Some(d), Some(e)) => Ok((d, e)),
            _ => anyhow::bail!("Failed to parse vlessenc keys from xray output"),
        }
    }

    /// 生成灰云（Xray 自建）ECH 密钥对：`(config_list, server_keys)`。
    pub(crate) async fn generate_ech_keys() -> Result<(String, String)> {
        let stdout =
            run_wwps_core_cmd(&["tls", "ech", "--serverName", XHTTP_ECH_PUBLIC_NAME]).await?;
        parse_ech_key_output(&stdout).ok_or_else(|| {
            // 不把 stdout / 密钥内容放进错误，避免敏感材料进入日志或用户消息。
            anyhow!(
                "Failed to parse ECH keys from wwps-core `tls ech` output: missing `ECH config list:` / `ECH server keys:` labels; ensure the bundled wwps-core supports ECH (Xray-core `tls ech`)"
            )
        })
    }

    pub(crate) fn generate_random_short_id() -> String {
        let mut rng = rand::make_rng::<StdRng>();
        format!("{:016x}", rng.random::<u64>())
    }

    pub(crate) fn generate_random_path() -> String {
        let mut rng = rand::make_rng::<StdRng>();
        let base = XHTTP_PATH_BASES[rng.random_range(0..XHTTP_PATH_BASES.len())];
        let id: String = (0..10)
            .map(|_| {
                let charset = b"abcdefghijklmnopqrstuvwxyz0123456789";
                let idx = rng.random_range(0..charset.len());
                charset[idx] as char
            })
            .collect();
        format!("{base}/{id}")
    }

    pub async fn generate_secure_batch_filename(proto: Proto) -> Result<String> {
        let uuid = Self::generate_wwps_uuid().await?;
        Ok(Self::batch_filename(
            proto,
            chrono::Utc::now().timestamp(),
            &Self::uuid_short_prefix(&uuid),
        ))
    }

    /// `batch_{proto}_{ts}_{uuid_short}_inbounds.json`。
    ///
    /// `ts`（Unix 秒）让字典序 = 时间序：mtime 只是「最后一次重新生成时间」，
    /// 批量重跑会刷新它，不能用来表示批次先后。
    pub(crate) fn batch_filename(proto: Proto, ts: i64, uuid_short: &str) -> String {
        format!(
            "{}_{}_{}_inbounds.json",
            Self::batch_file_prefix(proto),
            ts,
            uuid_short
        )
    }

    pub(crate) fn uuid_short_prefix(uuid: &str) -> String {
        uuid.split('-')
            .next()
            .unwrap_or(uuid)
            .chars()
            .take(8)
            .collect::<String>()
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn build_tls_xhttp_inbound(
        tag: &str,
        port: i32,
        uuid: &str,
        email: &str,
        domain: &str,
        certs: &CertPaths,
        ip_version: IpVersion,
        path: &str,
        decryption: &str,
        padding: &XhttpPadding,
        ech_server_keys: Option<&str>,
    ) -> Value {
        Self::build_tls_xhttp_inbound_with_alpn(
            tag,
            port,
            uuid,
            email,
            domain,
            certs,
            ip_version,
            path,
            XhttpAlpn::H2,
            decryption,
            padding,
            ech_server_keys,
        )
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn build_tls_xhttp_inbound_with_alpn(
        tag: &str,
        port: i32,
        uuid: &str,
        email: &str,
        domain: &str,
        certs: &CertPaths,
        ip_version: IpVersion,
        path: &str,
        alpn: XhttpAlpn,
        decryption: &str,
        padding: &XhttpPadding,
        ech_server_keys: Option<&str>,
    ) -> Value {
        let listen_ip = match ip_version {
            IpVersion::IPv4 => "0.0.0.0",
            IpVersion::IPv6 | IpVersion::SplitStackV6Primary | IpVersion::SplitStackV4Primary => {
                "::"
            }
        };

        let mut stream_settings = json!({
            "network": "xhttp",
            "security": "tls",
            "tlsSettings": {
                "serverName": domain,
                "alpn": alpn.alpn(),
                "minVersion": alpn.min_version(),
                "certificates": [{
                    "certificateFile": certs.fullchain.to_string_lossy(),
                    "keyFile": certs.privkey.to_string_lossy()
                }]
            },
            "xhttpSettings": {
                "host": "",
                "path": path,
                "mode": alpn.mode()
            }
        });
        if let (Some(settings), Some(extra)) = (
            stream_settings["xhttpSettings"].as_object_mut(),
            padding.to_json().as_object().cloned(),
        ) {
            settings.extend(extra);
        }
        // 灰云 ECH：服务端下发自身 ECH 密钥，让客户端用 ECH 握手到源站。
        // H3（QUIC）不支持 ECH，即使传入也忽略。
        if alpn == XhttpAlpn::H2
            && let Some(keys) = ech_server_keys
        {
            stream_settings["tlsSettings"]["echServerKeys"] = json!(keys);
        }
        if alpn == XhttpAlpn::H3 {
            // 默认 100 条 QUIC 流会让新会话等待（XTLS/Xray-core#7397）。
            stream_settings["finalmask"] = json!({
                "quicParams": { "maxIncomingStreams": 4096 }
            });
        }

        json!({
            "listen": listen_ip,
            "port": port,
            "protocol": "vless",
            "tag": tag,
            "settings": {
                "clients": [{
                    "id": uuid,
                    "email": email
                }],
                "decryption": decryption
            },
            "streamSettings": stream_settings,
            "sniffing": {
                "enabled": true,
                "destOverride": ["http", "tls", "quic"],
                "metadataOnly": false
            }
        })
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn generate_client_link_tls(
        uuid: &str,
        domain: &str,
        port: i32,
        email: &str,
        path: &str,
        encryption: &str,
        padding: &XhttpPadding,
        ech_config: Option<&str>,
    ) -> String {
        Self::generate_client_link_tls_with_alpn(
            uuid,
            domain,
            port,
            email,
            path,
            XhttpAlpn::H2,
            encryption,
            padding,
            ech_config,
        )
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn generate_client_link_tls_with_alpn(
        uuid: &str,
        domain: &str,
        port: i32,
        email: &str,
        path: &str,
        alpn: XhttpAlpn,
        encryption: &str,
        padding: &XhttpPadding,
        ech_config: Option<&str>,
    ) -> String {
        let domain = AcmeManager::validate_domain(domain).expect("domain must be valid ASCII");
        let encoded_sni = utf8_percent_encode(&domain, NON_ALPHANUMERIC).to_string();
        let encoded_host = utf8_percent_encode(&domain, NON_ALPHANUMERIC).to_string();
        let encoded_path = utf8_percent_encode(path, NON_ALPHANUMERIC).to_string();
        let encoded_email = utf8_percent_encode(email, NON_ALPHANUMERIC).to_string();
        let encoded_encryption = utf8_percent_encode(encryption, NON_ALPHANUMERIC).to_string();
        let encoded_extra = utf8_percent_encode(
            &serde_json::to_string(&padding.to_json()).expect("padding must serialize"),
            NON_ALPHANUMERIC,
        )
        .to_string();

        let mut link = format!(
            // 链接同样显式带 `mode`，避免客户端按 `auto` 选中错误模式（同 #4359）。
            "vless://{}@{}:{}?encryption={}&security=tls&sni={}&fp=chrome&alpn={}&type=xhttp&host={}&path={}&mode={}&extra={}",
            uuid,
            domain,
            port,
            encoded_encryption,
            encoded_sni,
            alpn.link_alpn(),
            encoded_host,
            encoded_path,
            alpn.mode(),
            encoded_extra,
        );
        // `ech` 只能位于 `extra` 之后、`#email` 之前；H3 不支持 ECH 直接忽略。
        if alpn == XhttpAlpn::H2
            && let Some(ech) = ech_config
        {
            let encoded_ech = utf8_percent_encode(ech, NON_ALPHANUMERIC).to_string();
            link.push_str(&format!("&ech={}", encoded_ech));
        }
        format!("{}#{}", link, encoded_email)
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn build_tls_xhttp_node(
        index: usize,
        port: i32,
        uuid: &str,
        domain: &str,
        certs: &CertPaths,
        ip_version: IpVersion,
        path: &str,
        decryption: &str,
        encryption: &str,
        ech_server_keys: Option<&str>,
        ech_config: Option<&str>,
    ) -> (Value, String) {
        Self::build_tls_xhttp_node_with_alpn(
            index,
            port,
            uuid,
            domain,
            certs,
            ip_version,
            path,
            XhttpAlpn::H2,
            decryption,
            encryption,
            ech_server_keys,
            ech_config,
        )
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn build_tls_xhttp_node_with_alpn(
        index: usize,
        port: i32,
        uuid: &str,
        domain: &str,
        certs: &CertPaths,
        ip_version: IpVersion,
        path: &str,
        alpn: XhttpAlpn,
        decryption: &str,
        encryption: &str,
        ech_server_keys: Option<&str>,
        ech_config: Option<&str>,
    ) -> (Value, String) {
        let uuid_short = Self::uuid_short_prefix(uuid);
        let (email, tag) = match alpn {
            XhttpAlpn::H2 => (
                format!("{}-vless_xhttp_tls", uuid_short),
                format!("XHTTP-{}-{}", uuid_short, index),
            ),
            XhttpAlpn::H3 => (
                format!("{}-vless_xhttp_h3", uuid_short),
                format!("XHTTP-H3-{}-{}", uuid_short, index),
            ),
        };

        let padding = XhttpPadding::random();
        let config = Self::build_tls_xhttp_inbound_with_alpn(
            &tag,
            port,
            uuid,
            &email,
            domain,
            certs,
            ip_version,
            path,
            alpn,
            decryption,
            &padding,
            ech_server_keys,
        );
        let link = Self::generate_client_link_tls_with_alpn(
            uuid, domain, port, &email, path, alpn, encryption, &padding, ech_config,
        );
        (config, link)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_reality_vless_inbound(
        tag: &str,
        port: i32,
        uuid: &str,
        email: &str,
        sni: &str,
        _pub_key: &str,
        priv_key: &str,
        short_id: &str,
        ip_version: IpVersion,
        proto: Proto,
        path: Option<&str>,
        enable_pq: bool,
    ) -> Value {
        let listen_ip = match ip_version {
            IpVersion::IPv4 => "0.0.0.0",
            // 双栈分离需要同时服务 IPv4/IPv6 上下行，优先使用 IPv6 wildcard。
            IpVersion::IPv6 | IpVersion::SplitStackV6Primary | IpVersion::SplitStackV4Primary => {
                "::"
            }
        };

        let client = if proto == Proto::Vision {
            json!({
                "id": uuid,
                "email": email,
                "flow": "xtls-rprx-vision"
            })
        } else {
            json!({
                "id": uuid,
                "email": email
            })
        };

        let (up_limit, down_limit) = random_fallback_limits();
        let mut stream_settings = json!({
            "network": match proto {
                Proto::Vision => "tcp",
                Proto::XHTTP => "xhttp",
                Proto::Kcp => {
                    unreachable!("Kcp should use build_kcp_inbound")
                }
                Proto::Hysteria2 => {
                    unreachable!("Hysteria2 should use build_hysteria2_inbound")
                }
                Proto::XDrive => {
                    unreachable!("XDrive should use build_xdrive_vless_inbound")
                }
            },
            "security": "reality",
            "realitySettings": {
                "show": false,
                "target": format!("{}:443", sni),
                "xver": 0,
                "serverNames": [sni],
                "privateKey": priv_key,
                "shortIds": ["", short_id],
                "limitFallbackUpload": {
                    "afterBytes": up_limit.0,
                    "bytesPerSec": up_limit.1,
                    "burstBytesPerSec": up_limit.2
                },
                "limitFallbackDownload": {
                    "afterBytes": down_limit.0,
                    "bytesPerSec": down_limit.1,
                    "burstBytesPerSec": down_limit.2
                }
            }
        });

        // 服务端：仅在当前 SNI 通过 TLS 探测且存在 PQ seed 时，下发 mldsa65Seed。
        if enable_pq && !REALITY_PQ_SEED.is_empty() {
            stream_settings["realitySettings"]["mldsa65Seed"] =
                serde_json::Value::String(REALITY_PQ_SEED.clone());
        }

        if proto == Proto::XHTTP {
            let actual_path = path.unwrap_or("/xhttp_client_upload");
            stream_settings["xhttpSettings"] = json!({
                "host": "", // 显式设置 host 以符合 #4118 建议
                "path": actual_path,
                "mode": "auto"
            });
        }

        json!({
            "listen": listen_ip,
            "port": port,
            "protocol": "vless",
            "tag": tag,
            "settings": {
                "clients": [client],
                "decryption": "none"
            },
            "streamSettings": stream_settings,
            "sniffing": {
                "enabled": true,
                "destOverride": ["http", "tls", "quic"],
                "metadataOnly": false
            }
        })
    }

    /// 构建 XDRIVE VLESS 入站配置（遵循 Xray-core PR #7182 规范）
    pub fn build_xdrive_vless_inbound(
        tag: &str,
        uuid: &str,
        email: &str,
        port: u16,
        xdrive: &crate::core::xray::xdrive::XdriveConfig,
        decryption_key: &str,
    ) -> Value {
        let mut xdrive_settings = serde_json::to_value(xdrive).unwrap_or(json!({}));
        if xdrive.service == crate::core::xray::xdrive::XdriveService::OneDrive
            && let Some(map) = xdrive_settings.as_object_mut()
        {
            map.insert("service".to_string(), json!("template"));
            map.insert(
                "template".to_string(),
                xdrive.generate_onedrive_template_value(),
            );
        }

        json!({
            "tag": tag,
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "vless",
            "settings": {
                "clients": [{
                    "id": uuid,
                    "email": email,
                    "level": 0
                }],
                "decryption": decryption_key
            },
            "streamSettings": {
                "network": "xdrive",
                "xdriveSettings": xdrive_settings
            }
        })
    }

    /// 便捷别名：构建 XDRIVE 入站配置（对齐 `XrayInbound::build_xdrive_inbound` 规范）
    pub fn build_xdrive_inbound(
        tag: &str,
        uuid: &str,
        email: &str,
        port: u16,
        xdrive: &crate::core::xray::xdrive::XdriveConfig,
        decryption_key: &str,
    ) -> Value {
        Self::build_xdrive_vless_inbound(tag, uuid, email, port, xdrive, decryption_key)
    }

    pub(crate) fn resolve_public_hosts(
        ip_version: IpVersion,
        ipv4: Result<String>,
        ipv6: Result<String>,
    ) -> Result<(String, Option<String>)> {
        match ip_version {
            IpVersion::IPv4 => Ok((ipv4?, None)),
            IpVersion::IPv6 => Ok((ipv6?, None)),
            IpVersion::SplitStackV6Primary => Ok((ipv6?, Some(ipv4?))),
            IpVersion::SplitStackV4Primary => Ok((ipv4?, Some(ipv6?))),
        }
    }

    pub(crate) async fn generate_enhanced_config(
        rng: &mut StdRng,
        sni: String,
        index: usize,
        proto: Proto,
        preferred_port: Option<u16>,
    ) -> Result<(
        i32,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
    )> {
        // 该函数目前只被 Vision/XHTTP 调用，但按协议选择探测方向以保持正确：
        // TCP 入站不应被 UDP 443 上的 H3 监听挡住，UDP 入站反之亦然。
        let port_free = |p: u16| async move {
            match proto {
                Proto::Vision | Proto::XHTTP | Proto::XDrive => {
                    crate::core::system::maintenance::MaintenanceManager::is_tcp_port_available(p)
                        .await
                }
                Proto::Kcp | Proto::Hysteria2 => {
                    crate::core::system::maintenance::MaintenanceManager::is_udp_port_available(p)
                        .await
                }
            }
        };

        let port: i32 = if let Some(pp) = preferred_port {
            if port_free(pp).await {
                pp as i32
            } else {
                loop {
                    let p = rng.random_range(10000..60000);
                    if crate::core::xray::port_allocator::PortAllocator::is_port_in_locked_range(p)
                        .await
                    {
                        continue;
                    }
                    if port_free(p).await {
                        break p as i32;
                    }
                }
            }
        } else {
            loop {
                let p = rng.random_range(10000..60000);
                if crate::core::xray::port_allocator::PortAllocator::is_port_in_locked_range(p)
                    .await
                {
                    continue;
                }
                if port_free(p).await {
                    break p as i32;
                }
            }
        };

        // 生成唯一参数
        let (uuid, (priv_key, pub_key)) =
            tokio::try_join!(Self::generate_wwps_uuid(), Self::generate_wwps_x25519(),)?;
        let short_id = Self::generate_random_short_id();
        let uuid_short = Self::uuid_short_prefix(&uuid);

        let suffix = match proto {
            Proto::Vision => "vless_reality_vision",
            Proto::XHTTP => "vless_xhttp_reality",
            Proto::Kcp => "vless_kcp",
            Proto::Hysteria2 => "hysteria2",
            Proto::XDrive => "vless_xdrive",
        };
        let email = format!("{}-{}", uuid_short, suffix);
        let tag = format!(
            "{}-{}-{}",
            match proto {
                Proto::Vision => "VLESS",
                Proto::XHTTP => "XHTTP",
                Proto::Kcp => "KCP",
                Proto::Hysteria2 => "HY2",
                Proto::XDrive => "XDRIVE",
            },
            uuid_short,
            index
        );

        let path = if proto == Proto::XHTTP {
            Some(Self::generate_random_path())
        } else {
            None
        };

        Ok((
            port as i32,
            uuid,
            priv_key,
            pub_key,
            short_id,
            sni,
            email,
            tag,
            path,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn generate_client_link(
        uuid: &str,
        host: &str,
        port: i32,
        sni: &str,
        pub_key: &str,
        short_id: &str,
        email: &str,
        ip_version: IpVersion,
        proto: Proto,
        path: Option<&str>,
        host_secondary: Option<&str>,
        enable_pq: bool,
    ) -> String {
        let fmt_host = match ip_version {
            IpVersion::IPv6 | IpVersion::SplitStackV6Primary => format!("[{}]", host),
            IpVersion::IPv4 | IpVersion::SplitStackV4Primary => host.to_string(),
        };

        let encoded_sni = utf8_percent_encode(sni, NON_ALPHANUMERIC).to_string();
        let encoded_pbk = utf8_percent_encode(pub_key, NON_ALPHANUMERIC).to_string();
        let encoded_email = utf8_percent_encode(email, NON_ALPHANUMERIC).to_string();

        match proto {
            Proto::Vision => {
                let mut link = format!(
                    "vless://{}@{}:{}?encryption=none&flow=xtls-rprx-vision&security=reality&sni={}&fp=chrome&pbk={}&sid={}&type=tcp&headerType=none",
                    uuid, fmt_host, port, encoded_sni, encoded_pbk, short_id,
                );

                if enable_pq && let Some(pqv) = reality_pq_verify_as_base64url(&REALITY_PQ_VERIFY) {
                    let encoded_pqv = utf8_percent_encode(&pqv, NON_ALPHANUMERIC).to_string();
                    link.push_str(&format!("&pqv={}", encoded_pqv));
                }

                format!("{}#{}", link, encoded_email)
            }
            Proto::XHTTP => {
                // 参考 GitHub #716 标准提案
                let actual_path = path.unwrap_or("/xhttp_client_upload");
                let encoded_path = utf8_percent_encode(actual_path, NON_ALPHANUMERIC).to_string();
                let mut link = format!(
                    "vless://{}@{}:{}?encryption=none&security=reality&sni={}&fp=chrome&pbk={}&sid={}&type=xhttp&path={}&mode=auto",
                    uuid, fmt_host, port, encoded_sni, encoded_pbk, short_id, encoded_path
                );

                if let Some(secondary) = host_secondary {
                    // 构建 extra.downloadSettings JSON 并进行 URL 编码
                    let extra_json = json!({
                        "downloadSettings": {
                            "address": secondary,
                            "port": port,
                            "network": "xhttp",
                            "security": "reality",
                            "realitySettings": {
                                "serverName": sni,
                                "fingerprint": "chrome",
                                "publicKey": pub_key,
                                "shortId": short_id
                            },
                            "xhttpSettings": {
                                "host": "",
                                "path": actual_path,
                                "mode": "auto"
                            }
                        }
                    });
                    if let Ok(extra_str) = serde_json::to_string(&extra_json) {
                        let encoded_extra =
                            utf8_percent_encode(&extra_str, NON_ALPHANUMERIC).to_string();
                        link.push_str(&format!("&extra={}", encoded_extra));
                    }
                }

                if enable_pq && let Some(pqv) = reality_pq_verify_as_base64url(&REALITY_PQ_VERIFY) {
                    let encoded_pqv = utf8_percent_encode(&pqv, NON_ALPHANUMERIC).to_string();
                    link.push_str(&format!("&pqv={}", encoded_pqv));
                }

                format!("{}#{}", link, encoded_email)
            }
            Proto::Kcp => {
                unreachable!("Kcp should use generate_kcp_client_link instead")
            }
            Proto::Hysteria2 => {
                unreachable!("Hysteria2 should use generate_hysteria2_client_link instead")
            }
            Proto::XDrive => {
                unreachable!("XDrive should use generate_xdrive_client_link instead")
            }
        }
    }

    /// 格式化 XDRIVE 客户端订阅链接
    #[allow(dead_code)]
    pub fn generate_xdrive_client_link(
        uuid: &str,
        email: &str,
        port: u16,
        xdrive: &crate::core::xray::xdrive::XdriveConfig,
        encryption_key: &str,
    ) -> String {
        const URI_UNRESERVED: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'_')
            .remove(b'.')
            .remove(b'~');

        let encoded_endpoint = utf8_percent_encode(&xdrive.endpoint, URI_UNRESERVED).to_string();
        let encoded_encryption = utf8_percent_encode(encryption_key, URI_UNRESERVED).to_string();

        let mut link = if xdrive.service == crate::core::xray::xdrive::XdriveService::GoogleDrive {
            format!(
                "vless://{}@www.google.com:443?type=xdrive&service=google-drive&remoteFolder={}&encryption={}&security=tls&sni=www.google.com&alpn=h2&mux=true",
                uuid, encoded_endpoint, encoded_encryption
            )
        } else if xdrive.service == crate::core::xray::xdrive::XdriveService::OneDrive {
            format!(
                "vless://{}@graph.microsoft.com:443?type=xdrive&service=onedrive&remoteFolder={}&encryption={}&security=tls&sni=graph.microsoft.com&alpn=h2&mux=true",
                uuid, encoded_endpoint, encoded_encryption
            )
        } else if xdrive.service == crate::core::xray::xdrive::XdriveService::S3 {
            // 新 schema：endpoint 就是 bucket URL，folder 走 s3.prefix（旧 remoteFolder 已不是文件夹）
            let mut link = format!(
                "vless://{}@127.0.0.1:{}?type=xdrive&service=s3&endpoint={}&encryption={}&mux=true",
                uuid, port, encoded_endpoint, encoded_encryption
            );
            if let Some(ref s3) = xdrive.s3 {
                let encoded_prefix = utf8_percent_encode(&s3.prefix, URI_UNRESERVED).to_string();
                let encoded_region = utf8_percent_encode(&s3.region, URI_UNRESERVED).to_string();
                link.push_str(&format!(
                    "&region={}&prefix={}",
                    encoded_region, encoded_prefix
                ));
            }
            link
        } else {
            let service_str = match xdrive.service {
                crate::core::xray::xdrive::XdriveService::S3 => "s3",
                crate::core::xray::xdrive::XdriveService::Local => "local",
                crate::core::xray::xdrive::XdriveService::GoogleDrive => "google-drive",
                crate::core::xray::xdrive::XdriveService::OneDrive => "onedrive",
                crate::core::xray::xdrive::XdriveService::Template => "template",
            };

            format!(
                "vless://{}@127.0.0.1:{}?type=xdrive&service={}&remoteFolder={}&encryption={}&mux=true",
                uuid, port, service_str, encoded_endpoint, encoded_encryption
            )
        };

        if !xdrive.secrets.is_empty() {
            let encoded_secrets = xdrive
                .secrets
                .iter()
                .map(|s| utf8_percent_encode(s, URI_UNRESERVED).to_string())
                .collect::<Vec<_>>()
                .join(",");
            link.push_str(&format!("&secrets={}", encoded_secrets));
        }

        // 调参走 `extra`（对齐 XHTTP 的 extra 语义）：客户端只从 extra JSON 读取
        // segmentBytes 等流控字段，平铺 query 参数带不过去，预设黄金参数会全部丢失。
        let mut tuning = serde_json::Map::new();
        for (key, value) in [
            ("segmentBytes", xdrive.segment_bytes),
            ("pollIntervalMs", xdrive.poll_interval_ms),
            ("maxPollIntervalMs", xdrive.max_poll_interval_ms),
            ("flushIntervalMs", xdrive.flush_interval_ms),
            ("eagerWindowMs", xdrive.eager_window_ms),
            ("concurrency", xdrive.concurrency),
            ("holeTimeoutMs", xdrive.hole_timeout_ms),
            ("sessionTtlSeconds", xdrive.session_ttl_seconds),
        ] {
            if let Some(v) = value {
                tuning.insert(key.to_string(), json!(v));
            }
        }
        if !tuning.is_empty() {
            let extra_str = Value::Object(tuning).to_string();
            let encoded_extra = utf8_percent_encode(&extra_str, NON_ALPHANUMERIC).to_string();
            link.push_str(&format!("&extra={}", encoded_extra));
        }

        let encoded_email = utf8_percent_encode(email, URI_UNRESERVED).to_string();
        format!("{}#{}", link, encoded_email)
    }

    pub(crate) async fn create_standalone_config(
        configs: Vec<Value>,
        links: Vec<String>,
        proto: Proto,
    ) -> Result<BatchCreationResult> {
        // 生成独立文件名
        let filename = Self::generate_secure_batch_filename(proto).await?;
        let config_path = format!("{}/{}", xray::CONF_DIR, filename);

        let created_count = configs.len();

        // 只写入 inbounds 片段（00_base.json 提供 log/dns/outbounds/routing）
        let config = json!({
            "inbounds": configs
        });

        // 保存文件
        let content = serde_json::to_string_pretty(&config).context("序列化配置失败")?;
        fs::write(&config_path, content)
            .await
            .context("写入配置文件失败")?;
        crate::core::system::maintenance::MaintenanceManager::reload_core().await?;

        Ok(BatchCreationResult {
            links,
            config_file: Some(filename),
            backup_file: None,
            created_count,
        })
    }

    /// 创建并持久化单个 XDRIVE 节点配置
    #[allow(dead_code)]
    pub async fn create_xdrive_node(
        xdrive: &crate::core::xray::xdrive::XdriveConfig,
        email: &str,
    ) -> Result<BatchCreationResult> {
        let uuid = Self::generate_wwps_uuid().await?;
        let (decryption, encryption) = Self::generate_vless_encryption_keys().await?;
        let mut rng = rand::make_rng::<StdRng>();
        let port: u16 = loop {
            let p: u16 = rng.random_range(10000..60000);
            if crate::core::xray::port_allocator::PortAllocator::is_port_in_locked_range(p).await {
                continue;
            }
            if crate::core::system::maintenance::MaintenanceManager::is_port_available(p).await {
                break p;
            }
        };
        let tag = format!("XDRIVE-{}", Self::uuid_short_prefix(&uuid));
        let inbound =
            Self::build_xdrive_vless_inbound(&tag, &uuid, email, port, xdrive, &decryption);
        let link = Self::generate_xdrive_client_link(&uuid, email, port, xdrive, &encryption);
        Self::create_standalone_config(vec![inbound], vec![link], Proto::XDrive).await
    }

    #[allow(dead_code)]
    pub(crate) async fn backup_config_file(path: &str) -> Result<String> {
        let timestamp = chrono::Utc::now().timestamp();
        let backup_path = format!("{}.backup.{}", path, timestamp);
        fs::copy(path, &backup_path).await?;
        Ok(backup_path)
    }

    /// Release already-extracted hop main ports.
    ///
    /// Callers MUST invoke this only AFTER the file has been removed
    /// successfully. Releasing first would free the ports of a config that is
    /// still live (a failed `remove_file` leaves the file in place), letting
    /// the next allocation overlap a running listener.
    ///
    /// Split from the extraction so a caller can read the ports while the file
    /// still exists, delete it, then release — without re-reading a gone file.
    async fn release_hop_ports(hop_ports: Vec<u16>, alloc_file: Option<&Path>) {
        if hop_ports.is_empty() {
            return;
        }
        let alloc = alloc_file
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/etc/wwps/.port_alloc"));
        let has_ipv6 = crate::core::system::SystemMonitor::get_public_ipv6()
            .await
            .is_ok();
        for main_port in hop_ports {
            // Firewall rules first, then the range: a rule left referring to a
            // released port could redirect a future config's traffic.
            Self::remove_xray_hop_firewall_rules(
                main_port,
                (main_port + 1, main_port + 99),
                has_ipv6,
            )
            .await;
            let _ =
                crate::core::xray::port_allocator::PortAllocator::release_xray_hysteria2_range_at(
                    &alloc, main_port,
                )
                .await;
        }
    }

    /// Delete one config and release its hop resources only on success.
    ///
    /// Extract → remove → cleanup, matching the sing-box contract. Releasing
    /// before a failed delete would free ports belonging to a config that is
    /// still live. Returns whether the file was actually removed.
    async fn delete_file_then_release_hop(path: &str, alloc_file: Option<&Path>) -> bool {
        let hop_ports = Self::extract_xray_hy2_hop_ports(path)
            .await
            .unwrap_or_default();
        match fs::remove_file(path).await {
            Ok(()) => {
                Self::release_hop_ports(hop_ports, alloc_file).await;
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Raced with another deleter: the file existed when the ports
                // were extracted but is gone now, so releasing them is safe
                // (no live config can own them). If the file was already
                // absent at extract time there is nothing to release and this
                // is a no-op.
                Self::release_hop_ports(hop_ports, alloc_file).await;
                false
            }
            Err(e) => {
                // The file is still there and may still be live: do NOT free
                // its ports or drop its REDIRECT rules.
                log::warn!("删除配置文件失败，保留其端口跳跃资源: {} ({})", path, e);
                false
            }
        }
    }

    /// Delete an explicit list of config paths, releasing each hop range.
    ///
    /// The proto-filtered bulk handlers used to `fs::remove_file` directly, so
    /// no range was ever released: the config vanished but `.port_alloc` kept
    /// the range locked forever. They now go through this function.
    ///
    /// Returns how many files were actually removed.
    pub async fn delete_files_at(paths: &[PathBuf], alloc_file: Option<&Path>) -> usize {
        let mut deleted = 0;
        for path in paths {
            if Self::delete_file_then_release_hop(&path.to_string_lossy(), alloc_file).await {
                deleted += 1;
            }
        }
        if deleted > 0 {
            // 文件已删，重载失败不应伪装成完全成功：留一条可查的告警，UI 仍报告删除数。
            if let Err(e) =
                crate::core::system::maintenance::MaintenanceManager::reload_core().await
            {
                log::warn!("删除配置后重载核心失败，配置已删但运行态未刷新: {e}");
            }
        }
        deleted
    }

    pub async fn delete_all_configurations() -> Result<usize> {
        let files = Self::list_all_inbound_files().await?;
        let count = files.len();
        for file in &files {
            Self::delete_file_then_release_hop(file, None).await;
        }
        if count > 0 {
            crate::core::system::maintenance::MaintenanceManager::reload_core().await?;
        }
        Ok(count)
    }

    pub async fn delete_configurations_by_count(count: usize) -> Result<usize> {
        let files = Self::list_all_inbound_files().await?;
        if files.is_empty() {
            return Ok(0);
        }

        // 按修改时间排序（从旧到新）
        let mut file_with_time = Vec::new();
        for f in files {
            if let Ok(meta) = std::fs::metadata(&f)
                && let Ok(time) = meta.modified()
            {
                file_with_time.push((f, time));
            }
        }
        file_with_time.sort_by_key(|a| a.1);

        let to_delete = file_with_time.iter().take(count);
        let mut deleted_count = 0;
        for (f, _) in to_delete {
            if Self::delete_file_then_release_hop(f, None).await {
                deleted_count += 1;
            }
        }

        if deleted_count > 0 {
            crate::core::system::maintenance::MaintenanceManager::reload_core().await?;
        }
        Ok(deleted_count)
    }

    pub async fn delete_specific_configuration(path: &str) -> Result<()> {
        Self::delete_specific_configuration_at(path, None).await
    }

    /// Delete a config, releasing any Hysteria2 hop ranges it owns.
    ///
    /// `alloc_file: None` means the production alloc file. Split from the
    /// no-argument form so tests can isolate the alloc file.
    ///
    /// Order matters and follows `SingBoxConfigManager::delete_specific_configuration_at`:
    /// read the ports while the file exists, remove it, THEN clean up. Cleaning
    /// up before a failed delete would free ports still in use by a live config.
    pub async fn delete_specific_configuration_at(
        path: &str,
        alloc_file: Option<&Path>,
    ) -> Result<()> {
        // Extract while the file is still readable; a non-hy2 file yields an
        // empty list rather than an error.
        let hop_ports = Self::extract_xray_hy2_hop_ports(path)
            .await
            .unwrap_or_default();

        fs::remove_file(path).await.context("❌ 删除配置文件失败")?;

        // Only now that the file is gone do we clean up, via the same helper
        // the bulk paths use so the three cannot drift. Best-effort: a cleanup
        // failure must not surface as a failed delete to the user.
        Self::release_hop_ports(hop_ports, alloc_file).await;

        crate::core::system::maintenance::MaintenanceManager::reload_core().await?;
        Ok(())
    }

    /// Main ports of Xray Hysteria2 inbounds in `path` that carry a hop range.
    ///
    /// Detected by CONTENT (`protocol == "hysteria"` AND a
    /// `finalmask.quicParams.udpHop` block), never by filename: cleanup must be
    /// driven by what the config actually is, not what it is called.
    pub(crate) async fn extract_xray_hy2_hop_ports(path: &str) -> Result<Vec<u16>> {
        let content = fs::read_to_string(path).await?;
        let parsed: Value = serde_json::from_str(&content).unwrap_or_default();
        let mut ports = Vec::new();
        if let Some(inbounds) = parsed.get("inbounds").and_then(|v| v.as_array()) {
            for inbound in inbounds {
                let is_hysteria =
                    inbound.get("protocol").and_then(|v| v.as_str()) == Some("hysteria");
                let has_hop = inbound
                    .get("streamSettings")
                    .and_then(|s| s.get("finalmask"))
                    .and_then(|f| f.get("quicParams"))
                    .and_then(|q| q.get("udpHop"))
                    .is_some();
                if is_hysteria
                    && has_hop
                    && let Some(port) = inbound.get("port").and_then(|v| v.as_u64())
                    // The cleanup computes `main_port + 99` in u16 arithmetic, so
                    // a port above `u16::MAX - 99` would overflow: a panic in
                    // debug (which is what the test suite runs) and a silent wrap
                    // to a bogus range in release. Creation never emits such a
                    // port, but this value comes from a file on disk, so bound it
                    // here rather than trusting the writer.
                    && port <= (u16::MAX - 99) as u64
                {
                    ports.push(port as u16);
                }
            }
        }
        Ok(ports)
    }

    /// 检查并按需修补 base config 的 outbound：
    /// - `direct`：把已弃用的 `settings.domainStrategy` 迁移到
    ///   `streamSettings.sockopt.domainStrategy`；无 IPv6 出口路由时确保为 "UseIPv4"；
    /// - `blocked`：把已弃用的 `blackhole` 迁移为 `freedom` + 封锁 `firewall` 规则。
    ///
    /// 返回值指示是否对 config 产生了实质性修改。
    pub fn patch_base_outbounds(config: &mut Value, has_ipv6: bool) -> bool {
        fn ensure_object<'a>(
            obj: &'a mut serde_json::Map<String, Value>,
            key: &str,
        ) -> &'a mut serde_json::Map<String, Value> {
            if !obj.get(key).is_some_and(Value::is_object) {
                obj.insert(key.to_string(), Value::Object(Default::default()));
            }
            obj.get_mut(key)
                .and_then(Value::as_object_mut)
                .expect("just inserted object")
        }

        let mut modified = false;
        let Some(outbounds) = config.get_mut("outbounds").and_then(|v| v.as_array_mut()) else {
            return false;
        };
        for ob in outbounds {
            let Some(obj) = ob.as_object_mut() else {
                continue;
            };
            let is_direct = obj.get("tag").and_then(Value::as_str) == Some("direct");
            let is_legacy_blackhole =
                obj.get("protocol").and_then(Value::as_str) == Some("blackhole");

            if is_direct {
                let mut strategy = obj
                    .get_mut("settings")
                    .and_then(Value::as_object_mut)
                    .and_then(|settings| settings.remove("domainStrategy"));
                if strategy.is_some() {
                    modified = true;
                }
                if !has_ipv6 {
                    strategy = Some(serde_json::json!("UseIPv4"));
                }
                let Some(strategy) = strategy else {
                    continue;
                };

                let stream = ensure_object(obj, "streamSettings");
                let sockopt = ensure_object(stream, "sockopt");
                if sockopt.get("domainStrategy") != Some(&strategy) {
                    sockopt.insert("domainStrategy".to_string(), strategy);
                    modified = true;
                }
            } else if is_legacy_blackhole {
                obj.insert("protocol".to_string(), serde_json::json!("freedom"));
                obj.insert(
                    "settings".to_string(),
                    serde_json::json!({"firewall": [{"action": "block"}]}),
                );
                modified = true;
            }
        }
        modified
    }

    /// 给所有 REALITY 入站补齐 fallback 限速（幂等），并迁掉旧版写死的
    /// `minClientVer: "1.0.0"`（留空即跟随上游默认）。
    ///
    /// 语义：
    /// - 缺失 → 写入一组区间内的随机值；
    /// - 正好等于旧版本写死的值 → 迁移成随机值（否则存量节点永远停在旧常量）；
    /// - 其余（运维手工设置，含 `bytesPerSec: 0` 显式关闭）→ 不碰；
    /// - 旧 `minClientVer: "1.0.0"` → 删除；其余手工值 → 保留。
    ///
    /// 返回被改动的入站数量（0 = 无改动）。畸形输入一律返回 0 且不 panic。
    pub fn patch_reality_fallback_limits(config: &mut Value) -> usize {
        let Some(inbounds) = config.get_mut("inbounds").and_then(Value::as_array_mut) else {
            return 0;
        };

        let mut patched = 0usize;
        for inbound in inbounds {
            let Some(rs) = inbound
                .get_mut("streamSettings")
                .and_then(|s| s.get_mut("realitySettings"))
                .and_then(Value::as_object_mut)
            else {
                continue;
            };

            let mut changed = false;
            // 旧版写死的 "1.0.0" 迁回官方默认（留空 = 无下限）；手工值不碰。
            if rs.get("minClientVer").and_then(Value::as_str) == Some("1.0.0") {
                rs.remove("minClientVer");
                changed = true;
            }
            let (up, down) = random_fallback_limits();
            for (key, (after, rate, burst), legacy) in [
                ("limitFallbackUpload", up, LEGACY_FALLBACK_UPLOAD),
                ("limitFallbackDownload", down, LEGACY_FALLBACK_DOWNLOAD),
            ] {
                // 缺失 → 补；正好等于旧版本的写死值 → 迁移；其余（手工值）→ 保留。
                let needs_write = match rs.get(key) {
                    None => true,
                    Some(v) => is_legacy_limit(v, legacy),
                };
                if !needs_write {
                    continue;
                }
                rs.insert(
                    key.to_string(),
                    json!({
                        "afterBytes": after,
                        "bytesPerSec": rate,
                        "burstBytesPerSec": burst,
                    }),
                );
                changed = true;
            }
            if changed {
                patched += 1;
            }
        }
        patched
    }

    /// 扫描目录下的入站片段，给缺限速的 REALITY 入站补齐 fallback 限速。
    ///
    /// 返回 `(改写文件数, 补齐入站数)`。best-effort：单个文件读/解析/写失败
    /// 只记 warn 并继续，绝不阻断启动（存量节点可能被运维改到一半）。
    ///
    /// `00_base.json` 与非 `*_inbounds.json` 文件不在扫描范围（见
    /// `list_inbound_files_in`），避免误改基础配置与路由文件。
    /// 是否需要重启核心：本次补了东西，**或**磁盘配置比核心进程新。
    ///
    /// 后一条是兜底：存量节点可能被旧版本写过、但从未重启过核心，此时本次补丁
    /// 数量为 0，只看 `patched` 会永远漏掉。
    fn needs_core_restart(
        patched: usize,
        core_running: bool,
        core_started: Option<u64>,
        conf_mtime: Option<u64>,
    ) -> bool {
        if !core_running {
            return false;
        }
        if patched > 0 {
            return true;
        }
        matches!((core_started, conf_mtime), (Some(start), Some(mtime)) if mtime > start)
    }

    /// 结合调用方意图与 `needs_core_restart` 的最终判定。
    ///
    /// 只有启动路径（后续没有 reload）才允许 `restart_on_stale = true`；
    /// `reload_core()` / 安装流程会在本函数收尾后自己重启，再自愈重启一次
    /// 会触发 systemd StartLimitBurst。
    fn should_restart_for_config(
        restart_on_stale: bool,
        patched: usize,
        core_running: bool,
        core_started: Option<u64>,
        conf_mtime: Option<u64>,
    ) -> bool {
        restart_on_stale
            && Self::needs_core_restart(patched, core_running, core_started, conf_mtime)
    }

    /// 目录下 `*_inbounds.json` 的最新修改时间（Unix 秒）。
    async fn newest_conf_mtime(dir: &Path) -> Option<u64> {
        let mut newest: Option<u64> = None;
        for file in Self::list_inbound_files_in(dir).await {
            let Ok(meta) = fs::metadata(&file).await else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH) else {
                continue;
            };
            let secs = elapsed.as_secs();
            newest = Some(newest.map_or(secs, |n| n.max(secs)));
        }
        newest
    }

    /// 核心进程的启动时间（Unix 秒）。通过 `/proc/<pid>/stat` 第 22 字段
    /// （自开机以来的时钟节拍）加开机时间换算，避开 `systemctl show` 的本地化输出。
    fn core_start_unix() -> Option<u64> {
        // SAFETY: `sysconf` 是纯查询，失败返回 -1 或 0，无副作用。
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 {
            return None;
        }
        let ticks = ticks as f64;

        let uptime: f64 = std::fs::read_to_string("/proc/uptime")
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64();
        let boot = now - uptime;

        for entry in std::fs::read_dir("/proc").ok()? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if std::fs::read_to_string(path.join("comm")).is_ok_and(|c| c.trim() == "wwps-core") {
                let stat = std::fs::read_to_string(path.join("stat")).ok()?;
                // 进程名可能含空格，按最后一个 ")" 切分更稳。
                let rest = stat.rsplit_once(") ")?.1;
                // 第 22 字段 starttime = comm 之后第 20 个字段（state 是第 3 个）。
                let start_ticks: f64 = rest.split_whitespace().nth(19)?.parse().ok()?;
                return Some((boot + start_ticks / ticks) as u64);
            }
        }
        None
    }

    pub(crate) async fn ensure_reality_fallback_limits_in(dir: &Path) -> (usize, usize) {
        let mut files_changed = 0usize;
        let mut inbounds_patched = 0usize;

        for file in Self::list_inbound_files_in(dir).await {
            let path = Path::new(&file);
            let Ok(content) = fs::read_to_string(path).await else {
                log::warn!("REALITY fallback 自愈：无法读取 {file}");
                continue;
            };
            let Ok(mut config) = serde_json::from_str::<Value>(&content) else {
                log::warn!("REALITY fallback 自愈：JSON 解析失败，跳过 {file}");
                continue;
            };

            // 计数直接取补丁的返回值：迁移（旧值→随机值）也算改动，单独预数会漏。
            let patched = Self::patch_reality_fallback_limits(&mut config);
            if patched == 0 {
                continue;
            }

            let Ok(out) = serde_json::to_string_pretty(&config) else {
                log::warn!("REALITY fallback 自愈：序列化失败，跳过 {file}");
                continue;
            };

            // 先写临时文件再 rename：中断不会留下半个配置。
            // rename 会带过临时文件的权限位，所以先按原文件权限设好，
            // 避免把含 privateKey 的配置从 0600 放宽成 0644。
            #[cfg(unix)]
            let prev_mode = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(path)
                    .await
                    .ok()
                    .map(|m| m.permissions().mode())
            };

            let tmp = path.with_extension("json.tmp");
            if let Err(e) = fs::write(&tmp, out).await {
                log::warn!(
                    "REALITY fallback 自愈：写临时文件 {} 失败: {e}",
                    tmp.display()
                );
                continue;
            }

            #[cfg(unix)]
            if let Some(mode) = prev_mode {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) =
                    fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await
                {
                    log::warn!(
                        "REALITY fallback 自愈：设置临时文件权限失败 {}: {e}",
                        tmp.display()
                    );
                }
            }
            if let Err(e) = fs::rename(&tmp, path).await {
                log::warn!("REALITY fallback 自愈：替换 {file} 失败: {e}");
                let _ = fs::remove_file(&tmp).await;
                continue;
            }

            files_changed += 1;
            inbounds_patched += patched;
        }

        (files_changed, inbounds_patched)
    }

    /// `restart_on_stale`: true = 启动自愈（之后无 reload）；false = 调用方随后会立即重启，避免 systemd 双重启动。
    pub async fn ensure_base_config(restart_on_stale: bool) -> Result<()> {
        use crate::core::paths::xray;

        if let Err(e) = crate::core::system::maintenance::MaintenanceManager::ensure_geodata().await
        {
            log::warn!("确保 geodata 文件失败: {}", e);
        }

        // 存量自愈：早期版本生成的 REALITY 入站没有 fallback 限速，等于把 VPS
        // 变成不限速的公开中继。
        //
        // 只写文件不够：运行中的核心不会重读配置。2026-11-21 两次实测都撞到
        // 「文件已改、进程还是旧的」，所以这里不仅看「本次补了多少」，还比较
        // 「磁盘最新 mtime vs 核心启动时间」——后者能兜住上一个版本补过、但从未
        // 重启过的存量节点（换二进制时不会再有字段缺失，只靠 patched 永远为 0）。
        //
        // 不能调 `reload_core()`：它自身会回调本函数，形成递归。直接控制服务。
        let (files, inbounds) =
            Self::ensure_reality_fallback_limits_in(Path::new(xray::CONF_DIR)).await;
        let (core_running, _) = crate::core::system::SystemMonitor::get_core_status().await;
        let core_start = Self::core_start_unix();
        let conf_mtime = Self::newest_conf_mtime(Path::new(xray::CONF_DIR)).await;
        if Self::should_restart_for_config(
            restart_on_stale,
            inbounds,
            core_running,
            core_start,
            conf_mtime,
        ) {
            match crate::core::system::maintenance::MaintenanceManager::control_service(
                "wwps-core",
                crate::core::cmd_action::ServiceAction::Restart,
            )
            .await
            {
                Ok(()) => {
                    if inbounds > 0 {
                        log::warn!(
                            "REALITY fallback 限速已收敛并重启核心生效：{inbounds} 个入站 / {files} 个文件"
                        );
                    } else {
                        log::warn!("检测到核心运行的是旧配置，已重启 wwps-core 收敛");
                    }
                }
                Err(e) => log::warn!(
                    "REALITY fallback 限速已收敛：{inbounds} 个入站 / {files} 个文件；重启 wwps-core 失败（{e}），需手动重启后生效"
                ),
            }
        } else if inbounds > 0 {
            log::warn!(
                "REALITY fallback 限速已补齐：{inbounds} 个入站 / {files} 个文件（{}）",
                if core_running {
                    "核心重启后生效"
                } else {
                    "核心未运行，下次启动生效"
                }
            );
        }

        let base_path = format!("{}/00_base.json", xray::CONF_DIR);

        let exists = match tokio::fs::try_exists(&base_path).await {
            Ok(true) => true,
            Ok(false) => false,
            Err(e) => {
                log::warn!("检查基础配置存在性失败: {}", e);
                false
            }
        };

        let has_ipv6 = crate::core::system::SystemMonitor::has_ipv6_egress();

        if exists {
            if let Ok(content) = tokio::fs::read_to_string(&base_path).await
                && let Ok(mut config) = serde_json::from_str::<serde_json::Value>(&content)
                && Self::patch_base_outbounds(&mut config, has_ipv6)
                && let Ok(new_content) = serde_json::to_string_pretty(&config)
                && tokio::fs::write(&base_path, new_content).await.is_ok()
            {
                log::info!(
                    "已自愈 00_base.json 的 direct outbound: has_ipv6={}",
                    has_ipv6
                );
            }
            return Ok(());
        }

        tokio::fs::create_dir_all(xray::CONF_DIR)
            .await
            .context("创建配置目录失败")?;

        let default_rules: Vec<Value> = ROUTING_RULES
            .iter()
            .filter(|r| r.default_enabled)
            .map(RoutingManager::rule_def_to_json)
            .collect();

        let direct_outbound = if !has_ipv6 {
            serde_json::json!({
                "protocol": "freedom",
                "settings": {},
                "streamSettings": {"sockopt": {"domainStrategy": "UseIPv4"}},
                "tag": "direct"
            })
        } else {
            serde_json::json!({"protocol": "freedom", "settings": {}, "tag": "direct"})
        };

        let base_config = serde_json::json!({
            "log": {"loglevel": "warning"},
            "dns": {
                "servers": ["https+local://1.1.1.1/dns-query", "https+local://8.8.8.8/dns-query"],
                "tag": "dns"
            },
            "routing": {
                "domainStrategy": "IPIfNonMatch",
                "rules": default_rules
            },
            "outbounds": [
                direct_outbound,
                {
                    "protocol": "freedom",
                    "settings": {"firewall": [{"action": "block"}]},
                    "tag": "blocked"
                }
            ]
        });

        let content = serde_json::to_string_pretty(&base_config).context("序列化基础配置失败")?;
        tokio::fs::write(&base_path, content)
            .await
            .context("写入基础配置失败")?;

        log::info!(
            "已创建 wwps-core 基础配置 (has_ipv6={}): {}",
            has_ipv6,
            base_path
        );
        Ok(())
    }
}

/// 取 `label:` 之后第一个非空行（同行的剩余内容也算）。
///
/// 标签匹配忽略 ASCII 大小写并容忍行首尾空白；值保持原样（仅去空白）。
fn ech_value_after_label(stdout: &str, label: &str) -> Option<String> {
    let mut lines = stdout.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let Some(head) = trimmed.get(..label.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(label) {
            continue;
        }
        let rest = trimmed[label.len()..].trim();
        if !rest.is_empty() {
            return Some(rest.to_string());
        }
        return lines
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string);
    }
    None
}

/// 解析 `xray tls ech --serverName X` 输出，返回 `(config_list, server_keys)`。
///
/// 输出形如：
/// ```text
/// ECH config list:
/// <base64>
/// ECH server keys:
/// <base64>
/// ```
pub(crate) fn parse_ech_key_output(stdout: &str) -> Option<(String, String)> {
    Some((
        ech_value_after_label(stdout, "ECH config list:")?,
        ech_value_after_label(stdout, "ECH server keys:")?,
    ))
}

pub(crate) async fn run_wwps_core_cmd(args: &[&str]) -> Result<String> {
    let (status, stdout, stderr) =
        run_cmd_output(xray::BIN, args, ConfigManager::TIMEOUT_WWPS_CORE).await?;

    if status.success() {
        Ok(stdout)
    } else {
        anyhow::bail!("wwps-core (Xray-core) {:?} 执行失败: {}", args, stderr)
    }
}

#[cfg(test)]
mod tests {
    use super::super::kcp_mask::KcpMask;
    use super::*;
    use anyhow::anyhow;
    use percent_encoding::percent_decode_str;

    const TEST_DECRYPTION: &str = "testdecryptionkey";
    const TEST_ENCRYPTION: &str = "testencryptionkey";

    #[test]
    fn test_build_xdrive_vless_inbound_architecture() {
        use crate::core::xray::xdrive::XdriveConfig;

        let tag = "inbound-vless-xdrive";
        let uuid = "test-uuid-1234";
        let email = "admin@aegis";
        let decryption = "test-decryption-key";
        let port = 10086;
        let xdrive =
            XdriveConfig::new_cloudflare_r2("test-acc", "test-bucket", "ak", "sk", "aegis-xdrive");

        let inbound =
            ConfigManager::build_xdrive_vless_inbound(tag, uuid, email, port, &xdrive, decryption);

        // 验证架构合规性（遵循 Xray-core PR #7182 规范）
        assert_eq!(
            inbound["listen"], "127.0.0.1",
            "必须使用本地监听 127.0.0.1 避免公网暴露"
        );
        assert_eq!(inbound["port"], 10086, "必须指定非零独立监听端口");
        assert_eq!(inbound["protocol"], "vless");
        assert_eq!(inbound["settings"]["decryption"], "test-decryption-key");
        assert_eq!(inbound["settings"]["clients"][0]["id"], "test-uuid-1234");
        assert!(
            inbound["settings"]["clients"][0]
                .get("encryption")
                .is_none(),
            "VLESS 入站客户端配置不得包含 encryption"
        );
        assert!(
            inbound["settings"]["clients"][0].get("flow").is_none(),
            "XDRIVE 必须禁止 flow"
        );

        // 验证 streamSettings
        assert_eq!(inbound["streamSettings"]["network"], "xdrive");
        let xdrive_settings = &inbound["streamSettings"]["xdriveSettings"];
        assert_eq!(xdrive_settings["service"], "s3");
        assert_eq!(
            xdrive_settings["endpoint"],
            "https://test-acc.r2.cloudflarestorage.com/test-bucket"
        );
        assert_eq!(xdrive_settings["s3"]["prefix"], "aegis-xdrive");
        assert_eq!(xdrive_settings["s3"]["region"], "auto");
        assert!(xdrive_settings["s3"].get("bucket").is_none());
    }

    #[test]
    fn test_generate_client_link_xdrive() {
        use crate::core::xray::xdrive::XdriveConfig;

        let uuid = "test-uuid-xdrive";
        let email = "admin@aegis";
        let encryption = "x25519-secret-key";
        let port = 10086;
        let xdrive = XdriveConfig::new_cloudflare_r2(
            "test-acc-id",
            "test-bucket",
            "ak",
            "sk",
            "aegis-xdrive",
        );

        let link =
            ConfigManager::generate_xdrive_client_link(uuid, email, port, &xdrive, encryption);

        assert!(link.starts_with("vless://test-uuid-xdrive@127.0.0.1:10086?"));
        assert!(link.contains("type=xdrive"));
        assert!(link.contains("service=s3"));
        assert!(
            link.contains(
                "endpoint=https%3A%2F%2Ftest-acc-id.r2.cloudflarestorage.com%2Ftest-bucket"
            )
        );
        assert!(link.contains("encryption=x25519-secret-key"));
        assert!(link.contains("mux=true"));
        assert!(link.contains("region=auto"));
        assert!(link.contains("prefix=aegis-xdrive"));
        assert!(!link.contains("remoteFolder="));
        assert!(!link.contains("bucket="));
        assert!(!link.contains("pathStyle="));
        assert!(link.contains("secrets=ak%2Csk") || link.contains("secrets=ak,sk"));
        assert!(link.ends_with("#admin%40aegis"));
    }

    #[test]
    fn test_generate_client_link_xdrive_carries_tuning_in_extra() {
        use crate::core::xray::xdrive::XdriveConfig;
        use percent_encoding::percent_decode_str;

        let xdrive = XdriveConfig::new_cloudflare_r2("acc", "bucket", "ak", "sk", "aegis-xdrive");
        let link = ConfigManager::generate_xdrive_client_link(
            "test-uuid-xdrive",
            "admin@aegis",
            10086,
            &xdrive,
            "test-encryption-key",
        );

        let encoded = link
            .split("&extra=")
            .nth(1)
            .expect("XDRIVE 分享链接必须携带 extra")
            .split('#')
            .next()
            .unwrap();
        let decoded = percent_decode_str(encoded).decode_utf8().unwrap();
        let extra: Value = serde_json::from_str(&decoded).unwrap();

        assert_eq!(extra["segmentBytes"], 524288);
        assert_eq!(extra["pollIntervalMs"], 50);
        assert_eq!(extra["maxPollIntervalMs"], 15000);
        assert_eq!(extra["flushIntervalMs"], 30);
        assert_eq!(extra["eagerWindowMs"], 3000);
        assert_eq!(extra["concurrency"], 16);
    }

    #[test]
    fn test_xdrive_session_ttl_seconds_is_exposed() {
        use crate::core::xray::xdrive::XdriveConfig;
        use percent_encoding::percent_decode_str;

        let mut xdrive =
            XdriveConfig::new_cloudflare_r2("acc", "bucket", "ak", "sk", "aegis-xdrive");
        xdrive.session_ttl_seconds = Some(3600);

        // 1) 进 xdriveSettings（引擎读的就是这个字段名）
        let inbound = ConfigManager::build_xdrive_vless_inbound(
            "test",
            "test-uuid",
            "admin@aegis",
            10086,
            &xdrive,
            "test-key",
        );
        assert_eq!(
            inbound["streamSettings"]["xdriveSettings"]["sessionTtlSeconds"],
            3600
        );

        // 2) 进分享链接 extra（客户端只从 extra 读流控字段）
        let link = ConfigManager::generate_xdrive_client_link(
            "test-uuid-xdrive",
            "admin@aegis",
            10086,
            &xdrive,
            "test-encryption-key",
        );
        let encoded = link
            .split("&extra=")
            .nth(1)
            .expect("XDRIVE 分享链接必须携带 extra")
            .split('#')
            .next()
            .unwrap();
        let decoded = percent_decode_str(encoded).decode_utf8().unwrap();
        let extra: Value = serde_json::from_str(&decoded).unwrap();
        assert_eq!(extra["sessionTtlSeconds"], 3600);

        // 3) 不设置时两个位置都不得出现，交给引擎默认 300s
        let plain = XdriveConfig::new_cloudflare_r2("acc", "bucket", "ak", "sk", "aegis-xdrive");
        let inbound = ConfigManager::build_xdrive_vless_inbound(
            "test",
            "test-uuid",
            "admin@aegis",
            10086,
            &plain,
            "test-key",
        );
        assert!(
            inbound["streamSettings"]["xdriveSettings"]
                .get("sessionTtlSeconds")
                .is_none(),
            "未设置 session_ttl_seconds 时不得写入，保持引擎默认 300s"
        );
    }

    #[test]
    fn test_generate_client_link_xdrive_google_drive() {
        use crate::core::xray::xdrive::XdriveConfig;

        let uuid = "test-uuid-gdrive";
        let email = "admin@aegis";
        let encryption = "x25519-secret-key";
        let port = 10086;
        let xdrive = XdriveConfig::new_google_drive(
            "test-client-id",
            "test-client-secret",
            "test-refresh-token",
            "aegis-gdrive-folder",
        );

        let link =
            ConfigManager::generate_xdrive_client_link(uuid, email, port, &xdrive, encryption);

        assert!(link.contains("secrets=test-client-id,test-client-secret,test-refresh-token"));
        assert!(link.contains("www.google.com:443"));
        assert!(link.contains("type=xdrive"));
        assert!(link.contains("service=google-drive"));
        assert!(link.contains("remoteFolder=aegis-gdrive-folder"));
        assert!(link.contains("encryption=x25519-secret-key"));
        assert!(link.contains("security=tls"));
        assert!(link.contains("sni=www.google.com"));
        assert!(link.contains("alpn=h2"));
        assert!(link.contains("mux=true"));
        assert!(link.ends_with("#admin%40aegis"));
    }

    #[test]
    fn test_generate_client_link_xdrive_onedrive() {
        use crate::core::xray::xdrive::XdriveConfig;

        let uuid = "test-uuid-onedrive";
        let email = "admin@aegis";
        let encryption = "x25519-secret-key";
        let port = 10086;
        let xdrive = XdriveConfig::new_onedrive_custom(
            "test-client-id",
            "test-client-secret",
            "test-refresh-token",
            "/xray_tunnel",
        );

        let link =
            ConfigManager::generate_xdrive_client_link(uuid, email, port, &xdrive, encryption);

        assert!(link.contains("secrets=test-client-id,test-client-secret,test-refresh-token"));
        assert!(link.contains("graph.microsoft.com:443"));
        assert!(link.contains("type=xdrive"));
        assert!(link.contains("service=onedrive"));
        assert!(link.contains("remoteFolder=xray_tunnel"));
        assert!(link.contains("encryption=x25519-secret-key"));
        assert!(link.contains("security=tls"));
        assert!(link.contains("sni=graph.microsoft.com"));
        assert!(link.contains("alpn=h2"));
        assert!(link.contains("mux=true"));
        assert!(link.ends_with("#admin%40aegis"));
    }

    #[test]
    fn test_build_xdrive_vless_inbound_onedrive_template() {
        use crate::core::xray::xdrive::XdriveConfig;

        let tag = "inbound-vless-onedrive";
        let uuid = "test-uuid-onedrive-1234";
        let email = "onedrive@aegis";
        let decryption = "test-decryption-key";
        let port = 10087;
        let xdrive = XdriveConfig::new_onedrive_custom(
            "test-client-id",
            "test-client-secret",
            "test-refresh-token",
            "/xray_tunnel",
        );

        let inbound =
            ConfigManager::build_xdrive_vless_inbound(tag, uuid, email, port, &xdrive, decryption);

        // 基础网络与协议断言
        assert_eq!(inbound["listen"], "127.0.0.1");
        assert_eq!(inbound["port"], 10087);
        assert_eq!(inbound["protocol"], "vless");
        assert_eq!(inbound["settings"]["decryption"], "test-decryption-key");
        assert_eq!(
            inbound["settings"]["clients"][0]["id"],
            "test-uuid-onedrive-1234"
        );
        assert_eq!(inbound["streamSettings"]["network"], "xdrive");

        let xdrive_settings = &inbound["streamSettings"]["xdriveSettings"];
        assert_eq!(
            xdrive_settings["service"], "template",
            "OneDrive 必须转换为 Xray template 服务"
        );
        assert_eq!(xdrive_settings["endpoint"], "xray_tunnel");
        assert_eq!(
            xdrive_settings["secrets"],
            json!(["test-client-id", "test-client-secret", "test-refresh-token"])
        );
        assert_eq!(xdrive_settings["segmentBytes"], 1048576);
        assert_eq!(xdrive_settings["flushIntervalMs"], 100);
        assert_eq!(xdrive_settings["pollIntervalMs"], 1500);
        assert_eq!(xdrive_settings["maxPollIntervalMs"], 15000);
        assert_eq!(xdrive_settings["concurrency"], 2);
        assert_eq!(xdrive_settings["holeTimeoutMs"], 60000);

        // 验证 template 字段及其核心结构
        let template = &xdrive_settings["template"];
        assert_eq!(template["flatten"], true, "template.flatten 必须为 true");
        assert_eq!(
            template["auth"]["tokenUrl"],
            "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            "template.auth.tokenUrl 必须为微软 OAuth 端点"
        );
        let names_regex = template["list"]["namesRegex"].as_str().unwrap();
        assert!(
            names_regex.contains("([^\"]+)"),
            "template.list.namesRegex 必须包含捕获组"
        );

        // 验证 VLESS 分享链接生成正常
        let link = ConfigManager::generate_xdrive_client_link(uuid, email, port, &xdrive, "none");
        assert!(link.starts_with("vless://test-uuid-onedrive-1234@graph.microsoft.com:443?"));
        assert!(link.contains("type=xdrive"));
        assert!(link.contains("service=onedrive"));
        assert!(link.contains("remoteFolder=xray_tunnel"));
        assert!(link.contains("secrets=test-client-id,test-client-secret,test-refresh-token"));
        assert!(link.ends_with("#onedrive%40aegis"));
    }

    #[test]
    fn test_build_reality_vless_inbound_architecture() {
        let tag = "TEST_TAG";
        let port = 443;
        let uuid = "test-uuid";
        let email = "test-email";
        let sni = "example.com";
        let pub_key = "pub";
        let priv_key = "priv";
        let short_id = "sid";

        let vless = ConfigManager::build_reality_vless_inbound(
            tag,
            port,
            uuid,
            email,
            sni,
            pub_key,
            priv_key,
            short_id,
            IpVersion::IPv4,
            Proto::Vision,
            None,
            false,
        );

        // 验证架构合规性
        assert_eq!(vless["listen"], "0.0.0.0", "必须使用 Direct Listen 0.0.0.0");
        assert_eq!(vless["protocol"], "vless");
        assert_eq!(vless["streamSettings"]["security"], "reality");

        // 验证没有 Dokodemo 相关的残留
        assert!(
            vless.get("settings").unwrap().get("address").is_none(),
            "不能包含 dokodemo address 设置"
        );

        // 验证关键参数
        assert_eq!(vless["settings"]["clients"][0]["id"], "test-uuid");
        assert_eq!(
            vless["streamSettings"]["realitySettings"]["target"],
            "example.com:443"
        );
        assert_eq!(
            vless["streamSettings"]["realitySettings"]["serverNames"][0],
            "example.com"
        );

        assert!(
            vless["streamSettings"]["realitySettings"]
                .get("minClientVer")
                .is_none(),
            "REALITY 入站不应写死 minClientVer，留空即跟随上游默认"
        );
    }

    #[test]
    fn generated_xhttp_paths_use_realistic_resource_format() {
        for _ in 0..128 {
            let path = ConfigManager::generate_random_path();
            let (base, id) = path
                .rsplit_once('/')
                .expect("path must contain a resource ID");

            assert!(
                XHTTP_PATH_BASES.contains(&base),
                "unexpected path base: {path}"
            );
            assert_eq!(id.len(), 10, "resource ID must be 10 characters: {path}");
            assert!(
                id.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()),
                "resource ID must be lowercase ASCII alphanumeric: {path}"
            );
            assert!(!path.contains('?'), "path must not contain a query: {path}");
            assert!(
                !path.starts_with("/xhttp_"),
                "legacy prefix remains: {path}"
            );
        }
    }

    #[test]
    fn test_xhttp_dynamic_path() {
        let tag = "XHTTP_TAG";
        let port = 8443;
        let uuid = "xhttp-uuid";
        let email = "xhttp-email";
        let sni = "google.com";
        let pub_key = "pbk";
        let priv_key = "prk";
        let short_id = "sid";
        let path = "/xhttp_random123";

        let vless = ConfigManager::build_reality_vless_inbound(
            tag,
            port,
            uuid,
            email,
            sni,
            pub_key,
            priv_key,
            short_id,
            IpVersion::IPv4,
            Proto::XHTTP,
            Some(path),
            false,
        );

        assert_eq!(vless["streamSettings"]["network"], "xhttp");
        assert_eq!(vless["streamSettings"]["xhttpSettings"]["path"], path);
        assert_eq!(vless["streamSettings"]["xhttpSettings"]["mode"], "auto");
        // 验证 XHTTP 没有 flow
        assert!(vless["settings"]["clients"][0].get("flow").is_none());
    }

    #[test]
    fn test_resolve_public_hosts_rejects_missing_ipv4_for_ipv4_mode() {
        let result = ConfigManager::resolve_public_hosts(
            IpVersion::IPv4,
            Err(anyhow!("missing ipv4")),
            Ok("::1".to_string()),
        );

        assert!(result.is_err());
    }

    #[test]
    fn test_resolve_public_hosts_requires_both_families_for_split_stack() {
        let result = ConfigManager::resolve_public_hosts(
            IpVersion::SplitStackV6Primary,
            Err(anyhow!("missing ipv4")),
            Ok("2001:db8::1".to_string()),
        );

        assert!(result.is_err());
    }

    #[test]
    fn test_resolve_public_hosts_requires_both_families_for_split_stack_v4_primary() {
        let result = ConfigManager::resolve_public_hosts(
            IpVersion::SplitStackV4Primary,
            Ok("198.51.100.1".to_string()),
            Err(anyhow!("missing ipv6")),
        );

        assert!(result.is_err());
    }

    #[test]
    fn test_generate_client_link_xhttp_split_v6_primary_formats_remote_and_download_address() {
        let uuid = "11111111-1111-1111-1111-111111111111";
        let host_v6 = "2001:db8::10";
        let port = 443;
        let sni = "example.com";
        let pbk = "pub_key";
        let sid = "abcd1234";
        let email = "test-user";
        let path = "/xhttp_path";
        let host_v4_secondary = "198.51.100.10";

        let link = ConfigManager::generate_client_link(
            uuid,
            host_v6,
            port,
            sni,
            pbk,
            sid,
            email,
            IpVersion::SplitStackV6Primary,
            Proto::XHTTP,
            Some(path),
            Some(host_v4_secondary),
            false,
        );

        assert!(
            link.contains(&format!("vless://{}@[{}]:{}", uuid, host_v6, port)),
            "remote-host 应为方括号包裹的 IPv6"
        );
        assert!(link.contains("type=xhttp"));
        assert!(link.contains("security=reality"));
        assert!(link.contains("mode=auto"));
        assert!(link.contains("&extra="));

        // 提取 extra 参数值（可能其后有 &pqv=，需只取到下一个 &）
        let extra_encoded = link
            .split("&extra=")
            .nth(1)
            .and_then(|s| s.split('#').next())
            .and_then(|s| s.split('&').next())
            .expect("应存在 extra 参数");
        let extra_decoded = percent_decode_str(extra_encoded)
            .decode_utf8()
            .expect("extra 应可解码");
        let extra_json: Value = serde_json::from_str(&extra_decoded).expect("extra 应为合法 JSON");

        assert_eq!(
            extra_json["downloadSettings"]["address"], host_v4_secondary,
            "v6上v4下时，downloadSettings.address 应为 IPv4"
        );
        assert_eq!(extra_json["downloadSettings"]["port"], port);
        assert_eq!(extra_json["downloadSettings"]["network"], "xhttp");
        assert_eq!(extra_json["downloadSettings"]["security"], "reality");
        assert_eq!(
            extra_json["downloadSettings"]["realitySettings"]["serverName"],
            sni
        );
    }

    #[test]
    fn test_generate_client_link_xhttp_split_v4_primary_formats_remote_and_download_address() {
        let uuid = "22222222-2222-2222-2222-222222222222";
        let host_v4 = "198.51.100.20";
        let port = 443;
        let sni = "example.org";
        let pbk = "pub_key_2";
        let sid = "ef567890";
        let email = "test-user-2";
        let path = "/xhttp_path2";
        let host_v6_secondary = "2001:db8::20";

        let link = ConfigManager::generate_client_link(
            uuid,
            host_v4,
            port,
            sni,
            pbk,
            sid,
            email,
            IpVersion::SplitStackV4Primary,
            Proto::XHTTP,
            Some(path),
            Some(host_v6_secondary),
            false,
        );

        assert!(
            link.contains(&format!("vless://{}@{}:{}", uuid, host_v4, port)),
            "remote-host 应为 IPv4 且不带方括号"
        );
        assert!(!link.contains(&format!("@[{}]:", host_v4)));
        assert!(link.contains("&extra="));

        // 提取 extra 参数值（可能其后有 &pqv=，需只取到下一个 &）
        let extra_encoded = link
            .split("&extra=")
            .nth(1)
            .and_then(|s| s.split('#').next())
            .and_then(|s| s.split('&').next())
            .expect("应存在 extra 参数");
        let extra_decoded = percent_decode_str(extra_encoded)
            .decode_utf8()
            .expect("extra 应可解码");
        let extra_json: Value = serde_json::from_str(&extra_decoded).expect("extra 应为合法 JSON");

        assert_eq!(
            extra_json["downloadSettings"]["address"], host_v6_secondary,
            "v4上v6下时，downloadSettings.address 应为 IPv6"
        );
        assert_eq!(extra_json["downloadSettings"]["port"], port);
        assert_eq!(extra_json["downloadSettings"]["network"], "xhttp");
        assert_eq!(extra_json["downloadSettings"]["security"], "reality");
        assert_eq!(
            extra_json["downloadSettings"]["realitySettings"]["serverName"],
            sni
        );
    }

    #[test]
    fn test_kcp_mask_variants_count() {
        assert_eq!(KcpMask::all_variants().len(), 13);
    }

    #[test]
    fn test_kcp_mask_code_roundtrip() {
        let codes = [
            "ml", "mla", "no", "sa", "su", "mld", "mlw", "mls", "mlu", "mldt", "mlg", "xi", "rl",
        ];
        for code in codes {
            let mask = KcpMask::from_code(code);
            assert!(mask.is_some(), "Failed to parse mask code: {}", code);
            assert_eq!(mask.unwrap().code(), code);
        }
    }

    fn test_padding() -> super::XhttpPadding {
        super::XhttpPadding {
            header: "X-Test-Header".into(),
            key: "_test".into(),
        }
    }

    #[test]
    fn tls_xhttp_inbound_uses_certificates_without_reality_fields() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let value = ConfigManager::build_tls_xhttp_inbound(
            "XHTTP-abcd-0",
            2053,
            "uuid",
            "mail",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/xhttp_a b",
            TEST_DECRYPTION,
            &test_padding(),
            None,
        );
        assert_eq!(value["settings"]["decryption"], TEST_DECRYPTION);
        assert_eq!(value["streamSettings"]["security"], "tls");
        assert_eq!(value["streamSettings"]["xhttpSettings"]["host"], "");
        assert_eq!(
            value["streamSettings"]["tlsSettings"]["certificates"][0]["certificateFile"],
            certs.fullchain.to_string_lossy().as_ref()
        );
        assert!(value["streamSettings"].get("realitySettings").is_none());
        assert_eq!(
            value["streamSettings"]["tlsSettings"]["alpn"],
            json!(["h2", "http/1.1"])
        );
        assert_eq!(value["streamSettings"]["tlsSettings"]["minVersion"], "1.3");
        assert!(value["streamSettings"].get("finalmask").is_none());
    }

    #[test]
    fn tls_xhttp_h3_inbound_uses_quic_settings() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let value = ConfigManager::build_tls_xhttp_inbound_with_alpn(
            "XHTTP-H3-abcd-0",
            443,
            "uuid",
            "mail",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/events/abc123",
            XhttpAlpn::H3,
            TEST_DECRYPTION,
            &test_padding(),
            None,
        );
        assert_eq!(value["settings"]["decryption"], TEST_DECRYPTION);
        let stream = &value["streamSettings"];
        assert_eq!(stream["tlsSettings"]["alpn"], json!(["h3"]));
        assert_eq!(stream["tlsSettings"]["minVersion"], "1.3");
        assert_eq!(stream["xhttpSettings"]["mode"], "stream-one");
        assert_eq!(
            stream["finalmask"]["quicParams"]["maxIncomingStreams"], 4096,
            "H3 需要抬高 QUIC 流上限（XTLS/Xray-core#7397）"
        );
        assert!(stream.get("realitySettings").is_none());
    }

    #[test]
    fn tls_xhttp_h3_link_uses_h3_and_stream_one() {
        let link = ConfigManager::generate_client_link_tls_with_alpn(
            "uuid",
            "example.com",
            443,
            "mail",
            "/events/abc123",
            XhttpAlpn::H3,
            TEST_ENCRYPTION,
            &test_padding(),
            None,
        );
        assert!(link.contains("alpn=h3"), "实际: {link}");
        assert!(link.contains("mode=stream-one"), "实际: {link}");
        assert!(
            link.contains("encryption=testencryptionkey"),
            "实际: {link}"
        );
        assert!(!link.contains("encryption=none"), "实际: {link}");
        for forbidden in ["pbk=", "sid=", "pqv=", "flow=", "alpn=h2"] {
            assert!(
                !link.contains(forbidden),
                "H3 链接不应包含 {forbidden}: {link}"
            );
        }
    }

    #[test]
    fn tls_xhttp_h3_node_uses_h3_tag_and_email() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let (config, link) = ConfigManager::build_tls_xhttp_node_with_alpn(
            0,
            443,
            "12345678-abcd-4abc-8def-1234567890ab",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/events/abc123",
            XhttpAlpn::H3,
            TEST_DECRYPTION,
            TEST_ENCRYPTION,
            None,
            None,
        );
        assert_eq!(config["tag"], "XHTTP-H3-12345678-0");
        assert_eq!(config["settings"]["decryption"], TEST_DECRYPTION);
        assert!(
            link.contains("encryption=testencryptionkey"),
            "实际: {link}"
        );
        assert!(!link.contains("encryption=none"), "实际: {link}");
        assert_eq!(
            config["settings"]["clients"][0]["email"], "12345678-vless_xhttp_h3",
            "inbound 客户端 email 应与链接一致"
        );
        assert!(
            link.ends_with("#12345678%2Dvless%5Fxhttp%5Fh3"),
            "实际: {link}"
        );
    }

    /// 回归：XHTTP+TLS 服务端必须显式写 `packet-up`，不能依赖 `auto`。
    ///
    /// `auto` 在 TLS + H2 下会选中 `stream-up`，而 `stream-up` 需要 h2c 全双工；
    /// Cloudflare 回源为 HTTP/1.1 半双工，会导致连接被掐断
    /// （见 XTLS/Xray-core#4359「xhttp无法使用stream-up通过CloudflareCDN」）。
    #[test]
    fn tls_xhttp_inbound_uses_packet_up_not_auto() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let value = ConfigManager::build_tls_xhttp_inbound(
            "XHTTP-abcd-0",
            443,
            "uuid",
            "mail",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/events/abc123",
            TEST_DECRYPTION,
            &test_padding(),
            None,
        );
        assert_eq!(
            value["streamSettings"]["xhttpSettings"]["mode"], "packet-up",
            "XHTTP+TLS inbound 必须显式用 packet-up"
        );
    }

    /// 回归：XHTTP+TLS 订阅链接必须带 `mode=packet-up`，引导客户端用正确模式。
    #[test]
    fn tls_xhttp_link_carries_packet_up_mode() {
        let link = ConfigManager::generate_client_link_tls(
            "uuid",
            "example.com",
            443,
            "mail",
            "/events/abc123",
            TEST_ENCRYPTION,
            &test_padding(),
            None,
        );
        assert!(
            link.contains("encryption=testencryptionkey"),
            "订阅链接必须带 VLESS 加密参数，实际: {link}"
        );
        assert!(
            !link.contains("encryption=none"),
            "订阅链接不应使用 encryption=none，实际: {link}"
        );
        assert!(
            link.contains("mode=packet-up"),
            "订阅链接必须显式带 packet-up，实际: {link}"
        );
        assert!(
            !link.contains("mode=auto"),
            "订阅链接不应再用 auto，实际: {link}"
        );
    }

    /// 回归：REALITY 场景保持 `auto` 不变（REALITY 的 auto 走 stream-one，不受影响）。
    #[test]
    fn reality_xhttp_keeps_auto_mode() {
        let src = include_str!("config.rs");
        let reality_link = src
            .lines()
            .find(|l| l.contains("security=reality") && l.contains("type=xhttp"))
            .expect("应存在 REALITY 的 xhttp 链接模板");
        assert!(
            reality_link.contains("mode=auto"),
            "REALITY 链接应保持 mode=auto，实际: {reality_link}"
        );
    }

    /// 回归：Cloudflare 只保留 443 一个端口。
    ///
    /// 同一域名下 CF 会随机回源到它支持的多个 HTTPS 备用端口
    /// （8443/2053/2083/2087/2096）之一。若服务端在这些端口都开了 inbound，
    /// 但各自 path 不同，CF 会把请求甩到错误的 inbound，导致 403/断连。
    /// 因此只保留 443，保证回源端口唯一。
    #[test]
    fn xhttp_tls_link_matches_716_and_excludes_reality_parameters() {
        let padding = test_padding();
        let link = ConfigManager::generate_client_link_tls(
            "uuid",
            "Example.COM",
            2053,
            "mail tag",
            "/xhttp_a b",
            TEST_ENCRYPTION,
            &padding,
            None,
        );
        assert!(
            link.starts_with("vless://uuid@example.com:2053?encryption=testencryptionkey&security=tls&sni=example%2Ecom&fp=chrome&alpn=h2&type=xhttp&host=example%2Ecom&path=%2Fxhttp%5Fa%20b&mode=packet-up&extra="),
            "实际: {link}"
        );
        assert!(link.ends_with("#mail%20tag"), "实际: {link}");
        let extra = link
            .split("&extra=")
            .nth(1)
            .unwrap()
            .split('#')
            .next()
            .unwrap();
        let extra_json: Value =
            serde_json::from_str(&percent_decode_str(extra).decode_utf8().unwrap()).unwrap();
        assert_eq!(extra_json, padding.to_json());
        for forbidden in ["pbk=", "sid=", "pqv=", "flow="] {
            assert!(!link.contains(forbidden));
        }
    }

    #[test]
    fn tls_xhttp_node_server_and_link_share_padding() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        for alpn in [XhttpAlpn::H2, XhttpAlpn::H3] {
            let (config, link) = ConfigManager::build_tls_xhttp_node_with_alpn(
                0,
                443,
                "12345678-abcd-4abc-8def-1234567890ab",
                "example.com",
                &certs,
                IpVersion::IPv4,
                "/events/abc123",
                alpn,
                TEST_DECRYPTION,
                TEST_ENCRYPTION,
                None,
                None,
            );
            assert_eq!(config["settings"]["decryption"], TEST_DECRYPTION);
            assert!(link.contains("encryption=testencryptionkey"));
            assert!(!link.contains("encryption=none"));
            let extra = link
                .split("&extra=")
                .nth(1)
                .expect("link should contain extra")
                .split(['#', '&'])
                .next()
                .unwrap();
            let extra_json: Value =
                serde_json::from_str(&percent_decode_str(extra).decode_utf8().unwrap()).unwrap();
            let settings = &config["streamSettings"]["xhttpSettings"];
            assert_eq!(extra_json.as_object().unwrap().len(), 5);
            for field in [
                "xPaddingObfsMode",
                "xPaddingMethod",
                "xPaddingPlacement",
                "xPaddingHeader",
                "xPaddingKey",
            ] {
                assert!(
                    settings.get(field).is_some_and(|v| !v.is_null()),
                    "settings missing field {field} for {alpn:?}"
                );
                assert!(
                    extra_json.get(field).is_some_and(|v| !v.is_null()),
                    "extra missing field {field} for {alpn:?}"
                );
                assert_eq!(
                    settings[field], extra_json[field],
                    "field {field} mismatch for {alpn:?}"
                );
            }
            assert!(
                settings.get("xPaddingBytes").is_none(),
                "xhttpSettings must not contain xPaddingBytes for {alpn:?}"
            );
            assert!(
                extra_json.get("xPaddingBytes").is_none(),
                "extra must not contain xPaddingBytes for {alpn:?}"
            );
            assert!(
                settings["xPaddingHeader"]
                    .as_str()
                    .unwrap()
                    .starts_with("X-")
            );
            assert!(settings["xPaddingKey"].as_str().unwrap().starts_with('_'));
        }
    }

    #[test]
    fn tls_xhttp_link_percent_encodes_non_alphanumeric_encryption_key() {
        let key = "vless.enc.test+key/value=1._x-2";
        let links = [
            ConfigManager::generate_client_link_tls(
                "uuid",
                "example.com",
                443,
                "mail",
                "/events/abc123",
                key,
                &test_padding(),
                None,
            ),
            ConfigManager::generate_client_link_tls_with_alpn(
                "uuid",
                "example.com",
                443,
                "mail",
                "/events/abc123",
                XhttpAlpn::H3,
                key,
                &test_padding(),
                None,
            ),
        ];
        for link in links {
            let query = link.split('?').nth(1).unwrap().split('#').next().unwrap();
            let encoded = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("encryption="))
                .expect("encryption query param missing");
            assert!(
                encoded
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '%'),
                "raw unencoded punctuation in encryption param: {encoded}"
            );
            let decoded = percent_decode_str(encoded).decode_utf8().unwrap();
            assert_eq!(decoded, key);
        }
    }

    #[test]
    fn parse_ech_key_output_reads_config_list_and_server_keys() {
        let stdout = "ECH config list: \nAEX+DQBB-test==\nECH server keys: \nAEX+DQBB-keys==\n";
        assert_eq!(
            super::parse_ech_key_output(stdout),
            Some(("AEX+DQBB-test==".to_string(), "AEX+DQBB-keys==".to_string()))
        );
        assert_eq!(super::parse_ech_key_output("garbage\n"), None);
        assert_eq!(super::parse_ech_key_output(""), None);

        // 同一行形式：标签后的内容直接作为值。
        assert_eq!(
            super::parse_ech_key_output("ECH config list: A==\nECH server keys: S==\n"),
            Some(("A==".to_string(), "S==".to_string()))
        );

        // CRLF 输出。
        assert_eq!(
            super::parse_ech_key_output("ECH config list:\r\nA==\r\nECH server keys:\r\nS==\r\n"),
            Some(("A==".to_string(), "S==".to_string()))
        );

        // 标签大小写与前后空白容忍。
        assert_eq!(
            super::parse_ech_key_output("  ech CONFIG LIST:   a==  \n  ECH Server Keys:   s==  \n"),
            Some(("a==".to_string(), "s==".to_string()))
        );

        // 缺少任一标签则失败。
        assert_eq!(super::parse_ech_key_output("ECH config list:\nA==\n"), None);
        assert_eq!(super::parse_ech_key_output("ECH server keys:\nS==\n"), None);
    }

    #[test]
    fn tls_xhttp_h2_inbound_min_version_is_tls13() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let value = ConfigManager::build_tls_xhttp_inbound(
            "XHTTP-abcd-0",
            443,
            "uuid",
            "mail",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/events/abc123",
            TEST_DECRYPTION,
            &test_padding(),
            None,
        );
        assert_eq!(
            value["streamSettings"]["tlsSettings"]["minVersion"], "1.3",
            "H2 ECH 需要 TLS 1.3"
        );
    }

    #[test]
    fn grey_ech_inbound_sets_ech_server_keys_for_h2_only() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let build = |alpn: XhttpAlpn, keys: Option<&str>| {
            ConfigManager::build_tls_xhttp_inbound_with_alpn(
                "XHTTP-abcd-0",
                443,
                "uuid",
                "mail",
                "example.com",
                &certs,
                IpVersion::IPv4,
                "/events/abc123",
                alpn,
                TEST_DECRYPTION,
                &test_padding(),
                keys,
            )
        };
        let h2 = build(XhttpAlpn::H2, Some("server-keys-b64"));
        assert_eq!(
            h2["streamSettings"]["tlsSettings"]["echServerKeys"],
            "server-keys-b64"
        );
        let h2_no = build(XhttpAlpn::H2, None);
        assert!(
            h2_no["streamSettings"]["tlsSettings"]
                .get("echServerKeys")
                .is_none()
        );
        let h3 = build(XhttpAlpn::H3, Some("server-keys-b64"));
        assert!(
            h3["streamSettings"]["tlsSettings"]
                .get("echServerKeys")
                .is_none(),
            "H3 不支持 ECH"
        );
    }

    #[test]
    fn tls_xhttp_h2_link_carries_encoded_ech_config() {
        let ech = "AEX+DQBB/Ech=Config==";
        let build_link = |alpn: XhttpAlpn, ech_config: Option<&str>| {
            ConfigManager::generate_client_link_tls_with_alpn(
                "uuid",
                "example.com",
                443,
                "mail",
                "/events/abc123",
                alpn,
                TEST_ENCRYPTION,
                &test_padding(),
                ech_config,
            )
        };
        let link = build_link(XhttpAlpn::H2, Some(ech));
        let query = link.split('?').nth(1).unwrap().split('#').next().unwrap();
        let encoded = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("ech="))
            .expect("H2 链接应带 ech 参数");
        assert!(
            encoded
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '%'),
            "ech 参数必须 URL 编码: {encoded}"
        );
        assert_eq!(
            percent_decode_str(encoded).decode_utf8().unwrap(),
            ech,
            "ech 解码后应等于 ECHConfigList"
        );
        let query_has_ech = |link: &str| {
            link.split('?')
                .nth(1)
                .and_then(|q| q.split('#').next())
                .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("ech=")))
        };
        let link_none = build_link(XhttpAlpn::H2, None);
        assert!(
            !query_has_ech(&link_none),
            "无 ech 配置不应带 ech 查询参数: {link_none}"
        );
        let link_h3 = build_link(XhttpAlpn::H3, Some(ech));
        assert!(
            !query_has_ech(&link_h3),
            "H3 不应带 ech 查询参数: {link_h3}"
        );
    }

    #[test]
    fn tls_xhttp_h2_link_places_ech_after_extra_and_before_email() {
        let ech = "AEX+DQBB/Ech=Config==";
        let link = ConfigManager::generate_client_link_tls_with_alpn(
            "uuid",
            "example.com",
            443,
            "mail",
            "/events/abc123",
            XhttpAlpn::H2,
            TEST_ENCRYPTION,
            &test_padding(),
            Some(ech),
        );
        let extra_at = link.find("&extra=").expect("链接应含 extra 参数");
        let ech_at = link.find("&ech=").expect("链接应含 ech 参数");
        let email_at = link.find('#').expect("链接应含 #email");
        assert!(
            extra_at < ech_at && ech_at < email_at,
            "ech 必须位于 extra 之后、#email 之前: {link}"
        );
    }

    #[test]
    fn tls_xhttp_h2_link_encodes_orange_ech_dns_url() {
        let link = ConfigManager::generate_client_link_tls_with_alpn(
            "uuid",
            "example.com",
            443,
            "mail",
            "/events/abc123",
            XhttpAlpn::H2,
            TEST_ENCRYPTION,
            &test_padding(),
            Some(XHTTP_ORANGE_ECH_DNS_URL),
        );
        let query = link.split('?').nth(1).unwrap().split('#').next().unwrap();
        let encoded = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("ech="))
            .expect("H2 链接应带 ech 参数");
        assert_eq!(
            percent_decode_str(encoded).decode_utf8().unwrap(),
            "cloudflare-ech.com+https://dns.alidns.com/dns-query",
            "橙云 ECH 应使用 cloudflare-ech.com + AliDNS DoH，且可百分号解码回原值"
        );
    }

    #[test]
    fn tls_xhttp_node_with_ech_wires_both_sides() {
        let certs = CertPaths {
            fullchain: "/root/cert/example.com/fullchain.pem".into(),
            privkey: "/root/cert/example.com/privkey.pem".into(),
        };
        let (config, link) = ConfigManager::build_tls_xhttp_node_with_alpn(
            0,
            443,
            "12345678-abcd-4abc-8def-1234567890ab",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/events/abc123",
            XhttpAlpn::H2,
            TEST_DECRYPTION,
            TEST_ENCRYPTION,
            Some("server-keys-b64"),
            Some("config-list-b64"),
        );
        assert_eq!(
            config["streamSettings"]["tlsSettings"]["echServerKeys"],
            "server-keys-b64"
        );
        assert!(
            link.contains("&ech=config%2Dlist%2Db64"),
            "链接应带编码后的 config list: {link}"
        );
    }

    #[test]
    fn test_kcp_mask_brief_all_variants() {
        let variants = KcpMask::all_variants();
        assert_eq!(variants.len(), 13);
        for m in &variants {
            let brief = m.brief();
            assert!(!brief.is_empty(), "brief should not be empty for {:?}", m);
        }
    }

    #[test]
    fn test_kcp_mask_category_code_all_variants() {
        for m in KcpMask::all_variants() {
            let code = m.category_code();
            assert!(
                code == "enc" || code == "obf" || code == "dis" || code == "ext",
                "category_code should be enc/obf/dis/ext for {:?}, got {}",
                m,
                code
            );
        }
    }

    #[tokio::test]
    async fn test_ensure_base_config_structure() {
        let default_rules: Vec<Value> = ROUTING_RULES
            .iter()
            .filter(|r| r.default_enabled)
            .map(RoutingManager::rule_def_to_json)
            .collect();

        let base_config = serde_json::json!({
            "log": {"loglevel": "warning"},
            "dns": {
                "servers": ["https+local://1.1.1.1/dns-query", "https+local://8.8.8.8/dns-query"],
                "tag": "dns"
            },
            "routing": {
                "domainStrategy": "IPIfNonMatch",
                "rules": default_rules
            },
            "outbounds": [
                {"protocol": "freedom", "settings": {}, "tag": "direct"},
                {"protocol": "freedom", "settings": {"firewall": [{"action": "block"}]}, "tag": "blocked"}
            ]
        });

        assert!(base_config.get("log").is_some());
        assert!(base_config.get("dns").is_some());
        assert!(base_config.get("routing").is_some());
        assert!(base_config.get("outbounds").is_some());
        let rules = base_config["routing"]["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 5);
        let tags: Vec<&str> = rules.iter().filter_map(|r| r["ruleTag"].as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "connectivity_check",
                "essential_direct",
                "private_ip",
                "cn_ip",
                "cn_domain"
            ]
        );
    }

    #[test]
    fn test_patch_base_outbounds_adds_use_ipv4_when_no_ipv6() {
        let mut config = serde_json::json!({
            "outbounds": [
                {"protocol": "freedom", "settings": {}, "tag": "direct"},
                {"protocol": "freedom", "settings": {"firewall": [{"action": "block"}]}, "tag": "blocked"}
            ]
        });

        let modified = ConfigManager::patch_base_outbounds(&mut config, false);
        assert!(modified);
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"],
            "UseIPv4"
        );
        assert!(
            config["outbounds"][0]["settings"]
                .get("domainStrategy")
                .is_none()
        );
    }

    #[test]
    fn test_patch_base_outbounds_migrates_legacy_domainstrategy() {
        let mut config = serde_json::json!({
            "outbounds": [
                {"protocol": "freedom", "settings": {"domainStrategy": "UseIPv4"}, "tag": "direct"},
                {"protocol": "freedom", "settings": {"firewall": [{"action": "block"}]}, "tag": "blocked"}
            ]
        });

        let modified = ConfigManager::patch_base_outbounds(&mut config, true);
        assert!(modified);
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"],
            "UseIPv4"
        );
        assert!(
            config["outbounds"][0]["settings"]
                .get("domainStrategy")
                .is_none()
        );
    }

    #[test]
    fn test_patch_base_outbounds_idempotent_when_already_use_ipv4() {
        let mut config = serde_json::json!({
            "outbounds": [
                {
                    "protocol": "freedom",
                    "settings": {},
                    "streamSettings": {"sockopt": {"domainStrategy": "UseIPv4"}},
                    "tag": "direct"
                },
                {"protocol": "freedom", "settings": {"firewall": [{"action": "block"}]}, "tag": "blocked"}
            ]
        });

        let modified = ConfigManager::patch_base_outbounds(&mut config, false);
        assert!(!modified);
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"],
            "UseIPv4"
        );
    }

    #[test]
    fn test_patch_base_outbounds_migrates_blackhole_to_firewall() {
        let mut config = serde_json::json!({
            "outbounds": [
                {"protocol": "freedom", "settings": {}, "tag": "direct"},
                {"protocol": "blackhole", "settings": {}, "tag": "blocked"}
            ]
        });

        let modified = ConfigManager::patch_base_outbounds(&mut config, true);
        assert!(modified);
        assert_eq!(config["outbounds"][1]["protocol"], "freedom");
        assert_eq!(
            config["outbounds"][1]["settings"]["firewall"],
            serde_json::json!([{"action": "block"}])
        );
        assert_eq!(config["outbounds"][1]["tag"], "blocked");

        assert!(!ConfigManager::patch_base_outbounds(&mut config, true));
    }

    #[test]
    fn test_patch_base_outbounds_leaves_alone_when_has_ipv6() {
        let mut config = serde_json::json!({
            "outbounds": [
                {"protocol": "freedom", "settings": {}, "tag": "direct"},
                {"protocol": "freedom", "settings": {"firewall": [{"action": "block"}]}, "tag": "blocked"}
            ]
        });

        let modified = ConfigManager::patch_base_outbounds(&mut config, true);
        assert!(!modified);
        assert!(
            config["outbounds"][0]["settings"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        assert!(config["outbounds"][0].get("streamSettings").is_none());
    }

    // ---- REALITY fallback 限速（spec: docs/specs/SPEC-reality-fallback-limits.md）----

    // 区间在此独立硬编码（不引用生产常量）：常量被改错时测试必须失败。
    const UP_AFTER: u64 = 0;
    const UP_RATE: (u64, u64) = (48 * 1024, 96 * 1024);
    const UP_BURST: u64 = 0;
    const DOWN_AFTER: (u64, u64) = (5 * 1024 * 1024, 10 * 1024 * 1024);
    const DOWN_RATE: (u64, u64) = (192 * 1024, 384 * 1024);
    const DOWN_BURST: (u64, u64) = (1024 * 1024, 3 * 1024 * 1024);

    fn limit_tuple(v: &Value) -> (u64, u64, u64) {
        (
            v["afterBytes"].as_u64().expect("afterBytes"),
            v["bytesPerSec"].as_u64().expect("bytesPerSec"),
            v["burstBytesPerSec"].as_u64().expect("burstBytesPerSec"),
        )
    }

    /// 断言一组 REALITY 限速落在允许区间内，返回 `(upload, download)`。
    fn assert_limits_in_range(rs: &Value) -> ((u64, u64, u64), (u64, u64, u64)) {
        let up = limit_tuple(&rs["limitFallbackUpload"]);
        let down = limit_tuple(&rs["limitFallbackDownload"]);
        assert_eq!(up.0, UP_AFTER, "upload afterBytes 必须为 0");
        assert_eq!(up.2, UP_BURST, "upload 不允许突发");
        assert!(
            (UP_RATE.0..=UP_RATE.1).contains(&up.1),
            "upload rate {up:?} 超出 {UP_RATE:?}"
        );
        assert!(
            (DOWN_AFTER.0..=DOWN_AFTER.1).contains(&down.0),
            "download afterBytes {down:?} 超出 {DOWN_AFTER:?}"
        );
        assert!(
            (DOWN_RATE.0..=DOWN_RATE.1).contains(&down.1),
            "download rate {down:?} 超出 {DOWN_RATE:?}"
        );
        assert!(
            (DOWN_BURST.0..=DOWN_BURST.1).contains(&down.2),
            "download burst {down:?} 超出 {DOWN_BURST:?}"
        );
        (up, down)
    }

    fn reality_inbound(security: &str) -> Value {
        json!({
            "listen": "0.0.0.0",
            "port": 12345,
            "protocol": "vless",
            "tag": "t",
            "settings": {"clients": [{"id": "u"}]},
            "streamSettings": {
                "network": "tcp",
                "security": security,
                "realitySettings": {
                    "target": "example.com:443",
                    "serverNames": ["example.com"],
                    "shortIds": [""]
                }
            }
        })
    }

    fn build_vision_inbound() -> Value {
        ConfigManager::build_reality_vless_inbound(
            "tag-vision",
            443,
            "uuid",
            "e@x",
            "example.com",
            "pub",
            "priv",
            "sid",
            IpVersion::IPv4,
            Proto::Vision,
            None,
            false,
        )
    }

    #[test]
    fn reality_fallback_generator_emits_limits() {
        let inbound = build_vision_inbound();
        let rs = &inbound["streamSettings"]["realitySettings"];
        assert_limits_in_range(rs);
    }

    /// 参数必须随机化：全网 200 个入站用同一组常量本身就是可识别特征。
    #[test]
    fn reality_fallback_generator_params_vary() {
        let mut rates = std::collections::HashSet::new();
        let mut afters = std::collections::HashSet::new();
        for _ in 0..8 {
            let inbound = build_vision_inbound();
            let (_, down) = assert_limits_in_range(&inbound["streamSettings"]["realitySettings"]);
            rates.insert(down.1);
            afters.insert(down.0);
        }
        assert!(rates.len() > 1, "download rate 必须随机化");
        assert!(afters.len() > 1, "afterBytes 必须随机化");
    }

    #[test]
    fn reality_fallback_xhttp_path_emits_limits() {
        let inbound = ConfigManager::build_reality_vless_inbound(
            "tag-xhttp",
            8443,
            "uuid",
            "e@x",
            "example.com",
            "pub",
            "priv",
            "sid",
            IpVersion::IPv6,
            Proto::XHTTP,
            Some("/p"),
            false,
        );
        let rs = &inbound["streamSettings"]["realitySettings"];
        assert_limits_in_range(rs);
    }

    #[test]
    fn reality_fallback_patch_is_idempotent() {
        let mut config = json!({"inbounds": [reality_inbound("reality")]});
        assert!(
            ConfigManager::patch_reality_fallback_limits(&mut config) > 0,
            "首次必须补齐"
        );
        let once = config.to_string();
        assert_eq!(
            ConfigManager::patch_reality_fallback_limits(&mut config),
            0,
            "二次必须无改动"
        );
        assert_eq!(config.to_string(), once, "二次序列化必须逐字节相同");
    }

    #[test]
    fn reality_fallback_patch_respects_manual_values() {
        // 旧默认值会被迁移成随机值；手工值（含 bytesPerSec=0）一律不碰。
        let mut config = json!({
            "inbounds": [{
                "streamSettings": {"security": "reality", "realitySettings": {
                    "limitFallbackUpload": {"afterBytes": 1, "bytesPerSec": 2, "burstBytesPerSec": 3},
                    "limitFallbackDownload": {"bytesPerSec": 0}
                }}
            }]
        });
        assert_eq!(ConfigManager::patch_reality_fallback_limits(&mut config), 0);
        assert_eq!(
            limit_tuple(
                &config["inbounds"][0]["streamSettings"]["realitySettings"]["limitFallbackUpload"]
            ),
            (1, 2, 3)
        );
        assert_eq!(
            config["inbounds"][0]["streamSettings"]["realitySettings"]["limitFallbackDownload"],
            json!({"bytesPerSec": 0})
        );

        // 只缺 upload 时，仅补 upload。
        let mut half = json!({
            "inbounds": [{
                "streamSettings": {"security": "reality", "realitySettings": {
                    "limitFallbackDownload": {"bytesPerSec": 7}
                }}
            }]
        });
        assert!(ConfigManager::patch_reality_fallback_limits(&mut half) > 0);
        let rs = &half["inbounds"][0]["streamSettings"]["realitySettings"];
        let up = limit_tuple(&rs["limitFallbackUpload"]);
        assert_eq!(up.0, UP_AFTER);
        assert_eq!(up.2, UP_BURST);
        assert!((UP_RATE.0..=UP_RATE.1).contains(&up.1));
        assert_eq!(rs["limitFallbackDownload"]["bytesPerSec"], 7);
    }

    #[test]
    fn reality_fallback_patch_strips_legacy_min_client_ver() {
        let mut config = json!({
            "inbounds": [{
                "streamSettings": {"security": "reality", "realitySettings": {
                    "target": "example.com:443",
                    "minClientVer": "1.0.0"
                }}
            }]
        });
        assert_eq!(ConfigManager::patch_reality_fallback_limits(&mut config), 1);
        let rs = &config["inbounds"][0]["streamSettings"]["realitySettings"];
        assert!(rs.get("minClientVer").is_none(), "旧默认值必须被迁掉");
        assert_eq!(rs["target"], "example.com:443");
        assert_eq!(
            ConfigManager::patch_reality_fallback_limits(&mut config),
            0,
            "迁移后必须幂等"
        );
    }

    #[test]
    fn reality_fallback_patch_preserves_manual_min_client_ver() {
        let mut config = json!({"inbounds": [reality_inbound("reality")]});
        config["inbounds"][0]["streamSettings"]["realitySettings"]["minClientVer"] = json!("1.8.2");
        assert!(ConfigManager::patch_reality_fallback_limits(&mut config) > 0);
        assert_eq!(
            config["inbounds"][0]["streamSettings"]["realitySettings"]["minClientVer"],
            "1.8.2"
        );
    }

    #[test]
    fn reality_fallback_patch_ignores_non_reality() {
        let mut config = json!({"inbounds": [
            {"port": 1, "protocol": "vless", "streamSettings": {
                "network": "tcp", "security": "tls"
            }},
            {"port": 2, "protocol": "vless"},
            {"streamSettings": {"security": "reality"}},
        ]});
        assert_eq!(ConfigManager::patch_reality_fallback_limits(&mut config), 0);
    }

    #[test]
    fn reality_fallback_patch_tolerates_garbage() {
        for mut bad in [
            json!({}),
            json!({"inbounds": "not-an-array"}),
            json!({"inbounds": [1, 2, null]}),
            json!({"inbounds": [{"streamSettings": {"security": "reality", "realitySettings": []}}]}),
        ] {
            assert_eq!(
                ConfigManager::patch_reality_fallback_limits(&mut bad),
                0,
                "畸形输入必须返回 false 且不 panic"
            );
        }
    }

    #[test]
    fn reality_fallback_patch_preserves_other_fields() {
        let mut config = json!({"inbounds": [reality_inbound("reality")]});
        let before_len = config["inbounds"][0]["streamSettings"]["realitySettings"]
            .as_object()
            .unwrap()
            .len();
        assert!(ConfigManager::patch_reality_fallback_limits(&mut config) > 0);
        let rs = config["inbounds"][0]["streamSettings"]["realitySettings"]
            .as_object()
            .unwrap();
        assert_eq!(rs.len(), before_len + 2, "只允许新增两个 key");
        assert_eq!(rs["target"], "example.com:443");
        assert_eq!(rs["serverNames"][0], "example.com");
    }

    fn temp_conf_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aegis-reality-fallback-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[tokio::test]
    async fn reality_fallback_selfheal_patches_files() {
        let dir = temp_conf_dir("patch");
        let target = dir.join("batch_vision_aaaa_inbounds.json");
        let non_target = dir.join("batch_hy2_bbbb_inbounds.json");
        let base = dir.join("00_base.json");

        std::fs::write(
            &target,
            json!({"inbounds": [reality_inbound("reality")]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &non_target,
            json!({"inbounds": [{"port": 1, "protocol": "vless"}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &base,
            json!({"inbounds": [reality_inbound("reality")]}).to_string(),
        )
        .unwrap();

        let (files, inbounds) = ConfigManager::ensure_reality_fallback_limits_in(&dir).await;
        assert_eq!((files, inbounds), (1, 1), "只改一个文件、一个入站");

        let patched: Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        let rs = &patched["inbounds"][0]["streamSettings"]["realitySettings"];
        assert_limits_in_range(rs);

        assert!(
            !std::fs::read_to_string(&non_target)
                .unwrap()
                .contains("limitFallback"),
            "非 REALITY 文件不得被改写"
        );
        assert!(
            !std::fs::read_to_string(&base)
                .unwrap()
                .contains("limitFallback"),
            "00_ 前缀文件不得被改写"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reality_fallback_selfheal_is_idempotent() {
        let dir = temp_conf_dir("idem");
        let target = dir.join("batch_xhttp_cccc_inbounds.json");
        std::fs::write(
            &target,
            json!({"inbounds": [reality_inbound("reality")]}).to_string(),
        )
        .unwrap();

        assert_eq!(
            ConfigManager::ensure_reality_fallback_limits_in(&dir).await,
            (1, 1)
        );
        let once = std::fs::read_to_string(&target).unwrap();

        assert_eq!(
            ConfigManager::ensure_reality_fallback_limits_in(&dir).await,
            (0, 0),
            "二次运行必须无改动"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), once);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reality_fallback_selfheal_skips_garbage() {
        let dir = temp_conf_dir("garbage");
        let bad = dir.join("batch_bad_dddd_inbounds.json");
        std::fs::write(&bad, "{not json").unwrap();

        assert_eq!(
            ConfigManager::ensure_reality_fallback_limits_in(&dir).await,
            (0, 0)
        );
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "{not json");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reality_fallback_selfheal_missing_dir() {
        let dir = std::env::temp_dir().join("aegis-reality-fallback-definitely-missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            ConfigManager::ensure_reality_fallback_limits_in(&dir).await,
            (0, 0)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reality_fallback_selfheal_preserves_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_conf_dir("mode");
        let target = dir.join("batch_mode_eeee_inbounds.json");
        std::fs::write(
            &target,
            json!({"inbounds": [reality_inbound("reality")]}).to_string(),
        )
        .unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();

        assert_eq!(
            ConfigManager::ensure_reality_fallback_limits_in(&dir).await,
            (1, 1)
        );

        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "rename 后必须保留原权限（配置含 privateKey，不能被放宽）"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reality_fallback_restart_decision() {
        // 核心没在跑 → 永远不重启。
        assert!(!ConfigManager::needs_core_restart(
            0,
            false,
            Some(1),
            Some(2)
        ));
        assert!(!ConfigManager::needs_core_restart(
            1,
            false,
            Some(1),
            Some(2)
        ));
        // 本次补过 → 重启。
        assert!(ConfigManager::needs_core_restart(1, true, Some(1), Some(1)));
        // 没补，但磁盘比进程新 → 重启（存量“补过但没重启”的兜底）。
        assert!(ConfigManager::needs_core_restart(0, true, Some(1), Some(2)));
        // 没补，磁盘比进程旧 → 不重启。
        assert!(!ConfigManager::needs_core_restart(
            0,
            true,
            Some(2),
            Some(1)
        ));
        // 时间读不到 → 不冒险。
        assert!(!ConfigManager::needs_core_restart(0, true, None, Some(2)));
        assert!(!ConfigManager::needs_core_restart(0, true, Some(1), None));
    }

    #[test]
    fn ensure_base_config_respects_restart_flag() {
        assert!(!ConfigManager::should_restart_for_config(
            false,
            1,
            true,
            Some(1),
            Some(1)
        ));
        assert!(!ConfigManager::should_restart_for_config(
            false,
            0,
            true,
            Some(1),
            Some(2)
        ));
        assert!(ConfigManager::should_restart_for_config(
            true,
            0,
            true,
            Some(1),
            Some(2)
        ));
    }

    #[test]
    fn test_proto_hysteria2_variant_exists_and_is_copy() {
        let p = Proto::Hysteria2;
        let q = p; // Copy, not move
        assert_eq!(p, q);
    }

    #[test]
    fn generate_secure_batch_filename_carries_batch_timestamp() {
        use crate::core::xray::Proto;
        // generate_secure_batch_filename shells out to wwps-core for the uuid;
        // batch_filename is the pure core it delegates to.
        let name = ConfigManager::batch_filename(Proto::Vision, 1_758_970_000, "a1b2c3d4");
        assert_eq!(name, "batch_reality_1758970000_a1b2c3d4_inbounds.json");
        // Unix seconds are fixed-width, so lexicographic order is time order.
        assert!(ConfigManager::batch_filename(Proto::Vision, 1_758_970_001, "a1b2c3d4") > name);
    }

    #[tokio::test]
    async fn list_inbound_files_by_proto_matches_timestamped_and_legacy_names() {
        use crate::core::xray::Proto;
        let dir = tempfile::tempdir().unwrap();
        let new_name = ConfigManager::batch_filename(Proto::Vision, 1_758_970_000, "a1b2c3d4");
        let legacy_name = "batch_reality_a1b2_inbounds.json";
        for name in [
            new_name.as_str(),
            legacy_name,
            "batch_xhttp_1758970000_ff_inbounds.json",
        ] {
            fs::write(dir.path().join(name), "{}").await.unwrap();
        }
        // `00_` base config must never be listed, whatever its prefix.
        fs::write(dir.path().join("00_base.json"), "{}")
            .await
            .unwrap();

        let files = ConfigManager::list_inbound_files_by_proto_in(dir.path(), Proto::Vision).await;
        let mut names: Vec<&str> = files
            .iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .collect();
        names.sort_unstable();

        assert_eq!(
            names,
            vec![new_name.as_str(), legacy_name],
            "时间戳文件名与旧文件名都必须命中，且不混入其他 proto"
        );
    }

    #[test]
    fn test_hysteria2_filename_prefix_is_distinct_from_singbox() {
        use crate::core::xray::Proto;
        // sing-box writes `batch_hy2_*` (see singbox::config::save_standalone_config).
        // Xray must not share a prefix with it, or each core lists the other's files.
        let hy2 = ConfigManager::batch_file_prefix(Proto::Hysteria2);
        assert_eq!(hy2, "batch_xray_hysteria2");
        assert!(!hy2.starts_with("batch_hy2"));
        // The assert_eq! above is the collision guard: it pins the exact
        // prefix, so any reused or misspelled prefix fails here.
        // Distinct from every sibling, and none is a prefix of another
        // (list_inbound_files_by_proto filters with starts_with).
        let all = [
            ConfigManager::batch_file_prefix(Proto::Vision),
            ConfigManager::batch_file_prefix(Proto::XHTTP),
            ConfigManager::batch_file_prefix(Proto::Kcp),
            hy2,
        ];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                if i != j {
                    assert!(
                        !a.starts_with(b),
                        "prefix {a:?} must not start with sibling prefix {b:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn xhttp_padding_random_values_are_valid_and_vary() {
        use std::collections::HashSet;
        let mut headers = HashSet::new();
        let mut keys = HashSet::new();
        for _ in 0..32 {
            let p = super::XhttpPadding::random();
            assert!(p.header.starts_with("X-"), "header: {}", p.header);
            assert!(p.header.len() <= 64);
            assert!(
                p.header
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            );
            let suffix = p.header.rsplit('-').next().unwrap();
            assert_eq!(suffix.len(), 4, "missing 4-char suffix: {}", p.header);
            assert!(
                suffix
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "suffix must be lowercase alnum: {}",
                p.header
            );
            assert!(p.key.starts_with('_'), "key: {}", p.key);
            assert!(p.key.len() <= 32);
            assert!(
                p.key
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            );
            headers.insert(p.header);
            keys.insert(p.key);
        }
        assert!(headers.len() > 1, "header should be randomized");
        assert!(keys.len() > 1, "key should be randomized");
    }

    #[test]
    fn xhttp_padding_to_json_contains_expected_fields() {
        let p = super::XhttpPadding {
            header: "X-Test-Header".into(),
            key: "_test".into(),
        };
        assert_eq!(
            p.to_json(),
            json!({
                "xPaddingObfsMode": true,
                "xPaddingMethod": "tokenish",
                "xPaddingPlacement": "header",
                "xPaddingHeader": "X-Test-Header",
                "xPaddingKey": "_test",
            })
        );
    }
}

#[cfg(test)]
mod port_collection_tests {
    use std::collections::HashSet;

    #[test]
    fn test_xray_port_extraction_from_json() {
        let json = serde_json::json!({
            "inbounds": [
                {"tag": "v1", "port": 10001, "protocol": "vless"},
                {"tag": "v2", "port": 10002, "protocol": "vless"},
            ]
        });
        let parsed: serde_json::Value = serde_json::from_str(&json.to_string()).unwrap();
        let mut ports = HashSet::new();
        if let Some(inbounds) = parsed.get("inbounds").and_then(|v| v.as_array()) {
            for inbound in inbounds {
                if let Some(port) = inbound.get("port").and_then(|v| v.as_u64()) {
                    ports.insert(port as u16);
                }
            }
        }
        assert!(ports.contains(&10001));
        assert!(ports.contains(&10002));
        assert_eq!(ports.len(), 2);
    }

    #[test]
    fn test_xray_base_config_excluded() {
        let name = "00_base_inbounds.json";
        assert!(name.starts_with("00_"));
        let name2 = "batch_reality_vision_123.json";
        assert!(!name2.starts_with("00_"));
    }
}
