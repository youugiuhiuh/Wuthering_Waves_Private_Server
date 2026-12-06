use super::firewalld::FirewalldClient;
use super::ufw::UfwClient;
use anyhow::{Context, Result};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

/// 账本路径需要与 `crate::core::paths` 里其它 aegis 状态文件放在一起。
pub const OWNED_RULES_PATH: &str = "/etc/wwps/aegis/firewall_owned.json";

/// 串行化账本的 load-modify-save，避免并发记账互相覆盖。
static OWNED_RULES_LOCK: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

/// 一条由本程序写入防火墙的规则。单端口用 `start == end` 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OwnedRule {
    pub start: u16,
    pub end: u16,
}

/// 读取账本。文件不存在视为空账本；内容损坏返回 `Err`，调用方必须据此放弃清理。
pub fn load_owned_at(path: &Path) -> Result<Vec<OwnedRule>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .with_context(|| format!("解析防火墙账本失败: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("读取防火墙账本失败: {}", path.display())),
    }
}

/// 原子写入账本：同目录临时文件 + `sync_all` + rename。
pub fn save_owned_at(path: &Path, rules: &[OwnedRule]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("创建防火墙账本目录失败: {}", parent.display()))?;

    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("创建防火墙账本临时文件失败: {}", parent.display()))?;
    serde_json::to_writer(&mut tmp, rules).context("序列化防火墙账本失败")?;
    tmp.flush().context("写入防火墙账本失败")?;
    tmp.as_file().sync_all().context("同步防火墙账本失败")?;
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("替换防火墙账本失败: {}", path.display()))?;

    // rename 只保证文件内容落盘；目录项也要 sync 才能抗掉电。
    // 失败仅告警：账本已替换成功，不能因此让主流程失败。
    match std::fs::File::open(parent) {
        Ok(dir) => {
            if let Err(e) = dir.sync_all() {
                log::warn!("同步防火墙账本目录失败: {}: {}", parent.display(), e);
            }
        }
        Err(e) => log::warn!("打开防火墙账本目录失败: {}: {}", parent.display(), e),
    }
    Ok(())
}

/// 记账。重复的 `(start, end)` 只保留一条。
pub async fn record_owned_at(path: &Path, rule: OwnedRule) -> Result<()> {
    let _guard = OWNED_RULES_LOCK.lock().await;
    let mut rules = load_owned_at(path)?;
    if rules.contains(&rule) {
        return Ok(());
    }
    rules.push(rule);
    save_owned_at(path, &rules)
}

/// 销账。
pub async fn forget_owned_at(path: &Path, rule: OwnedRule) -> Result<()> {
    let _guard = OWNED_RULES_LOCK.lock().await;
    let mut rules = load_owned_at(path)?;
    let before = rules.len();
    rules.retain(|r| *r != rule);
    if rules.len() == before {
        return Ok(());
    }
    save_owned_at(path, &rules)
}

/// 返回 `start` 不在 `desired` 中的账本条目。范围条目按 `start` 判定。
pub fn stale_owned(owned: &[OwnedRule], desired: &HashSet<u16>) -> Vec<OwnedRule> {
    owned
        .iter()
        .copied()
        .filter(|rule| !desired.contains(&rule.start))
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum FirewallBackend {
    Firewalld,
    Ufw,
}

pub struct FirewallManager;

/// Expand one `portspec/proto` token into every port it covers.
///
/// Both backends describe ranges with a separator between the bounds, but they
/// disagree on which one: firewalld writes `"10001-10099/udp"` while ufw writes
/// `"20001:20100/udp"`. Parsing only a bare number made `parse::<u16>()` fail on
/// a range, so the entry silently vanished from `list_allowed_ports`.
///
/// That matters beyond bookkeeping: `sync_firewall_with_configs` computes
/// `stale = current - required`, and a range missing from `current` can never be
/// stale. Every hop range ever created therefore accumulated forever.
///
/// Malformed or reversed bounds contribute nothing: the caller is reconciling
/// against live firewall state, and inventing ports would whitelist entries
/// that do not exist.
pub(crate) fn expand_port_entry(entry: &str, ports: &mut HashSet<u16>) {
    // Strip the protocol suffix: `"10300/tcp"` -> `"10300"`.
    let spec = entry.split('/').next().unwrap_or(entry);

    if let Ok(port) = spec.parse::<u16>() {
        ports.insert(port);
        return;
    }

    let Some((start, end)) = spec.split_once(['-', ':']) else {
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

/// Parse a whitespace-separated list of `port` / `start-end` / `start:end`
/// tokens, each optionally suffixed with `/tcp` or `/udp`.
pub fn parse_port_entries(output: &str) -> HashSet<u16> {
    let mut ports = HashSet::new();
    for entry in output.split_whitespace() {
        expand_port_entry(entry, &mut ports);
    }
    ports
}

impl FirewallManager {
    pub async fn detect_backend() -> Option<FirewallBackend> {
        // 1. 状态优先：检查活跃的服务

        // 检查 Firewalld 是否活跃
        if let Ok((status, _, _)) = crate::core::cmd_async::run_cmd_output(
            "systemctl",
            &["is-active", "firewalld"],
            std::time::Duration::from_secs(2),
        )
        .await
            && status.success()
        {
            return Some(FirewallBackend::Firewalld);
        }

        // 检查 UFW 是否活跃
        if let Ok((status, stdout, _)) = crate::core::cmd_async::run_cmd_output(
            "ufw",
            &["status"],
            std::time::Duration::from_secs(2),
        )
        .await
            && status.success()
            && stdout.contains("active")
        {
            return Some(FirewallBackend::Ufw);
        }

        // 2. 启发式回退：基于二进制存在性和操作系统类型

        // 优先检测 UFW (通常在 Debian/Ubuntu 上预装或首选)
        if UfwClient::is_installed().await {
            return Some(FirewallBackend::Ufw);
        }

        // 其次检测 Firewalld
        if tokio::fs::metadata("/usr/sbin/firewalld").await.is_ok() {
            return Some(FirewallBackend::Firewalld);
        }

        None
    }

    pub async fn add_port(port: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => UfwClient::add_port(port, "tcp").await?,
            Some(FirewallBackend::Firewalld) => {
                FirewalldClient::add_port(port, "tcp").await?;
                FirewalldClient::add_port(port, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::record_owned(OwnedRule {
            start: port,
            end: port,
        })
        .await;
        Ok(())
    }

    pub async fn add_udp_port(port: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => UfwClient::add_port(port, "udp").await?,
            Some(FirewallBackend::Firewalld) => FirewalldClient::add_port(port, "udp").await?,
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::record_owned(OwnedRule {
            start: port,
            end: port,
        })
        .await;
        Ok(())
    }

    pub async fn remove_port(port: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => {
                UfwClient::remove_port(port, "tcp").await?;
                UfwClient::remove_port(port, "udp").await?;
            }
            Some(FirewallBackend::Firewalld) => {
                FirewalldClient::remove_port(port, "tcp").await?;
                FirewalldClient::remove_port(port, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::forget_owned(OwnedRule {
            start: port,
            end: port,
        })
        .await;
        Ok(())
    }

    pub async fn list_allowed_ports() -> Result<HashSet<u16>> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => UfwClient::list_allowed_ports().await,
            Some(FirewallBackend::Firewalld) => FirewalldClient::list_allowed_ports().await,
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
    }

    pub async fn harden_with_ports(ports: HashSet<u16>) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => UfwClient::harden_with_ports(ports).await,
            Some(FirewallBackend::Firewalld) => FirewalldClient::harden_with_ports(ports).await,
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
    }

    pub async fn add_port_range(start: u16, end: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => {
                UfwClient::add_port_range(start, end, "udp").await?;
            }
            Some(FirewallBackend::Firewalld) => {
                FirewalldClient::add_port_range(start, end, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::record_owned(OwnedRule { start, end }).await;
        Ok(())
    }

    pub async fn add_port_range_v6(start: u16, end: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => {
                // UFW 自动处理 IPv6，使用相同的方法
                UfwClient::add_port_range_v6(start, end, "udp").await?;
            }
            Some(FirewallBackend::Firewalld) => {
                // Firewalld 端口规则通常同时应用于 IPv4 和 IPv6
                FirewalldClient::add_port_range(start, end, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::record_owned(OwnedRule { start, end }).await;
        Ok(())
    }

    pub async fn remove_port_range(start: u16, end: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => {
                UfwClient::remove_port_range(start, end, "udp").await?;
            }
            Some(FirewallBackend::Firewalld) => {
                FirewalldClient::remove_port_range(start, end, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::forget_owned(OwnedRule { start, end }).await;
        Ok(())
    }

    pub async fn remove_port_range_v6(start: u16, end: u16) -> Result<()> {
        match Self::detect_backend().await {
            Some(FirewallBackend::Ufw) => {
                // UFW 自动处理 IPv6，使用相同的方法
                UfwClient::remove_port_range_v6(start, end, "udp").await?;
            }
            Some(FirewallBackend::Firewalld) => {
                // Firewalld 端口规则通常同时应用于 IPv4 和 IPv6
                FirewalldClient::remove_port_range(start, end, "udp").await?;
            }
            None => anyhow::bail!("未检测到支持的防火墙后端 (ufw 或 firewalld)"),
        }
        Self::forget_owned(OwnedRule { start, end }).await;
        Ok(())
    }

    /// 记账失败不影响防火墙主操作，只留下告警。
    async fn record_owned(rule: OwnedRule) {
        if let Err(e) = record_owned_at(Path::new(OWNED_RULES_PATH), rule).await {
            log::warn!("防火墙账本: 记录 {}-{} 失败: {}", rule.start, rule.end, e);
        }
    }

    async fn forget_owned(rule: OwnedRule) {
        if let Err(e) = forget_owned_at(Path::new(OWNED_RULES_PATH), rule).await {
            log::warn!(
                "防火墙账本: 删除 {}-{} 记录失败: {}",
                rule.start,
                rule.end,
                e
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn rule(start: u16, end: u16) -> OwnedRule {
        OwnedRule { start, end }
    }

    #[test]
    fn test_stale_owned_never_includes_unrecorded_port() {
        let desired = HashSet::new();
        let owned = vec![rule(443, 443)];
        let stale = stale_owned(&owned, &desired);
        assert_eq!(stale, vec![rule(443, 443)]);
        assert!(!stale.iter().any(|r| r.start == 2222 || r.end == 2222));
    }

    #[test]
    fn test_stale_owned_single_port_without_config() {
        let owned = vec![rule(20001, 20001)];
        assert_eq!(
            stale_owned(&owned, &HashSet::new()),
            vec![rule(20001, 20001)]
        );
    }

    #[test]
    fn test_stale_owned_single_port_kept_when_desired() {
        let owned = vec![rule(20001, 20001)];
        let desired = HashSet::from([20001]);
        assert!(stale_owned(&owned, &desired).is_empty());
    }

    #[test]
    fn test_stale_owned_range_kept_when_start_desired() {
        let owned = vec![rule(30000, 30099)];
        let desired = HashSet::from([30000]);
        assert!(stale_owned(&owned, &desired).is_empty());
    }

    #[test]
    fn test_load_owned_at_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing/firewall_owned.json");
        assert!(load_owned_at(&path).unwrap().is_empty());
    }

    #[test]
    fn test_load_owned_at_corrupt_file_is_err() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("firewall_owned.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_owned_at(&path).is_err());
    }

    #[tokio::test]
    async fn test_record_owned_at_dedupes_and_forget_removes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/aegis/firewall_owned.json");

        record_owned_at(&path, rule(20001, 20001)).await.unwrap();
        record_owned_at(&path, rule(20001, 20001)).await.unwrap();
        record_owned_at(&path, rule(30000, 30099)).await.unwrap();
        assert_eq!(
            load_owned_at(&path).unwrap(),
            vec![rule(20001, 20001), rule(30000, 30099)]
        );

        forget_owned_at(&path, rule(20001, 20001)).await.unwrap();
        assert_eq!(load_owned_at(&path).unwrap(), vec![rule(30000, 30099)]);
    }

    #[tokio::test]
    async fn test_concurrent_record_owned_at_keeps_all_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("firewall_owned.json");

        let mut set = tokio::task::JoinSet::new();
        for port in 20000..20016u16 {
            let path = path.clone();
            set.spawn(async move { record_owned_at(&path, rule(port, port)).await });
        }
        while let Some(result) = set.join_next().await {
            result.unwrap().unwrap();
        }

        assert_eq!(load_owned_at(&path).unwrap().len(), 16);
    }

    #[test]
    fn test_firewall_backend_variants() {
        assert_eq!(FirewallBackend::Firewalld, FirewallBackend::Firewalld);
        assert_eq!(FirewallBackend::Ufw, FirewallBackend::Ufw);
    }

    #[test]
    fn test_firewall_backend_not_equal() {
        assert_ne!(FirewallBackend::Firewalld, FirewallBackend::Ufw);
    }

    #[test]
    fn test_firewall_backend_debug() {
        let debug_firewalld = format!("{:?}", FirewallBackend::Firewalld);
        let debug_ufw = format!("{:?}", FirewallBackend::Ufw);
        assert!(debug_firewalld.contains("Firewalld"));
        assert!(debug_ufw.contains("Ufw"));
    }
}
