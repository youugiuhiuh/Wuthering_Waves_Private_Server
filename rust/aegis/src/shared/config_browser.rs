//! Pure helpers for the config delete browser: grouping, ordering, paging and labels.
//!
//! Nothing here touches the disk; callers pass filenames and already-parsed JSON.

use chrono::{DateTime, Local};

/// Grouping identity, taken from the filename prefix; unknown prefixes fall into `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigGroup {
    Reality,
    Xhttp,
    Kcp,
    XrayHysteria2,
    Xdrive,
    Hy2,
    Tuic,
    Other,
}

pub struct Entry {
    pub name: String,
    pub group: ConfigGroup,
    pub ts: Option<i64>,
    pub label: String,
}

impl ConfigGroup {
    /// Fixed display order of the group screen.
    pub const ORDER: [ConfigGroup; 8] = [
        ConfigGroup::Reality,
        ConfigGroup::Xhttp,
        ConfigGroup::Kcp,
        ConfigGroup::XrayHysteria2,
        ConfigGroup::Xdrive,
        ConfigGroup::Hy2,
        ConfigGroup::Tuic,
        ConfigGroup::Other,
    ];

    /// Filename prefix of the batch family, `None` for files outside every family.
    fn batch_prefix(self) -> Option<&'static str> {
        match self {
            ConfigGroup::Reality => Some("batch_reality"),
            ConfigGroup::Xhttp => Some("batch_xhttp"),
            ConfigGroup::Kcp => Some("batch_kcp"),
            ConfigGroup::XrayHysteria2 => Some("batch_xray_hysteria2"),
            ConfigGroup::Xdrive => Some("batch_xdrive"),
            ConfigGroup::Hy2 => Some("batch_hy2"),
            ConfigGroup::Tuic => Some("batch_tuic"),
            ConfigGroup::Other => None,
        }
    }

    /// Stable id carried in callback data, so a click round-trips without positional state.
    pub fn key(self) -> &'static str {
        match self {
            ConfigGroup::Reality => "reality",
            ConfigGroup::Xhttp => "xhttp",
            ConfigGroup::Kcp => "kcp",
            ConfigGroup::XrayHysteria2 => "xray_hysteria2",
            ConfigGroup::Xdrive => "xdrive",
            ConfigGroup::Hy2 => "hy2",
            ConfigGroup::Tuic => "tuic",
            ConfigGroup::Other => "other",
        }
    }

    /// Inverse of [`ConfigGroup::key`]; an unknown key means a stale callback, not a group.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ORDER.into_iter().find(|group| group.key() == key)
    }

    /// Protocol name shown in a label, `None` when the group says nothing about the protocol.
    fn proto_name(self) -> Option<&'static str> {
        match self {
            ConfigGroup::Reality => Some("VLESS-Reality"),
            ConfigGroup::Xhttp => Some("VLESS-XHTTP"),
            ConfigGroup::Kcp => Some("VLESS-KCP"),
            ConfigGroup::XrayHysteria2 | ConfigGroup::Hy2 => Some("Hysteria2"),
            ConfigGroup::Xdrive => Some("XDrive"),
            ConfigGroup::Tuic => Some("TUIC"),
            ConfigGroup::Other => None,
        }
    }
}

pub fn parse_entry(name: &str) -> (ConfigGroup, Option<i64>) {
    for group in ConfigGroup::ORDER {
        let Some(prefix) = group.batch_prefix() else {
            continue;
        };
        if let Some(rest) = name.strip_prefix(prefix) {
            return (group, timestamp_of(rest));
        }
    }
    (ConfigGroup::Other, None)
}

/// Reads the batch timestamp that directly follows the prefix.
///
/// Only a 10-digit token counts: an 8-char UUID prefix can be all digits and must not
/// be mistaken for a timestamp.
fn timestamp_of(rest: &str) -> Option<i64> {
    let token = rest.strip_prefix('_')?.split('_').next()?;
    if token.len() != 10 || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.name.cmp(&b.name)));
}

pub fn group_entries(entries: Vec<Entry>) -> Vec<(ConfigGroup, Vec<Entry>)> {
    let mut rest = entries;
    let mut grouped = Vec::new();
    for group in ConfigGroup::ORDER {
        let (mut bucket, others): (Vec<Entry>, Vec<Entry>) =
            rest.into_iter().partition(|e| e.group == group);
        if bucket.is_empty() {
            rest = others;
            continue;
        }
        sort_entries(&mut bucket);
        grouped.push((group, bucket));
        rest = others;
    }
    grouped
}

pub const PAGE_SIZE: usize = 8;

pub struct Page<'a> {
    pub items: &'a [Entry],
    pub page: usize,
    pub total_pages: usize,
}

pub fn paginate(entries: &[Entry], page: usize) -> Page<'_> {
    // An empty list still reports one page so titles never read "第 1/0 页".
    let total_pages = entries.len().div_ceil(PAGE_SIZE).max(1);
    let page = page.clamp(1, total_pages);
    let start = (page - 1) * PAGE_SIZE;
    let end = (start + PAGE_SIZE).min(entries.len());
    Page {
        items: &entries[start..end],
        page,
        total_pages,
    }
}

/// Longest label kept before the date prefix, to stay inside display limits.
const LABEL_MAX_CHARS: usize = 56;

pub fn label_from_config(name: &str, config: &serde_json::Value, is_singbox: bool) -> String {
    let (group, _) = parse_entry(name);
    // A file outside every batch family has no protocol to show; the name is all we know.
    let Some(proto) = group.proto_name() else {
        return clamp_label(name);
    };
    let inbound = &config["inbounds"][0];
    let port = if is_singbox {
        json_port(&inbound["listen_port"])
    } else {
        json_port(&inbound["port"])
    };
    let Some(port) = port else {
        return clamp_label(&format!("{proto} · {name}"));
    };
    match sni_of(group, inbound, is_singbox) {
        Some(sni) => clamp_label(&format!(":{port} {proto} · {sni}")),
        None => clamp_label(&format!(":{port} {proto}")),
    }
}

fn json_port(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn sni_of(group: ConfigGroup, inbound: &serde_json::Value, is_singbox: bool) -> Option<String> {
    let raw = if is_singbox {
        inbound["tls"]["server_name"].as_str()
    } else {
        match group {
            ConfigGroup::Reality => {
                inbound["streamSettings"]["realitySettings"]["serverNames"][0].as_str()
            }
            ConfigGroup::Xhttp => inbound["streamSettings"]["tlsSettings"]["serverName"]
                .as_str()
                .or_else(|| inbound["streamSettings"]["xhttpSettings"]["path"].as_str()),
            ConfigGroup::Kcp => inbound["streamSettings"]["kcpSettings"]["seed"].as_str(),
            _ => None,
        }
    };
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clamp_label(label: &str) -> String {
    label.chars().take(LABEL_MAX_CHARS).collect()
}

pub fn format_ts(ts: Option<i64>) -> String {
    ts.and_then(|t| DateTime::from_timestamp(t, 0))
        .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 54 字节 = 前缀 21 + ts 10 + '_' 1 + uuid_short 8 + "_inbounds.json" 14（Spec §5.3）
    const WORST_NAME: &str = "batch_xray_hysteria2_1758970000_a1b2c3d4_inbounds.json";

    fn entry(name: &str, ts: Option<i64>) -> Entry {
        Entry {
            name: name.to_string(),
            group: parse_entry(name).0,
            ts,
            label: String::new(),
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    // T1
    #[test]
    fn t1_group_key_round_trips_and_fits_callback_budget() {
        for group in ConfigGroup::ORDER {
            let key = group.key();
            assert_eq!(ConfigGroup::from_key(key), Some(group), "{key} 往返失败");
            // 最长的组 key 配上删除前缀也必须留在 64 字节内（Spec §5.3）
            assert!(format!("xd:{key}").len() <= 64);
            assert!(format!("xn:{key}:500").len() <= 64);
        }
        assert_eq!(ConfigGroup::from_key("nope"), None);
    }

    #[test]
    fn t1_callback_budget_fits_telegram_limit() {
        assert_eq!(WORST_NAME.len(), 54, "最坏文件名长度是预算表的基准");
        for prefix in ["xf:", "xc:", "sf:", "sc:"] {
            let callback = format!("{prefix}{WORST_NAME}");
            assert!(
                callback.len() <= 64,
                "{callback} 共 {} 字节，超过 Telegram 64 字节上限",
                callback.len()
            );
        }
    }

    // T2
    #[test]
    fn t2_parse_entry_reads_group_and_timestamp() {
        assert_eq!(
            parse_entry("batch_reality_1758970000_a1b2_inbounds.json"),
            (ConfigGroup::Reality, Some(1758970000))
        );
        assert_eq!(
            parse_entry("batch_xhttp_1758970001_deadbeef_inbounds.json"),
            (ConfigGroup::Xhttp, Some(1758970001))
        );
        assert_eq!(
            parse_entry("batch_kcp_1758970002_c0ffee_inbounds.json"),
            (ConfigGroup::Kcp, Some(1758970002))
        );
        assert_eq!(
            parse_entry(WORST_NAME),
            (ConfigGroup::XrayHysteria2, Some(1758970000))
        );
        assert_eq!(
            parse_entry("batch_xdrive_1758970003_abcd1234_inbounds.json"),
            (ConfigGroup::Xdrive, Some(1758970003))
        );
        assert_eq!(
            parse_entry("batch_hy2_1758970004_a1b2c3d4.json"),
            (ConfigGroup::Hy2, Some(1758970004))
        );
        assert_eq!(
            parse_entry("batch_tuic_1758970005_a1b2c3d4.json"),
            (ConfigGroup::Tuic, Some(1758970005))
        );
    }

    // T2
    #[test]
    fn t2_parse_entry_handles_legacy_and_base_names() {
        assert_eq!(
            parse_entry("batch_reality_a1b2_inbounds.json"),
            (ConfigGroup::Reality, None)
        );
        assert_eq!(
            parse_entry("batch_hy2_deadbeef.json"),
            (ConfigGroup::Hy2, None)
        );
        // 8 位全数字的 uuid 前缀不得被当成时间戳
        assert_eq!(
            parse_entry("batch_reality_12345678_inbounds.json"),
            (ConfigGroup::Reality, None)
        );
        assert_eq!(parse_entry("00_base.json"), (ConfigGroup::Other, None));
        assert_eq!(
            parse_entry("01_all_direct.json"),
            (ConfigGroup::Other, None)
        );
        assert_eq!(parse_entry("config.json"), (ConfigGroup::Other, None));
    }

    // T3
    #[test]
    fn t3_sort_entries_orders_by_ts_desc_then_name() {
        let mut entries = vec![
            entry("batch_reality_1700000002_b.json", Some(1700000002)),
            entry("batch_reality_legacy_inbounds.json", None),
            entry("batch_reality_1700000002_a.json", Some(1700000002)),
            entry("batch_reality_1700000001_c.json", Some(1700000001)),
            entry("batch_reality_zzzz_inbounds.json", None),
        ];
        sort_entries(&mut entries);
        assert_eq!(
            names(&entries),
            vec![
                "batch_reality_1700000002_a.json",
                "batch_reality_1700000002_b.json",
                "batch_reality_1700000001_c.json",
                "batch_reality_legacy_inbounds.json",
                "batch_reality_zzzz_inbounds.json",
            ]
        );
    }

    // T4
    #[test]
    fn t4_group_entries_keeps_fixed_group_order() {
        let entries = vec![
            entry("batch_hy2_1700000001_aaaa0000.json", Some(1700000001)),
            entry(
                "batch_kcp_1700000002_aaaa0000_inbounds.json",
                Some(1700000002),
            ),
            entry(
                "batch_reality_1700000003_aaaa0000_inbounds.json",
                Some(1700000003),
            ),
            entry(
                "batch_reality_1700000004_aaaa0000_inbounds.json",
                Some(1700000004),
            ),
            entry("00_base.json", None),
        ];
        let grouped = group_entries(entries);
        let groups: Vec<ConfigGroup> = grouped.iter().map(|(g, _)| *g).collect();
        assert_eq!(
            groups,
            vec![
                ConfigGroup::Reality,
                ConfigGroup::Kcp,
                ConfigGroup::Hy2,
                ConfigGroup::Other
            ],
            "空组不出现，组序按枚举顺序"
        );
        assert_eq!(grouped[0].1.len(), 2);
        assert_eq!(
            names(&grouped[0].1),
            vec![
                "batch_reality_1700000004_aaaa0000_inbounds.json",
                "batch_reality_1700000003_aaaa0000_inbounds.json",
            ],
            "组内按 ts 降序"
        );
        assert_eq!(grouped[3].1[0].name, "00_base.json");
    }

    // T5
    #[test]
    fn t5_paginate_handles_boundaries() {
        let empty: Vec<Entry> = Vec::new();
        let page = paginate(&empty, 1);
        assert_eq!(page.page, 1);
        assert_eq!(page.total_pages, 1);
        assert!(page.items.is_empty());

        let one = vec![entry("batch_reality_1_a_inbounds.json", Some(1))];
        assert_eq!(paginate(&one, 1).total_pages, 1);
        assert_eq!(paginate(&one, 1).items.len(), 1);

        let eight: Vec<Entry> = (0..8)
            .map(|i| {
                entry(
                    &format!("batch_reality_170000000{i}_a_inbounds.json"),
                    Some(170000000),
                )
            })
            .collect();
        assert_eq!(paginate(&eight, 1).total_pages, 1);
        assert_eq!(paginate(&eight, 1).items.len(), 8);

        let nine: Vec<Entry> = (0..9).map(|i| entry(&format!("n{i}.json"), None)).collect();
        assert_eq!(paginate(&nine, 1).total_pages, 2);
        assert_eq!(paginate(&nine, 2).items.len(), 1);

        let many: Vec<Entry> = (0..37)
            .map(|i| entry(&format!("n{i}.json"), None))
            .collect();
        assert_eq!(paginate(&many, 1).total_pages, 5);
        assert_eq!(paginate(&many, 5).items.len(), 5);
        for p in 1..=5 {
            assert!(paginate(&many, p).items.len() <= PAGE_SIZE);
        }
    }

    // T5
    #[test]
    fn t5_paginate_clamps_out_of_range_page() {
        let many: Vec<Entry> = (0..37)
            .map(|i| entry(&format!("n{i}.json"), None))
            .collect();
        let last = paginate(&many, 99);
        assert_eq!(last.page, 5);
        assert_eq!(last.items.len(), 5);
        assert_eq!(paginate(&many, 0).page, 1);
    }

    // T6
    #[test]
    fn t6_label_xray_reality() {
        let cfg = json!({
            "inbounds": [{
                "port": 443,
                "protocol": "vless",
                "streamSettings": {
                    "network": "tcp",
                    "security": "reality",
                    "realitySettings": { "serverNames": ["www.a.com"] }
                }
            }]
        });
        assert_eq!(
            label_from_config("batch_reality_1758970000_a1b2_inbounds.json", &cfg, false),
            ":443 VLESS-Reality · www.a.com"
        );
    }

    // T6
    #[test]
    fn t6_label_xray_xhttp_prefers_tls_server_name_then_path() {
        let with_sni = json!({
            "inbounds": [{
                "port": 8443,
                "streamSettings": {
                    "network": "xhttp",
                    "tlsSettings": { "serverName": "cdn.b.com" },
                    "xhttpSettings": { "path": "/xhttp_client_upload" }
                }
            }]
        });
        assert_eq!(
            label_from_config(
                "batch_xhttp_1758970000_a1b2_inbounds.json",
                &with_sni,
                false
            ),
            ":8443 VLESS-XHTTP · cdn.b.com"
        );

        let without_sni = json!({
            "inbounds": [{
                "port": 8443,
                "streamSettings": {
                    "network": "xhttp",
                    "xhttpSettings": { "path": "/xhttp_client_upload" }
                }
            }]
        });
        assert_eq!(
            label_from_config(
                "batch_xhttp_1758970000_a1b2_inbounds.json",
                &without_sni,
                false
            ),
            ":8443 VLESS-XHTTP · /xhttp_client_upload"
        );
    }

    // T6
    #[test]
    fn t6_label_xray_kcp_omits_missing_seed() {
        let with_seed = json!({
            "inbounds": [{
                "port": 9000,
                "streamSettings": { "network": "kcp", "kcpSettings": { "seed": "s3cr3t" } }
            }]
        });
        assert_eq!(
            label_from_config("batch_kcp_1758970000_a1b2_inbounds.json", &with_seed, false),
            ":9000 VLESS-KCP · s3cr3t"
        );

        let without_seed = json!({ "inbounds": [{ "port": 9000 }] });
        assert_eq!(
            label_from_config(
                "batch_kcp_1758970000_a1b2_inbounds.json",
                &without_seed,
                false
            ),
            ":9000 VLESS-KCP"
        );
    }

    // T6
    #[test]
    fn t6_label_xray_hysteria2_and_xdrive_have_no_sni() {
        let hy2 = json!({ "inbounds": [{ "port": 20001, "protocol": "hysteria" }] });
        assert_eq!(
            label_from_config(WORST_NAME, &hy2, false),
            ":20001 Hysteria2"
        );

        let xdrive = json!({ "inbounds": [{ "port": 30001, "protocol": "vless" }] });
        assert_eq!(
            label_from_config("batch_xdrive_1758970000_a1b2_inbounds.json", &xdrive, false),
            ":30001 XDrive"
        );
    }

    // T6
    #[test]
    fn t6_label_singbox_hy2_and_tuic() {
        let hy2 = json!({
            "inbounds": [{
                "type": "hysteria2",
                "listen_port": 20001,
                "tls": { "server_name": "h.b.com" }
            }]
        });
        assert_eq!(
            label_from_config("batch_hy2_1758970000_a1b2c3d4.json", &hy2, true),
            ":20001 Hysteria2 · h.b.com"
        );

        let tuic = json!({
            "inbounds": [{
                "type": "tuic",
                "listen_port": 30001,
                "tls": { "server_name": "t.b.com" }
            }]
        });
        assert_eq!(
            label_from_config("batch_tuic_1758970000_a1b2c3d4.json", &tuic, true),
            ":30001 TUIC · t.b.com"
        );
    }

    // T6
    #[test]
    fn t6_label_degrades_on_broken_json() {
        let name = "batch_reality_1758970000_a1b2_inbounds.json";
        for cfg in [
            json!({}),
            json!("not an object"),
            json!({ "inbounds": "nope" }),
        ] {
            let label = label_from_config(name, &cfg, false);
            assert!(!label.is_empty(), "坏 JSON 也必须给出可读标签");
            assert!(
                label.starts_with("VLESS-Reality · "),
                "应退化为 {{proto}} · {{name}}，实际 {label}"
            );
            assert!(label.contains("batch_reality_1758970000_a1b2"));
        }
    }

    // T6
    #[test]
    fn t6_label_truncates_to_56_chars() {
        let cfg = json!({
            "inbounds": [{
                "port": 443,
                "streamSettings": { "realitySettings": { "serverNames": ["a".repeat(80)] } }
            }]
        });
        let label = label_from_config("batch_reality_1758970000_a1b2_inbounds.json", &cfg, false);
        assert_eq!(label.chars().count(), 56);
        assert!(label.starts_with(":443 VLESS-Reality · aaaa"));

        let broken = json!({});
        let fallback = label_from_config(WORST_NAME, &broken, false);
        assert_eq!(fallback.chars().count(), 56);
    }

    // T7
    #[test]
    fn t7_format_ts() {
        assert_eq!(format_ts(None), "—");

        let rendered = format_ts(Some(1758970000));
        let chars: Vec<char> = rendered.chars().collect();
        assert_eq!(chars.len(), 11, "形如 MM-DD HH:MM，实际 {rendered}");
        assert_eq!(chars[2], '-');
        assert_eq!(chars[5], ' ');
        assert_eq!(chars[8], ':');
        for i in [0, 1, 3, 4, 6, 7, 9, 10] {
            assert!(chars[i].is_ascii_digit(), "{rendered} 第 {i} 位不是数字");
        }

        assert_eq!(format_ts(Some(i64::MAX)), "—", "超出可表示范围不得 panic");
    }
}
