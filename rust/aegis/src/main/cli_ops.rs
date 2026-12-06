use aegis::core::paths::acme;
use aegis::core::security::acme::AcmeManager;
use aegis::core::security::firewall::{
    FirewallBackend, FirewallManager, OWNED_RULES_PATH, OwnedRule, load_owned_at, stale_owned,
};
use aegis::core::singbox::SingBoxConfigManager;
use aegis::core::system::log_audit::{LogAudit, SERVICE_SING_BOX, SERVICE_WWPS_CORE};
use aegis::core::xray::ConfigManager;
use aegis::core::xray::port_allocator::{PORT_ALLOC_FILE, PortAllocData, PortAllocator};
use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

const SERVICES: [&str; 3] = ["wwps-aegis", SERVICE_WWPS_CORE, SERVICE_SING_BOX];

#[derive(Serialize)]
struct Rule {
    start: u16,
    end: u16,
}

#[derive(Serialize)]
struct ServiceInfo {
    active: bool,
    status: String,
}

#[derive(Serialize)]
struct ConfigsInfo {
    xray_ports: Vec<u16>,
    singbox_ports: Vec<u16>,
}

#[derive(Serialize)]
struct FirewallInfo {
    backend: String,
    allowed_ports: Vec<u16>,
    owned_rules: Vec<Rule>,
    stale: Vec<Rule>,
}

#[derive(Serialize)]
struct XrayRange {
    main: u16,
    start: u16,
    end: u16,
}

#[derive(Serialize)]
struct PortAllocInfo {
    locked_ranges: Vec<Rule>,
    xray_ranges: Vec<XrayRange>,
}

#[derive(Serialize)]
struct CertInfo {
    domain: String,
    valid: bool,
}

#[derive(Serialize)]
struct CertsInfo {
    acme_installed: bool,
    domains: Vec<CertInfo>,
}

#[derive(Serialize)]
struct SchedulerInfo {
    tasks: usize,
}

#[derive(Serialize)]
struct LocksInfo {
    exclusive: &'static str,
    maintenance: &'static str,
}

#[derive(Serialize)]
struct ErrorsInfo {
    ledger: Option<String>,
    port_alloc: Option<String>,
    scheduler: Option<String>,
}

#[derive(Serialize)]
struct StatusReport {
    version: &'static str,
    binary_hash: String,
    services: BTreeMap<String, ServiceInfo>,
    configs: ConfigsInfo,
    firewall: FirewallInfo,
    port_alloc: PortAllocInfo,
    certs: CertsInfo,
    scheduler: SchedulerInfo,
    locks: LocksInfo,
    errors: ErrorsInfo,
}

#[derive(Default)]
struct Health {
    ledger_error: Option<String>,
    port_alloc_error: Option<String>,
    scheduler_error: Option<String>,
}

struct FirewallSnapshot {
    backend: String,
    allowed: HashSet<u16>,
    owned: Vec<Rule>,
    stale: Vec<Rule>,
    ledger_error: Option<String>,
}

/// 独立进程读不到进程内的 `EXCLUSIVE_OP_FLAG` / `MAINTENANCE_FLAG`，只能如实报 unknown。
fn locks_info() -> LocksInfo {
    LocksInfo {
        exclusive: "unknown",
        maintenance: "unknown",
    }
}

fn binary_hash() -> String {
    std::env::current_exe()
        .and_then(std::fs::read)
        .map(|bytes| hex::encode(Sha256::digest(&bytes)))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn sorted(ports: &HashSet<u16>) -> Vec<u16> {
    let mut out: Vec<u16> = ports.iter().copied().collect();
    out.sort_unstable();
    out
}

fn format_ports(ports: &HashSet<u16>) -> String {
    let ports = sorted(ports);
    if ports.is_empty() {
        return "(空)".to_string();
    }
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_rules(rules: &[Rule]) -> String {
    if rules.is_empty() {
        return "(空)".to_string();
    }
    rules.iter().map(range_label).collect::<Vec<_>>().join(", ")
}

fn from_owned(rule: &aegis::core::security::firewall::OwnedRule) -> Rule {
    Rule {
        start: rule.start,
        end: rule.end,
    }
}

fn range_label(rule: &Rule) -> String {
    if rule.start == rule.end {
        rule.start.to_string()
    } else {
        format!("{}-{}", rule.start, rule.end)
    }
}

fn cert_domains(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut domains: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    domains.sort();
    domains
}

fn scheduler_task_count(raw: &str) -> Result<usize> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    value
        .get("tasks")
        .and_then(|tasks| tasks.as_array())
        .map(|tasks| tasks.len())
        .context("scheduler_state 缺少 tasks 数组")
}

fn scheduler_tasks() -> (usize, Option<String>) {
    let path = crate::bootstrap::config_dir().join("scheduler_state.json");
    match std::fs::read_to_string(&path) {
        Ok(raw) => match scheduler_task_count(&raw) {
            Ok(tasks) => (tasks, None),
            Err(e) => (0, Some(e.to_string())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (0, None),
        Err(e) => (0, Some(format!("读取 {} 失败: {e}", path.display()))),
    }
}

fn validate_port_alloc() -> Result<()> {
    match std::fs::read_to_string(PORT_ALLOC_FILE) {
        Ok(raw) => serde_json::from_str::<PortAllocData>(&raw)
            .map(|_| ())
            .context("解析 .port_alloc 失败"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context("读取 .port_alloc 失败"),
    }
}

async fn config_ports() -> (HashSet<u16>, HashSet<u16>) {
    let (xray, singbox) = tokio::join!(
        ConfigManager::collect_all_ports(),
        SingBoxConfigManager::collect_all_ports()
    );
    (xray.unwrap_or_default(), singbox.unwrap_or_default())
}

async fn firewall_snapshot(required: &HashSet<u16>) -> FirewallSnapshot {
    let (owned, ledger_error) = match load_owned_at(Path::new(OWNED_RULES_PATH)) {
        Ok(owned) => (owned, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let stale = stale_owned(&owned, required)
        .iter()
        .map(from_owned)
        .collect();
    let backend = match FirewallManager::detect_backend().await {
        Some(FirewallBackend::Firewalld) => "firewalld",
        Some(FirewallBackend::Ufw) => "ufw",
        None => "none",
    };
    FirewallSnapshot {
        backend: backend.to_string(),
        allowed: FirewallManager::list_allowed_ports()
            .await
            .unwrap_or_default(),
        owned: owned.iter().map(from_owned).collect(),
        stale,
        ledger_error,
    }
}

async fn cert_snapshot() -> CertsInfo {
    let mut domains = Vec::new();
    for domain in cert_domains(Path::new(acme::CERT_ROOT)) {
        let valid = AcmeManager::cert_valid(&domain).await.is_some();
        domains.push(CertInfo { domain, valid });
    }
    CertsInfo {
        acme_installed: Path::new(acme::BIN).exists(),
        domains,
    }
}

async fn gather() -> (StatusReport, Health) {
    let (xray_ports, singbox_ports) = config_ports().await;
    let mut required = HashSet::new();
    required.extend(xray_ports.iter().copied());
    required.extend(singbox_ports.iter().copied());

    let firewall = firewall_snapshot(&required).await;

    let locked_ranges = PortAllocator::get_locked_ranges()
        .await
        .iter()
        .map(|&(start, end)| Rule { start, end })
        .collect();
    let xray_ranges = PortAllocator::get_xray_hysteria2_ranges()
        .await
        .iter()
        .map(|&(main, (start, end))| XrayRange { main, start, end })
        .collect();

    let certs = cert_snapshot().await;
    let (tasks, scheduler_error) = scheduler_tasks();
    let health = Health {
        ledger_error: firewall.ledger_error.clone(),
        port_alloc_error: validate_port_alloc().err().map(|e| e.to_string()),
        scheduler_error,
    };

    let (aegis_status, core_status, box_status) = tokio::join!(
        LogAudit::service_status(SERVICES[0]),
        LogAudit::service_status(SERVICES[1]),
        LogAudit::service_status(SERVICES[2]),
    );
    let mut services = BTreeMap::new();
    for (name, status) in [
        (SERVICES[0], aegis_status),
        (SERVICES[1], core_status),
        (SERVICES[2], box_status),
    ] {
        services.insert(
            name.to_string(),
            ServiceInfo {
                active: status.active,
                status: status.status_text,
            },
        );
    }

    let report = StatusReport {
        version: env!("CARGO_PKG_VERSION"),
        binary_hash: binary_hash(),
        services,
        configs: ConfigsInfo {
            xray_ports: sorted(&xray_ports),
            singbox_ports: sorted(&singbox_ports),
        },
        firewall: FirewallInfo {
            backend: firewall.backend,
            allowed_ports: sorted(&firewall.allowed),
            owned_rules: firewall.owned,
            stale: firewall.stale,
        },
        port_alloc: PortAllocInfo {
            locked_ranges,
            xray_ranges,
        },
        certs,
        scheduler: SchedulerInfo { tasks },
        locks: locks_info(),
        errors: ErrorsInfo {
            ledger: health.ledger_error.clone(),
            port_alloc: health.port_alloc_error.clone(),
            scheduler: health.scheduler_error.clone(),
        },
    };
    (report, health)
}

pub async fn run_status(json: bool) -> Result<()> {
    let (report, _) = gather().await;
    if json {
        println!("{}", serde_json::to_string(&report)?);
        return Ok(());
    }
    print_status(&report);
    Ok(())
}

fn print_status(report: &StatusReport) {
    println!("aegis {}", report.version);
    println!("binary sha256: {}", report.binary_hash);
    println!("服务:");
    for name in SERVICES {
        let service = &report.services[name];
        let state = if service.active { "active" } else { "inactive" };
        println!("  {name}: {state} ({})", service.status);
    }
    println!("配置端口:");
    println!("  xray: {}", join_ports(&report.configs.xray_ports));
    println!("  sing-box: {}", join_ports(&report.configs.singbox_ports));
    println!("防火墙 ({}):", report.firewall.backend);
    println!("  allowed: {}", join_ports(&report.firewall.allowed_ports));
    println!("  owned: {}", format_rules(&report.firewall.owned_rules));
    println!("  stale: {}", format_rules(&report.firewall.stale));
    if let Some(e) = &report.errors.ledger {
        println!("  WARN ledger: {e}");
    }
    println!("端口分配:");
    println!(
        "  locked: {}",
        format_rules(&report.port_alloc.locked_ranges)
    );
    if report.port_alloc.xray_ranges.is_empty() {
        println!("  xray hysteria2: (空)");
    } else {
        for range in &report.port_alloc.xray_ranges {
            println!(
                "  xray hysteria2: {} ({}-{})",
                range.main, range.start, range.end
            );
        }
    }
    if let Some(e) = &report.errors.port_alloc {
        println!("  WARN port_alloc: {e}");
    }
    println!(
        "证书 (acme.sh {}):",
        if report.certs.acme_installed {
            "已安装"
        } else {
            "未安装"
        }
    );
    if report.certs.domains.is_empty() {
        println!("  (空)");
    } else {
        for cert in &report.certs.domains {
            println!(
                "  {}: {}",
                cert.domain,
                if cert.valid { "有效" } else { "过期" }
            );
        }
    }
    println!("调度器: {} 个任务", report.scheduler.tasks);
    if let Some(e) = &report.errors.scheduler {
        println!("  WARN scheduler: {e}");
    }
    println!(
        "锁: exclusive={} maintenance={}",
        report.locks.exclusive, report.locks.maintenance
    );
}

fn join_ports(ports: &[u16]) -> String {
    if ports.is_empty() {
        "(空)".to_string()
    } else {
        ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Serialize)]
struct Check {
    name: String,
    status: &'static str,
    detail: String,
}

#[derive(Serialize, Default)]
struct Doctor {
    critical: u32,
    warnings: u32,
    checks: Vec<Check>,
}

impl Doctor {
    fn ok(&mut self, name: &str, detail: impl Into<String>) {
        self.push(name, "ok", detail);
    }

    fn warn(&mut self, name: &str, detail: impl Into<String>) {
        self.warnings += 1;
        self.push(name, "warn", detail);
    }

    fn critical(&mut self, name: &str, detail: impl Into<String>) {
        self.critical += 1;
        self.push(name, "critical", detail);
    }

    fn push(&mut self, name: &str, status: &'static str, detail: impl Into<String>) {
        self.checks.push(Check {
            name: name.to_string(),
            status,
            detail: detail.into(),
        });
    }
}

/// PQ seed 权限位（低 9 位）；文件不存在或读元数据失败返回 None。
fn pq_seed_mode() -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(aegis::core::paths::xray::PQ_SEED_PATH)
        .ok()
        .map(|meta| meta.permissions().mode() & 0o777)
}

pub async fn run_doctor(json: bool, fix: bool) -> Result<()> {
    let (report, health) = gather().await;
    let mut doctor = Doctor::default();

    match pq_seed_mode() {
        None => doctor.warn("reality_pq.seed", "文件不存在"),
        Some(mode) if mode & 0o077 == 0 => doctor.ok("reality_pq.seed", format!("权限 {mode:o}")),
        Some(mode) if fix => match crate::bootstrap::tighten_pq_seed_permissions(Path::new(
            aegis::core::paths::xray::PQ_SEED_PATH,
        )) {
            Ok(true) => doctor.ok("reality_pq.seed", format!("权限 {mode:o} → 0600 (fixed)")),
            Ok(false) => doctor.ok("reality_pq.seed", format!("权限 {mode:o}")),
            Err(e) => doctor.warn("reality_pq.seed", format!("权限 {mode:o} 修复失败: {e}")),
        },
        Some(mode) => doctor.warn(
            "reality_pq.seed",
            format!("权限 {mode:o}，应为 0600；可用 --doctor --fix 修复"),
        ),
    }

    for name in SERVICES {
        let service = &report.services[name];
        if service.active {
            doctor.ok(&format!("service {name}"), &service.status);
        } else if name == SERVICES[0] {
            // aegis 本体是 bot，停止即失去全部服务能力，仍为 critical。
            doctor.critical(
                &format!("service {name}"),
                format!("status={}", service.status),
            );
        } else {
            doctor.warn(
                &format!("service {name}"),
                format!("status={}", service.status),
            );
        }
    }

    if report.firewall.backend == "none" {
        doctor.warn("firewall backend", "未检测到 ufw/firewalld");
    }

    match &health.ledger_error {
        Some(e) => doctor.warn("firewall ledger", e.clone()),
        None => doctor.ok(
            "firewall ledger",
            format!("{} 条规则", report.firewall.owned_rules.len()),
        ),
    }

    match &health.port_alloc_error {
        Some(e) => doctor.warn("port alloc", e.clone()),
        None => doctor.ok(
            "port alloc",
            format!("{} 个锁定范围", report.port_alloc.locked_ranges.len()),
        ),
    }

    if report.certs.acme_installed {
        doctor.ok("acme.sh", acme::BIN);
    } else {
        doctor.warn("acme.sh", format!("未安装: {}", acme::BIN));
    }

    let expired: Vec<&str> = report
        .certs
        .domains
        .iter()
        .filter(|cert| !cert.valid)
        .map(|cert| cert.domain.as_str())
        .collect();
    if expired.is_empty() {
        doctor.ok(
            "certificates",
            format!("{} 张有效证书", report.certs.domains.len()),
        );
    } else {
        doctor.warn("certificates", format!("失效: {}", expired.join(", ")));
    }

    match &health.scheduler_error {
        Some(e) => doctor.warn("scheduler", e.clone()),
        None => doctor.ok("scheduler", format!("{} 个任务", report.scheduler.tasks)),
    }

    if json {
        println!("{}", serde_json::to_string(&doctor)?);
    } else {
        for check in &doctor.checks {
            println!("[{}] {}: {}", check.status, check.name, check.detail);
        }
        println!("critical={} warnings={}", doctor.critical, doctor.warnings);
    }

    if doctor.critical > 0 {
        std::process::exit(1);
    }
    Ok(())
}

pub async fn run_ports() -> Result<()> {
    let (xray_ports, singbox_ports) = config_ports().await;
    let mut required = HashSet::new();
    required.extend(xray_ports.iter().copied());
    required.extend(singbox_ports.iter().copied());
    let firewall = firewall_snapshot(&required).await;

    println!("xray_ports: {}", format_ports(&xray_ports));
    println!("singbox_ports: {}", format_ports(&singbox_ports));
    println!("firewall_allowed: {}", format_ports(&firewall.allowed));
    println!("ledger: {}", format_rules(&firewall.owned));
    if let Some(e) = &firewall.ledger_error {
        println!("WARN ledger: {e}");
    }
    Ok(())
}

pub async fn run_certs() -> Result<()> {
    let certs = cert_snapshot().await;
    println!(
        "acme.sh: {}",
        if certs.acme_installed {
            "已安装"
        } else {
            "未安装"
        }
    );
    if certs.domains.is_empty() {
        println!("certificates: (空)");
    }
    for cert in &certs.domains {
        println!(
            "{}: {}",
            cert.domain,
            if cert.valid { "有效" } else { "过期" }
        );
    }
    Ok(())
}

pub async fn run_ledger() -> Result<()> {
    let (xray_ports, singbox_ports) = config_ports().await;
    let mut required = HashSet::new();
    required.extend(xray_ports.iter().copied());
    required.extend(singbox_ports.iter().copied());
    let firewall = firewall_snapshot(&required).await;

    if let Some(error) = &firewall.ledger_error {
        anyhow::bail!("{error}");
    }
    println!("owned: {}", format_rules(&firewall.owned));
    println!("stale: {}", format_rules(&firewall.stale));
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Removal {
    Port(u16),
    Range(u16, u16),
}

/// 把账本中的过期规则映射为具体的删除动作（`start == end` 即单端口）。
fn removal_plan(rules: &[OwnedRule]) -> Vec<Removal> {
    rules
        .iter()
        .map(|rule| {
            if rule.start == rule.end {
                Removal::Port(rule.start)
            } else {
                Removal::Range(rule.start, rule.end)
            }
        })
        .collect()
}

pub async fn run_sync_firewall(apply: bool) -> Result<()> {
    if apply {
        // SAFETY: geteuid 无参数、无副作用，只读取调用进程的 euid。
        if unsafe { libc::geteuid() } != 0 {
            anyhow::bail!("--sync-firewall --apply 需要 root 权限");
        }
        // 跨进程 race：bot 在启动时也会同步防火墙，两个进程同时改写 ufw 会互相覆盖。
        if LogAudit::service_status(SERVICES[0]).await.active {
            anyhow::bail!(
                "wwps-aegis 服务正在运行，请先 systemctl stop wwps-aegis，或依赖 bot 启动时的自动同步"
            );
        }
    }

    let (xray_ports, singbox_ports) = config_ports().await;
    let mut required = HashSet::new();
    required.extend(xray_ports.iter().copied());
    required.extend(singbox_ports.iter().copied());

    let owned = load_owned_at(Path::new(OWNED_RULES_PATH)).context("读取防火墙账本失败")?;
    let stale = stale_owned(&owned, &required);

    if !apply {
        println!("stale: {} 条", stale.len());
        for rule in &stale {
            println!("  {}", range_label(&from_owned(rule)));
        }
        println!("dry-run: 未做任何修改；加 --apply 执行删除");
        return Ok(());
    }

    let plan = removal_plan(&stale);
    let total = plan.len();
    let mut removed = 0u32;
    let mut failed = 0u32;
    for removal in &plan {
        let result = match *removal {
            Removal::Port(port) => FirewallManager::remove_port(port).await,
            Removal::Range(start, end) => FirewallManager::remove_port_range(start, end).await,
        };
        match result {
            Ok(()) => removed += 1,
            Err(e) => {
                failed += 1;
                let label = match *removal {
                    Removal::Port(port) => port.to_string(),
                    Removal::Range(start, end) => format!("{start}-{end}"),
                };
                eprintln!("移除 {label} 失败: {e}");
            }
        }
    }
    println!("已移除 {removed} 条过期规则（共 {total} 条，失败 {failed} 条）");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn doctor_counts_checks_by_severity() {
        let mut doctor = Doctor::default();
        doctor.ok("a", "fine");
        doctor.warn("b", "meh");
        doctor.critical("c", "bad");
        assert_eq!((doctor.critical, doctor.warnings), (1, 1));
        assert_eq!(doctor.checks.len(), 3);
    }

    #[test]
    fn formats_sorted_ports() {
        let ports: HashSet<u16> = [443u16, 80, 443].into();
        assert_eq!(format_ports(&ports), "80, 443");
    }

    #[test]
    fn scheduler_task_count_reads_tasks_array() {
        assert_eq!(scheduler_task_count(r#"{"tasks":[{},{}]}"#).unwrap(), 2);
        assert_eq!(scheduler_task_count(r#"{"tasks":[]}"#).unwrap(), 0);
        assert!(scheduler_task_count("not json").is_err());
        assert!(scheduler_task_count(r#"{"tasks":3}"#).is_err());
    }

    #[test]
    fn cert_domains_lists_directories_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a.example.com")).unwrap();
        std::fs::create_dir(dir.path().join("b.example.com")).unwrap();
        std::fs::write(dir.path().join("not-a-dir"), "").unwrap();
        let mut domains = cert_domains(dir.path());
        domains.sort();
        assert_eq!(domains, vec!["a.example.com", "b.example.com"]);
    }

    #[test]
    fn range_label_distinguishes_single_and_range() {
        assert_eq!(range_label(&Rule { start: 5, end: 5 }), "5");
        assert_eq!(range_label(&Rule { start: 5, end: 9 }), "5-9");
    }

    #[test]
    fn removal_plan_maps_single_port_and_range() {
        let rules = vec![
            OwnedRule {
                start: 8080,
                end: 8080,
            },
            OwnedRule {
                start: 9000,
                end: 9099,
            },
        ];
        assert_eq!(
            removal_plan(&rules),
            vec![Removal::Port(8080), Removal::Range(9000, 9099)]
        );
    }
}
