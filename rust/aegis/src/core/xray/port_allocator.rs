use crate::core::paths::{singbox, xray};
use crate::core::security::firewall_scanner::FirewallScanner;
use anyhow::{Context, Result};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::fs;

pub const PORT_ALLOC_FILE: &str = "/etc/wwps/.port_alloc";
const XRAY_PORT_MIN: u16 = 10000;
const XRAY_PORT_MAX: u16 = 60000;
/// 端口跳跃范围大小：主端口 + 99 个跳跃端口（共 100 个连续端口）。
/// 跳跃客户端从 main+1..main+99 中选择端口，iptables 将流量 REDIRECT 回主端口；
/// 删除配置时必须以相同约定（main+1, main+99）清理，否则端口范围永不释放。
const HOP_SIZE: u16 = 100;

const WWPS_BOX_CONF_DIR: &str = "/etc/wwps/wwps-box/conf";

/// 串行化分配文件的读-改-写，避免并发分配得到同一主端口或互相覆盖。
///
/// 注意：`reclaim_orphaned_xray_ranges*` 内部调用 `release_*_at`，本身不得再持锁，
/// 否则会自锁。
static PORT_ALLOC_LOCK: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

/// Protocol tag for Xray Hysteria2 hop ranges in `.port_alloc`.
///
/// Deliberately distinct from sing-box's `"hysteria2"`: the two cores keep
/// separate ranges and separate quotas, so releasing one must never release
/// the other even if the port numbers coincide.
const XRAY_HY2_PROTOCOL: &str = "xray-hysteria2";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PortAllocData {
    #[serde(default)]
    pub locked_ranges: Vec<LockedRange>,
    #[serde(default)]
    pub initialized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedRange {
    pub start: u16,
    pub end: u16,
    pub protocol: String,
    pub created_at: i64,
}

async fn load_port_alloc() -> Result<PortAllocData> {
    load_port_alloc_at(&PathBuf::from(PORT_ALLOC_FILE)).await
}

async fn load_port_alloc_at(path: &Path) -> Result<PortAllocData> {
    if !path.exists() {
        return Ok(PortAllocData::default());
    }
    let content = fs::read_to_string(path).await?;
    let data: PortAllocData = serde_json::from_str(&content).context("解析端口分配数据失败")?;
    Ok(data)
}

async fn save_port_alloc_at(path: &Path, data: &PortAllocData) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await?;
    }
    let content = serde_json::to_string_pretty(data)?;
    fs::write(path, content).await?;
    Ok(())
}

pub struct PortAllocator;

impl PortAllocator {
    pub async fn check_hysteria2_limit() -> Result<bool> {
        let conf_dir = PathBuf::from(WWPS_BOX_CONF_DIR);
        if !conf_dir.exists() {
            return Ok(true);
        }

        let mut count = 0;
        let mut entries = fs::read_dir(&conf_dir).await?;

        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Some(name) = entry.file_name().to_str()
                && name.ends_with(".json")
            {
                let path = entry.path();
                if let Ok(content) = fs::read_to_string(&path).await
                    && content.contains("hysteria2")
                {
                    count += 1;
                }
            }
        }

        Ok(count < 50)
    }

    async fn scan_all_occupied_ports(path: &Path) -> Result<HashSet<u16>> {
        let mut occupied = HashSet::new();

        occupied.insert(22);
        occupied.insert(80);
        occupied.insert(443);

        if let Ok(ports) = FirewallScanner::scan_dir_for_ports(xray::CONF_DIR).await {
            occupied.extend(ports);
        }

        if let Ok(entries) = fs::read_dir(&singbox::CONF_DIR).await {
            let mut dir = entries;
            while let Ok(Some(entry)) = dir.next_entry().await {
                if let Some(name) = entry.file_name().to_str()
                    && name.ends_with(".json")
                    && !name.starts_with("00_")
                {
                    let path = entry.path();
                    if let Ok(content) = fs::read_to_string(&path).await
                        && let Ok(ports) = Self::extract_ports_from_json(&content)
                    {
                        occupied.extend(ports);
                    }
                }
            }
        }

        if let Ok(data) = load_port_alloc_at(path).await {
            for range in &data.locked_ranges {
                for port in range.start..=range.end {
                    occupied.insert(port);
                }
            }
        }

        Ok(occupied)
    }

    fn find_consecutive_range(occupied: &HashSet<u16>, size: u16) -> Result<u16> {
        for main_port in XRAY_PORT_MIN..=(XRAY_PORT_MAX.saturating_sub(size)) {
            let mut found = true;
            for port in main_port..(main_port + size) {
                if occupied.contains(&port) {
                    found = false;
                    break;
                }
            }
            if found {
                return Ok(main_port);
            }
        }
        anyhow::bail!(
            "在 {} 范围内找不到连续的 {} 个空闲端口",
            XRAY_PORT_MIN,
            size
        )
    }

    fn extract_ports_from_json(content: &str) -> Result<Vec<u16>> {
        let mut ports = Vec::new();

        let re = regex::Regex::new(r#""listen_port"\s*:\s*(\d+)"#).unwrap();
        for cap in re.captures_iter(content) {
            if let Some(m) = cap.get(1)
                && let Ok(p) = m.as_str().parse::<u16>()
            {
                ports.push(p);
            }
        }

        Ok(ports)
    }

    pub async fn get_locked_ranges() -> Vec<(u16, u16)> {
        let data = load_port_alloc().await.unwrap_or_default();
        data.locked_ranges
            .iter()
            .map(|r| (r.start, r.end))
            .collect()
    }

    pub async fn is_port_in_locked_range(port: u16) -> bool {
        let ranges = Self::get_locked_ranges().await;
        ranges
            .iter()
            .any(|(start, end)| port >= *start && port <= *end)
    }

    /// 使用自定义分配文件分配一个 hysteria2 端口跳跃范围（主端口 + 99 个跳跃端口）。
    ///
    /// 默认使用 `/etc/wwps/.port_alloc`；此变体可指定路径，供测试隔离验证。
    ///
    /// 机制：扫描全部已占用端口（xray/singbox 配置 + .port_alloc 锁定范围），
    /// 从最低空闲段（10000）开始寻找连续的 `HOP_SIZE` 个端口，锁定后返回
    /// `(main_port, (main_port+1, main_port+99))`。
    pub async fn allocate_hysteria2() -> Result<(u16, (u16, u16))> {
        Self::allocate_hysteria2_at(&PathBuf::from(PORT_ALLOC_FILE)).await
    }

    /// 同 [`allocate_hysteria2`]，但使用指定的分配文件路径。
    pub async fn allocate_hysteria2_at(path: &Path) -> Result<(u16, (u16, u16))> {
        let _guard = PORT_ALLOC_LOCK.lock().await;
        let occupied = Self::scan_all_occupied_ports(path).await?;
        let main_port = Self::find_consecutive_range(&occupied, HOP_SIZE)?;
        let hop_end = main_port + 99;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut data = load_port_alloc_at(path).await.unwrap_or_default();
        data.locked_ranges.push(LockedRange {
            start: main_port,
            end: hop_end,
            protocol: "hysteria2".to_string(),
            created_at: now,
        });
        save_port_alloc_at(path, &data).await?;

        log::info!(
            "Hysteria2 端口分配: 主端口 {}, 跳跃范围 {}-{}",
            main_port,
            main_port + 1,
            hop_end
        );

        Ok((main_port, (main_port + 1, hop_end)))
    }

    /// 释放指定主端口的 hysteria2 端口跳跃范围（从默认分配文件中移除）。
    ///
    /// **必须与删除路径成对调用**：创建时分配、删除配置时释放。若删除时漏调本函数，
    /// 该范围会永久留在 .port_alloc 中并被分配器视为占用——重建时无法还原端口，
    /// 且范围无限累积。历史遗留：服务器曾残留 11 个此类陈旧范围（见清理记录）。
    pub async fn release_hysteria2_range(main_port: u16) -> Result<()> {
        Self::release_hysteria2_range_at(&PathBuf::from(PORT_ALLOC_FILE), main_port).await
    }

    /// 同 [`release_hysteria2_range`]，但使用指定的分配文件路径。
    pub async fn release_hysteria2_range_at(path: &Path, main_port: u16) -> Result<()> {
        let _guard = PORT_ALLOC_LOCK.lock().await;
        let mut data = load_port_alloc_at(path).await.unwrap_or_default();
        let before = data.locked_ranges.len();
        data.locked_ranges
            .retain(|r| !(r.protocol == "hysteria2" && r.start == main_port));

        if data.locked_ranges.len() < before {
            save_port_alloc_at(path, &data).await?;
            log::info!("Hysteria2 端口范围已释放: 主端口 {}", main_port);
        } else {
            log::warn!(
                "Hysteria2 端口范围未找到: 主端口 {} (可能已被释放)",
                main_port
            );
        }

        Ok(())
    }

    pub async fn get_hysteria2_range() -> Option<(u16, (u16, u16))> {
        let data = load_port_alloc().await.unwrap_or_default();
        data.locked_ranges
            .iter()
            .find(|r| r.protocol == "hysteria2")
            .map(|r| {
                let main_port = r.start;
                let hop_start = main_port + 1;
                let hop_end = r.end;
                (main_port, (hop_start, hop_end))
            })
    }

    /// Allocate a hop range for Xray Hysteria2 (main + 99 ports), tagged so it
    /// is distinct from sing-box's ranges.
    pub async fn allocate_xray_hysteria2() -> Result<(u16, (u16, u16))> {
        Self::allocate_xray_hysteria2_at(&PathBuf::from(PORT_ALLOC_FILE)).await
    }

    /// Same as [`allocate_xray_hysteria2`], with an explicit alloc file for tests.
    ///
    /// Uses the same scan as the sing-box variant, so it avoids ports held by
    /// BOTH cores (config dirs and every locked range, whatever its tag).
    pub async fn allocate_xray_hysteria2_at(path: &Path) -> Result<(u16, (u16, u16))> {
        let _guard = PORT_ALLOC_LOCK.lock().await;
        let occupied = Self::scan_all_occupied_ports(path).await?;
        let main_port = Self::find_consecutive_range(&occupied, HOP_SIZE)?;
        let hop_end = main_port + 99;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut data = load_port_alloc_at(path).await.unwrap_or_default();
        data.locked_ranges.push(LockedRange {
            start: main_port,
            end: hop_end,
            protocol: XRAY_HY2_PROTOCOL.to_string(),
            created_at: now,
        });
        save_port_alloc_at(path, &data).await?;

        log::info!(
            "Xray Hysteria2 端口分配: 主端口 {}, 跳跃范围 {}-{}",
            main_port,
            main_port + 1,
            hop_end
        );

        Ok((main_port, (main_port + 1, hop_end)))
    }

    /// Release an Xray Hysteria2 hop range.
    ///
    /// Must be called by the Xray delete path. If it is not, the range stays
    /// locked forever and accumulates — the same class of bug previously fixed
    /// for sing-box.
    pub async fn release_xray_hysteria2_range(main_port: u16) -> Result<()> {
        Self::release_xray_hysteria2_range_at(&PathBuf::from(PORT_ALLOC_FILE), main_port).await
    }

    /// Same as [`release_xray_hysteria2_range`], with an explicit alloc file.
    ///
    /// Retains on BOTH the tag and the start port: a sing-box range that happens
    /// to share the port number must survive.
    pub async fn release_xray_hysteria2_range_at(path: &Path, main_port: u16) -> Result<()> {
        let _guard = PORT_ALLOC_LOCK.lock().await;
        let mut data = load_port_alloc_at(path).await.unwrap_or_default();
        let before = data.locked_ranges.len();
        data.locked_ranges
            .retain(|r| !(r.protocol == XRAY_HY2_PROTOCOL && r.start == main_port));

        if data.locked_ranges.len() < before {
            save_port_alloc_at(path, &data).await?;
            log::info!("Xray Hysteria2 端口范围已释放: 主端口 {}", main_port);
        } else {
            log::warn!("Xray Hysteria2 端口范围未找到: 主端口 {}", main_port);
        }
        Ok(())
    }

    /// All Xray Hysteria2 hop ranges currently locked, for cleanup scans.
    pub async fn get_xray_hysteria2_ranges() -> Vec<(u16, (u16, u16))> {
        let data = load_port_alloc().await.unwrap_or_default();
        data.locked_ranges
            .iter()
            .filter(|r| r.protocol == XRAY_HY2_PROTOCOL)
            .map(|r| (r.start, (r.start + 1, r.end)))
            .collect()
    }

    /// Release Xray Hysteria2 ranges that no live config backs any more.
    ///
    /// The delete paths release a range only when they can still read the
    /// config's main port. A config removed by any other means (a handler that
    /// unlinks directly, a crash between unlink and release) leaves its range
    /// locked forever: allocation skips those ports permanently.
    ///
    /// Returns the main ports actually released.
    pub async fn reclaim_orphaned_xray_ranges() -> Result<Vec<u16>> {
        Self::reclaim_orphaned_xray_ranges_at(
            &PathBuf::from(PORT_ALLOC_FILE),
            Path::new(xray::CONF_DIR),
        )
        .await
    }

    /// Same as [`reclaim_orphaned_xray_ranges`], with explicit paths for tests.
    ///
    /// A range is orphaned when no config in `conf_dir` reports that main port
    /// as a hopping inbound. Detection reuses [`ConfigManager::extract_xray_hy2_hop_ports`]
    /// so the content rule (protocol `hysteria` + `udpHop`) cannot drift from
    /// the delete path's.
    pub async fn reclaim_orphaned_xray_ranges_at(
        alloc_path: &Path,
        conf_dir: &Path,
    ) -> Result<Vec<u16>> {
        let data = load_port_alloc_at(alloc_path).await.unwrap_or_default();
        let locked: Vec<u16> = data
            .locked_ranges
            .iter()
            .filter(|r| r.protocol == XRAY_HY2_PROTOCOL)
            .map(|r| r.start)
            .collect();
        if locked.is_empty() {
            return Ok(Vec::new());
        }

        // Everything a live config claims, across every file in the dir.
        let mut live = HashSet::new();
        if let Ok(mut entries) = fs::read_dir(conf_dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json")
                    && let Some(p) = path.to_str()
                    && let Ok(ports) =
                        crate::core::xray::config::ConfigManager::extract_xray_hy2_hop_ports(p)
                            .await
                {
                    live.extend(ports);
                }
            }
        }

        let mut released = Vec::new();
        for main_port in locked {
            if live.contains(&main_port) {
                continue;
            }
            Self::release_xray_hysteria2_range_at(alloc_path, main_port).await?;
            released.push(main_port);
        }

        if !released.is_empty() {
            log::warn!(
                "已回收 {} 个无配置的 Xray Hysteria2 端口跳跃范围: {:?}",
                released.len(),
                released
            );
        }
        Ok(released)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_locked_range_serialization() {
        let range = LockedRange {
            start: 1000,
            end: 1100,
            protocol: "hysteria2".to_string(),
            created_at: 1234567890,
        };
        let json = serde_json::to_string(&range).unwrap();
        assert!(json.contains("hysteria2"));
    }

    #[test]
    fn test_port_alloc_data_serialization() {
        let data = PortAllocData {
            locked_ranges: vec![LockedRange {
                start: 1000,
                end: 1100,
                protocol: "hysteria2".to_string(),
                created_at: 1234567890,
            }],
            initialized: true,
        };
        let json = serde_json::to_string(&data).unwrap();
        assert!(json.contains("1000"));
        assert!(json.contains("1100"));
    }

    #[test]
    fn test_find_consecutive_range() {
        let mut occupied = HashSet::new();
        occupied.insert(100);
        occupied.insert(101);

        let result = PortAllocator::find_consecutive_range(&occupied, 10);
        assert!(result.is_ok());
        let start = result.unwrap();
        assert!(!(100..=111).contains(&start));
    }

    #[test]
    fn test_release_removes_matching_range() {
        let mut data = PortAllocData {
            locked_ranges: vec![
                LockedRange {
                    start: 10000,
                    end: 10099,
                    protocol: "hysteria2".to_string(),
                    created_at: 1234567890,
                },
                LockedRange {
                    start: 20000,
                    end: 20099,
                    protocol: "hysteria2".to_string(),
                    created_at: 1234567891,
                },
            ],
            initialized: true,
        };
        data.locked_ranges
            .retain(|r| !(r.protocol == "hysteria2" && r.start == 10000));
        assert_eq!(data.locked_ranges.len(), 1);
        assert_eq!(data.locked_ranges[0].start, 20000);
    }

    #[test]
    fn test_locked_ranges_expand_to_occupied_ports() {
        let data = PortAllocData {
            locked_ranges: vec![
                LockedRange {
                    start: 30000,
                    end: 30000,
                    protocol: "hysteria2".to_string(),
                    created_at: 1234567890,
                },
                LockedRange {
                    start: 31000,
                    end: 31099,
                    protocol: "hysteria2".to_string(),
                    created_at: 1234567891,
                },
            ],
            initialized: true,
        };
        let mut occupied = HashSet::new();
        for range in &data.locked_ranges {
            for port in range.start..=range.end {
                occupied.insert(port);
            }
        }
        assert!(
            occupied.contains(&30000),
            "single port range must be included"
        );
        assert!(
            occupied.contains(&31000),
            "hop range start must be included"
        );
        assert!(occupied.contains(&31099), "hop range end must be included");
        assert!(
            !occupied.contains(&30999),
            "port before range must not be included"
        );
        assert_eq!(occupied.len(), 101);
    }

    #[test]
    fn test_release_no_match_is_noop() {
        let data = PortAllocData {
            locked_ranges: vec![LockedRange {
                start: 20000,
                end: 20099,
                protocol: "hysteria2".to_string(),
                created_at: 1234567890,
            }],
            initialized: true,
        };
        let filtered: Vec<_> = data
            .locked_ranges
            .iter()
            .filter(|r| !(r.protocol == "hysteria2" && r.start == 9999))
            .cloned()
            .collect();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].start, 20000);
    }

    #[tokio::test]
    async fn test_release_then_allocate_restores_port() {
        // 核心回归：删除释放后，重新创建应还原同一端口范围
        let dir = tempfile::tempdir().unwrap();
        let alloc_path = dir.path().join(".port_alloc");

        let (main_port, hop) = PortAllocator::allocate_hysteria2_at(&alloc_path)
            .await
            .unwrap();
        assert_eq!(main_port, 10000, "首个空闲范围应分配 10000");
        assert_eq!(hop, (10001, 10099));

        PortAllocator::release_hysteria2_range_at(&alloc_path, main_port)
            .await
            .unwrap();

        let (main_port2, hop2) = PortAllocator::allocate_hysteria2_at(&alloc_path)
            .await
            .unwrap();
        assert_eq!(
            main_port2, main_port,
            "删除释放后重新创建应还原同一端口范围"
        );
        assert_eq!(hop2, hop);
    }

    #[tokio::test]
    async fn test_unreleased_range_is_not_reused() {
        // 机制说明：未释放的锁定范围会被新分配跳过（这正是 bug 的表象）
        let dir = tempfile::tempdir().unwrap();
        let alloc_path = dir.path().join(".port_alloc");

        let (main_port, _) = PortAllocator::allocate_hysteria2_at(&alloc_path)
            .await
            .unwrap();
        assert_eq!(main_port, 10000);

        // 不调用 release，模拟"配置已删但范围未释放"
        let (main_port2, _) = PortAllocator::allocate_hysteria2_at(&alloc_path)
            .await
            .unwrap();
        assert_eq!(main_port2, 10100, "未释放的范围应被跳过");
    }

    #[tokio::test]
    async fn test_release_removes_range_from_file() {
        // 文件往返：释放后文件里不再有该范围
        let dir = tempfile::tempdir().unwrap();
        let alloc_path = dir.path().join(".port_alloc");

        let (main_port, _) = PortAllocator::allocate_hysteria2_at(&alloc_path)
            .await
            .unwrap();

        PortAllocator::release_hysteria2_range_at(&alloc_path, main_port)
            .await
            .unwrap();

        let data = load_port_alloc_at(&alloc_path).await.unwrap();
        assert!(
            data.locked_ranges.iter().all(|r| r.start != main_port),
            "释放后文件中不应再包含该范围"
        );
        assert_eq!(data.locked_ranges.len(), 0);
    }

    #[tokio::test]
    async fn test_xray_alloc_uses_own_protocol_tag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");
        let (main, hop) = PortAllocator::allocate_xray_hysteria2_at(&path)
            .await
            .unwrap();
        assert_eq!(hop, (main + 1, main + 99));
        let data: PortAllocData =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(data.locked_ranges.len(), 1);
        // Must be the Xray tag, not sing-box's "hysteria2".
        assert_eq!(data.locked_ranges[0].protocol, "xray-hysteria2");
        assert_ne!(data.locked_ranges[0].protocol, "hysteria2");
    }

    #[tokio::test]
    async fn test_xray_release_does_not_touch_singbox_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");
        // Seed a sing-box-tagged range with the SAME main port.
        let data = PortAllocData {
            locked_ranges: vec![LockedRange {
                start: 20000,
                end: 20099,
                protocol: "hysteria2".to_string(),
                created_at: 0,
            }],
            initialized: true,
        };
        save_port_alloc_at(&path, &data).await.unwrap();

        // Releasing an Xray range at that port must be a no-op on the sing-box
        // range: sharing a port number across cores must not cross-release.
        PortAllocator::release_xray_hysteria2_range_at(&path, 20000)
            .await
            .unwrap();
        let after: PortAllocData =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after.locked_ranges.len(), 1);
        assert_eq!(after.locked_ranges[0].protocol, "hysteria2");
    }

    #[tokio::test]
    async fn test_xray_release_removes_only_its_own_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");
        let (main, _) = PortAllocator::allocate_xray_hysteria2_at(&path)
            .await
            .unwrap();
        let before: PortAllocData =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(before.locked_ranges.len(), 1);

        PortAllocator::release_xray_hysteria2_range_at(&path, main)
            .await
            .unwrap();
        let after: PortAllocData =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after.locked_ranges.is_empty());
    }

    /// 并发分配必须互不重复。没有进程内锁时，多个任务会在 scan/load/save
    /// 的 await 点交错，读到同一份旧数据并各自写入同一主端口。
    #[tokio::test]
    async fn test_concurrent_allocate_gives_distinct_ports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");

        let mut set = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let p = path.clone();
            set.spawn(async move { PortAllocator::allocate_hysteria2_at(&p).await });
        }

        let mut mains = Vec::new();
        while let Some(res) = set.join_next().await {
            mains.push(res.unwrap().unwrap().0);
        }

        mains.sort_unstable();
        mains.dedup();
        assert_eq!(mains.len(), 8, "并发分配得到重复的主端口: {mains:?}");
    }

    /// allocate 与 release 并发时，读-改-写不得互相覆盖：文件必须是合法 JSON，
    /// 两个并发 allocate 不得拿到同一主端口，且结果等于某个串行化顺序。
    ///
    /// 不断言“已释放端口不复活”——并发下 allocate 可以合法地复用刚释放的最低端口。
    #[tokio::test]
    async fn test_concurrent_allocate_and_release_keeps_port_alloc_valid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");

        let mut seeded = Vec::new();
        for _ in 0..3 {
            seeded.push(PortAllocator::allocate_hysteria2_at(&path).await.unwrap().0);
        }

        let (released, allocated_a, allocated_b) = tokio::join!(
            PortAllocator::release_hysteria2_range_at(&path, seeded[0]),
            PortAllocator::allocate_hysteria2_at(&path),
            PortAllocator::allocate_hysteria2_at(&path),
        );
        released.unwrap();
        let allocated_a = allocated_a.unwrap().0;
        let allocated_b = allocated_b.unwrap().0;
        assert_ne!(allocated_a, allocated_b, "并发 allocate 复用了同一主端口");

        let data = load_port_alloc_at(&path)
            .await
            .expect("并发读-改-写后分配文件必须是合法 JSON");
        let mut starts: Vec<u16> = data.locked_ranges.iter().map(|r| r.start).collect();
        starts.sort_unstable();

        // 任意串行化顺序的合法结果：两个未释放的种子 + 两次分配结果
        // （分配可能复用刚释放的 interim 端口，故不能断言它消失）。
        let mut expected = vec![seeded[1], seeded[2], allocated_a, allocated_b];
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(starts, expected, "并发读-改-写丢条目或产生重复");
        assert!(
            data.locked_ranges.iter().all(|r| r.protocol == "hysteria2"),
            "并发写入混入了其他协议的条目"
        );
    }

    #[tokio::test]
    async fn test_xray_release_spares_other_xray_ranges() {
        // Pins the PORT half of the release predicate. Without this, dropping
        // `&& r.start == main_port` (leaving a tag-only match) passes every
        // other test — so a bug that frees ALL Xray ranges on any single
        // delete would go unnoticed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");
        let (first, _) = PortAllocator::allocate_xray_hysteria2_at(&path)
            .await
            .unwrap();
        let (second, _) = PortAllocator::allocate_xray_hysteria2_at(&path)
            .await
            .unwrap();
        assert_ne!(first, second, "allocator must hand out distinct ranges");

        PortAllocator::release_xray_hysteria2_range_at(&path, first)
            .await
            .unwrap();

        let after: PortAllocData =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after.locked_ranges.len(),
            1,
            "releasing one range must not free the other"
        );
        assert_eq!(after.locked_ranges[0].start, second);
        assert_eq!(after.locked_ranges[0].protocol, "xray-hysteria2");
    }

    #[tokio::test]
    async fn test_xray_alloc_avoids_singbox_locked_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".port_alloc");
        // sing-box already holds the lowest 100 ports.
        let data = PortAllocData {
            locked_ranges: vec![LockedRange {
                start: XRAY_PORT_MIN,
                end: XRAY_PORT_MIN + 99,
                protocol: "hysteria2".to_string(),
                created_at: 0,
            }],
            initialized: true,
        };
        save_port_alloc_at(&path, &data).await.unwrap();

        let (main, _) = PortAllocator::allocate_xray_hysteria2_at(&path)
            .await
            .unwrap();
        // Must not overlap another core's locked range.
        assert!(
            main > XRAY_PORT_MIN + 99,
            "xray allocator returned {main}, overlapping the sing-box range"
        );
    }
}
