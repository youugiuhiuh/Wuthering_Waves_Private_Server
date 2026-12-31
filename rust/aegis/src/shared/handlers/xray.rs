use std::sync::Arc;
use tokio::time::{Duration, sleep};

use crate::app::state::AppState;
use crate::common::{BotAdapter, InlineButton, Markup, MessageContent, MessageId, TargetId};
use crate::core::security::acme::{AcmeManager, CertPaths, XhttpDeployMode};
use crate::core::singbox::hysteria2::{Hy2LinkStyle, Hysteria2ObfsType};
use crate::core::system::SystemMonitor;
use crate::core::system::maintenance::MaintenanceManager;
use crate::core::system::operations::try_begin_exclusive_op;
use crate::core::types::{DomainFlowSource, DomainInputState, DomainInputStep, IpVersion};
use crate::core::xray::config::{XhttpAlpn, XhttpEchMode};
use crate::core::xray::installer::{RealityInstallOutcome, RealityInstaller};
use crate::core::xray::routing::{RoutingManager, RuleDef};
use crate::core::xray::xdns::{
    XDNS_MAX_DOMAINS, XdnsPreflightError, XdnsSpec, preflight_xdns, split_xdns_domains,
};
use crate::core::xray::{ConfigManager, KcpMask, Proto, XdnsResolver};
use crate::shared::config_browser::{self, ConfigGroup, Entry, Page};
use crate::shared::handlers::message::provider_credential_guidance;
use crate::shared::types::{CallbackEvent, HandlerAction, HandlerResult};
use crate::utils;
use rust_i18n::t;
use std::path::{Path, PathBuf};

// ── Standalone TLS xhttp ──────────────────────────────────────────────

pub async fn run_standalone_xhttp_tls(
    domain: String,
    certs: CertPaths,
    source: DomainFlowSource,
    adapter: Arc<dyn BotAdapter>,
    target: TargetId,
) -> anyhow::Result<()> {
    let ip_version = {
        let (v4, v6) = tokio::join!(
            SystemMonitor::get_public_ip(),
            SystemMonitor::get_public_ipv6(),
        );
        match (&v4, &v6) {
            (Ok(_), Ok(_)) => IpVersion::SplitStackV4Primary,
            (Ok(_), Err(_)) => IpVersion::IPv4,
            (Err(_), Ok(_)) => IpVersion::IPv6,
            _ => IpVersion::IPv4,
        }
    };

    let ip_str: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV6Primary => t!("xray.split_v6_up").into(),
        IpVersion::SplitStackV4Primary => t!("xray.split_v4_up").into(),
    };

    let tls_count = AcmeManager::configured_provider_for_domain(&domain)
        .ok()
        .flatten()
        .map(|p| p.cdn_ports().len())
        .unwrap_or(0);

    let alpn = alpn_for_source(source);
    let _ = adapter
        .send_message(
            &target,
            MessageContent {
                text: t!(
                    "xray.gen_progress",
                    "0" => tls_count,
                    "1" => match alpn {
                        XhttpAlpn::H3 => "XHTTP TLS H3",
                        XhttpAlpn::H2 => "TLS",
                    },
                    "2" => ip_str.as_str()
                )
                .into_owned(),
                markup: None,
            },
        )
        .await;

    // 灰云 H2：Xray 自建 ECH；橙云 H2（Standalone）：先探测域名 HTTPS 记录是否已发布
    // `ech=`，没有则降级为不加 ECH 并提示用户（否则客户端会硬失败）；H3 不支持 ECH。
    // 探测（最多 10s DoH）放在 gen_progress 之后，让用户先看到进度。
    let ech_mode = if orange_ech_probe_needed(source) {
        let has_ech = crate::core::xray::xhttp::domain_https_record_has_ech(&domain).await;
        let mode = ech_mode_for_source(source, has_ech);
        if !has_ech {
            log::info!(
                "橙云 H2 未探测到 HTTPS 记录中的 ech=，降级为不加 ECH: {}",
                domain
            );
            if let Err(e) = adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: t!("xray.xhttp_orange_ech_skipped", "0" => domain.as_str())
                            .into_owned(),
                        markup: None,
                    },
                )
                .await
            {
                log::warn!("发送橙云 ECH 缺失提示失败: {e}");
            }
        }
        mode
    } else {
        ech_mode_for_source(source, false)
    };

    let res =
        ConfigManager::batch_create_xhttp_tls_enhanced(&domain, &certs, ip_version, alpn, ech_mode)
            .await;

    match res {
        Ok(result) => {
            // 只有敏感链接会被 60 秒后删除；结果报告保留给用户回看。
            let mut sensitive_message_ids: Vec<String> = Vec::with_capacity(1);

            let mut combined_links = String::new();
            for link in &result.links {
                combined_links.push_str(link);
                combined_links.push_str("\n\n");
            }
            if !combined_links.is_empty() {
                match adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: combined_links,
                            markup: None,
                        },
                    )
                    .await
                {
                    Ok(msg) => sensitive_message_ids.push(msg.0),
                    Err(e) => log::warn!("批量配置链接发送失败（敏感内容改投落点可能失效）: {e}"),
                }
            }

            let mut result_msg = match alpn {
                XhttpAlpn::H3 => t!(
                    "xray.xhttp_h3_done",
                    "0" => result.created_count,
                    "1" => domain.as_str()
                )
                .into_owned(),
                XhttpAlpn::H2 => t!(
                    "xray.tls_batch_done",
                    "0" => result.created_count,
                    "1" => domain.as_str()
                )
                .into_owned(),
            };

            if let Some(filename) = result.config_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_config_file", "0" => filename)
                ));
            }

            if let Some(backup_file) = result.backup_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_backup_file", "0" => backup_file)
                ));
            }

            match adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: result_msg,
                        markup: None,
                    },
                )
                .await
            {
                Ok(_) => {}
                Err(e) => log::warn!("批量结果消息发送失败: {e}"),
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in sensitive_message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let _ = adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: t!("xray.gen_fail", "0" => e.to_string()).to_string(),
                        markup: None,
                    },
                )
                .await;
        }
    }

    Ok(())
}

// ── Standalone XDNS ─────────────────────────────────────────────────

/// 预检失败 → 用户可见文案。
///
/// 抽成纯函数：三种失败各走自己的 i18n 键（规范 §7），不能共用一条兜底；
/// 也便于在不碰真实 UDP 53 / 真实核心二进制的条件下断言这个映射。
pub(crate) fn xdns_preflight_error_text(e: &XdnsPreflightError) -> String {
    match e {
        XdnsPreflightError::CoreVersion(version) => {
            t!("xray.xdns_version_low", "0" => version.as_str()).into_owned()
        }
        XdnsPreflightError::PortBusy => t!("xray.xdns_port_busy").into_owned(),
        XdnsPreflightError::Exists => t!("xray.xdns_exists").into_owned(),
    }
}

/// 生成前的非阻断提示：目前只有「国内 DoH」多一条。
///
/// 抽成纯函数是为了让「domestic 才多一条」可断言——国内解析器能看到全部 QNAME
/// （= 整条隧道的内容分片），这句提示必须在预检之前发，否则用户可能先被预检的
/// 阻断文案带走，压根没看到这个代价。
pub(crate) fn xdns_pre_generation_warnings(spec: &XdnsSpec) -> Vec<String> {
    let mut warnings = Vec::new();
    if spec.resolver.is_domestic() {
        warnings.push(t!("xray.xdns_warn_domestic_doh").into_owned());
    }
    warnings
}

/// `u_xdns_resolver:<code>` → 解析器。
///
/// 非法码返回 `None`（回调静默忽略），绝不兜底成 UDP：猜错上游会让节点直接不可用。
pub(crate) fn xdns_resolver_from_callback(data: &str) -> Option<XdnsResolver> {
    XdnsResolver::from_code(data.strip_prefix("u_xdns_resolver:")?)
}

/// 纯判定：这次「选解析器」回调是否该启动生成，以及启动什么。
///
/// 抽成纯函数是为了让前置条件能被断言而不触发落盘——生成流程会写配置文件并
/// reload 核心，测试里绝不能真的跑进去（在装了真实核心的机器上跑测试会凭空
/// 多出一个 UDP 53 入站）。
pub(crate) fn xdns_ready_target(
    flow: Option<&DomainInputState>,
    data: &str,
) -> Option<(Vec<String>, XdnsResolver)> {
    let flow = flow?;
    // 既要是 XDNS 的会话，也要已经走到「选解析器」这一步，否则会消费掉别的
    // 流程（或本流程更早步骤）的输入。
    if flow.source != DomainFlowSource::Xdns || flow.step != DomainInputStep::AwaitXdnsResolver {
        return None;
    }
    let resolver = xdns_resolver_from_callback(data)?;
    // 多域名以逗号拼存在 `domain` 里；解析失败按前置条件不成立处理（静默）。
    let domains = split_xdns_domains(flow.domain.as_deref()?).ok()?;
    Some((domains, resolver))
}

/// 生成单个 XDNS 节点（规范 §5.3 / §7）。
///
/// 预检任一阻断项失败时只发提示并返回 `Ok(())`：**不写配置文件、不 reload**，
/// 避免在 53 不可用的情况下留下半成品入站。
pub async fn run_standalone_xdns(
    domains: Vec<String>,
    resolver: XdnsResolver,
    adapter: Arc<dyn BotAdapter>,
    target: TargetId,
) -> anyhow::Result<()> {
    let ip_version = {
        let (v4, v6) = tokio::join!(
            SystemMonitor::get_public_ip(),
            SystemMonitor::get_public_ipv6(),
        );
        match (&v4, &v6) {
            (Ok(_), Ok(_)) => IpVersion::SplitStackV4Primary,
            (Ok(_), Err(_)) => IpVersion::IPv4,
            (Err(_), Ok(_)) => IpVersion::IPv6,
            _ => IpVersion::IPv4,
        }
    };

    // alphabet 保持 `XdnsSpec::new` 的默认 `None`（base32）：上游 #7457 还没进正式版，
    // 正式版核心会静默忽略该字段，两端版本不一致就是完全不通。等发版后再接线。
    let spec = XdnsSpec::new(domains, resolver);

    // 上游 JSON 层不校验域名/类型，写盘前自己拦一道：拦下来就一个字节都不写。
    if let Err(e) = spec.validate() {
        let _ = adapter
            .send_message(
                &target,
                MessageContent {
                    text: t!("xray.xdns_fail", "0" => e).into_owned(),
                    markup: None,
                },
            )
            .await;
        log::warn!("XDNS 参数校验未通过，已放弃生成: {e}");
        return Ok(());
    }

    // 国内 DoH 的代价提示要在预检之前发（见 `xdns_pre_generation_warnings`）。
    for warn in xdns_pre_generation_warnings(&spec) {
        let _ = adapter
            .send_message(
                &target,
                MessageContent {
                    text: warn,
                    markup: None,
                },
            )
            .await;
    }

    let _ = adapter
        .send_message(
            &target,
            MessageContent {
                text: t!("xray.xdns_progress", "0" => spec.resolver.label()).into_owned(),
                markup: None,
            },
        )
        .await;

    if let Err(e) = preflight_xdns().await {
        let _ = adapter
            .send_message(
                &target,
                MessageContent {
                    text: xdns_preflight_error_text(&e),
                    markup: None,
                },
            )
            .await;
        log::warn!("XDNS 预检未通过，已放弃生成: {e}");
        return Ok(());
    }

    // 非阻断提示（规范 §7「不阻断但需提示」）。
    for warn in [
        t!("xray.xdns_warn_security").into_owned(),
        t!("xray.xdns_warn_ns").into_owned(),
    ] {
        let _ = adapter
            .send_message(
                &target,
                MessageContent {
                    text: warn,
                    markup: None,
                },
            )
            .await;
    }

    match ConfigManager::create_xdns_node(&spec, ip_version).await {
        Ok(result) => {
            // 链接含节点密钥，随结果消息一起到期删除。
            let mut message_ids: Vec<String> = Vec::new();
            let link = result.links.first().cloned().unwrap_or_default();

            let mut text = t!(
                "xray.xdns_done",
                "0" => spec.domains.join(", "),
                "1" => spec.resolver.label(),
                "2" => link.as_str()
            )
            .into_owned();
            if let Some(filename) = result.config_file {
                text.push_str(&format!(
                    "\n\n{}",
                    t!("xray.xdns_config_file", "0" => filename)
                ));
            }

            match adapter
                .send_message(&target, MessageContent { text, markup: None })
                .await
            {
                Ok(msg) => message_ids.push(msg.0),
                Err(e) => log::warn!("XDNS 结果消息发送失败: {e}"),
            }

            // 客户端参数不在链接里（规范 §6.2），必须单独提示。
            if let Ok(msg) = adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: t!("xray.xdns_client_hint").into_owned(),
                        markup: None,
                    },
                )
                .await
            {
                message_ids.push(msg.0);
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let _ = adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: t!("xray.xdns_fail", "0" => e.to_string()).into_owned(),
                        markup: None,
                    },
                )
                .await;
        }
    }

    Ok(())
}

// ── Helpers ──────────────────────────────────────────────────────────

async fn show_reality_batch_prompt(
    adapter: &dyn BotAdapter,
    target: &TargetId,
    msg_id: &MessageId,
    proto: Proto,
) -> anyhow::Result<()> {
    let (ip_prefix, title) = match proto {
        Proto::Vision => ("u_batch_ip_init:", "Reality (Vision)"),
        Proto::XHTTP => ("u_xhttp_batch_ip_init:", "Reality (XHTTP)"),
        Proto::Kcp => unreachable!("KCP uses separate UI flow"),
        Proto::Hysteria2 => ("u_hy2_batch_ip_init:", "Hysteria2 (Xray)"),
        Proto::XDrive => unreachable!("XDrive does not use public IP selection"),
    };

    let has_ipv6 = SystemMonitor::get_public_ipv6().await.is_ok();

    let mut buttons = vec![vec![InlineButton {
        text: "🌐 IPv4 (0.0.0.0)".into(),
        data: format!("{}4", ip_prefix),
    }]];

    if has_ipv6 {
        buttons[0].push(InlineButton {
            text: "🌐 IPv6 (::)".into(),
            data: format!("{}6", ip_prefix),
        });

        if proto == Proto::XHTTP {
            buttons.push(vec![
                InlineButton {
                    text: t!("xray.split_v6_up").into(),
                    data: format!("{}s6", ip_prefix),
                },
                InlineButton {
                    text: t!("xray.split_v4_up").into(),
                    data: format!("{}s4", ip_prefix),
                },
            ]);
        }
    }

    buttons.push(vec![InlineButton {
        text: t!("menu.back_user").into(),
        data: "m_usr".into(),
    }]);

    adapter
        .edit_message(
            target,
            msg_id,
            MessageContent {
                text: t!(
                    "xray.batch_title",
                    "0" => title,
                    "1" => t!("xray.batch_security"),
                    "2" => t!("xray.batch_step_ip")
                )
                .into_owned(),
                markup: Some(Markup { buttons }),
            },
        )
        .await?;
    Ok(())
}

pub async fn show_domain_choice(event: &CallbackEvent, source: DomainFlowSource) -> HandlerResult {
    let source_str = match source {
        DomainFlowSource::Standalone => "standalone",
        DomainFlowSource::OneClick => "one_click",
        // 占位字符串：自定义放行不走「是否申请证书」这个选择；反向映射与流程细化由 T6b 负责。
        DomainFlowSource::CustomAllowlist => "custom_allowlist",
        // 自检同样不经过该选择（它从不产出 DomainReady）。
        DomainFlowSource::CustomAllowlistCheck => "custom_allowlist_check",
        // XDNS 走自己的对话框（域名 → 解析器），不经过「是否申请证书」这个选择。
        DomainFlowSource::Xdns => "xdns",
        DomainFlowSource::XhttpH2Grey => "standalone_grey",
        DomainFlowSource::XhttpH3 => "xhttp_h3",
        DomainFlowSource::OneClickOrange => "one_click_orange",
        DomainFlowSource::OneClickGrey => "one_click_grey",
    };
    let buttons = vec![
        vec![InlineButton {
            text: t!("domain.yes").into(),
            data: format!("xhttp_domain_yes:{}", source_str),
        }],
        vec![InlineButton {
            text: t!("domain.no").into(),
            data: format!("xhttp_domain_no:{}", source_str),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("domain.prompt").into_owned(),
                markup: Some(Markup { buttons }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

fn parse_domain_source(data: &str) -> Option<DomainFlowSource> {
    let source = data
        .strip_prefix("xhttp_domain_yes:")
        .or_else(|| data.strip_prefix("xhttp_domain_no:"))?;
    match source {
        "standalone" => Some(DomainFlowSource::Standalone),
        "standalone_grey" => Some(DomainFlowSource::XhttpH2Grey),
        "one_click" => Some(DomainFlowSource::OneClick),
        "xhttp_h3" => Some(DomainFlowSource::XhttpH3),
        "one_click_orange" => Some(DomainFlowSource::OneClickOrange),
        "one_click_grey" => Some(DomainFlowSource::OneClickGrey),
        _ => None,
    }
}

fn alpn_for_source(source: DomainFlowSource) -> XhttpAlpn {
    match source {
        DomainFlowSource::Standalone | DomainFlowSource::XhttpH2Grey => XhttpAlpn::H2,
        DomainFlowSource::XhttpH3 => XhttpAlpn::H3,
        _ => unreachable!("run_standalone_xhttp_tls 只处理 Standalone / XhttpH2Grey / XhttpH3"),
    }
}

/// 橙云 H2 才需要先探测域名 HTTPS 记录是否发布 `ech=`；灰云/H3 不需要。
fn orange_ech_probe_needed(source: DomainFlowSource) -> bool {
    matches!(source, DomainFlowSource::Standalone)
}

/// 来源 + 橙云 HTTPS 记录是否含 `ech=` → ECH 模式。
fn ech_mode_for_source(source: DomainFlowSource, https_has_ech: bool) -> XhttpEchMode {
    match source {
        DomainFlowSource::XhttpH2Grey => XhttpEchMode::Grey,
        DomainFlowSource::Standalone => {
            if https_has_ech {
                XhttpEchMode::Orange
            } else {
                XhttpEchMode::None
            }
        }
        DomainFlowSource::XhttpH3 => XhttpEchMode::None,
        _ => unreachable!("run_standalone_xhttp_tls 只处理 Standalone / XhttpH2Grey / XhttpH3"),
    }
}

fn one_click_domain_no_mode(data: &str) -> Option<XhttpDeployMode> {
    data.strip_prefix("xhttp_domain_no:")?;
    (parse_domain_source(data) == Some(DomainFlowSource::OneClick))
        .then_some(XhttpDeployMode::Reality)
}

fn parse_provider_callback(data: &str) -> Option<crate::core::types::DnsProvider> {
    let provider_str = data.strip_prefix("xhttp_domain_provider:")?;
    match provider_str {
        "cloudflare" | "cf" => Some(crate::core::types::DnsProvider::Cloudflare),
        "route53" | "aws" => Some(crate::core::types::DnsProvider::Route53),
        _ => None,
    }
}

async fn show_reality_qty_prompt(
    adapter: &dyn BotAdapter,
    target: &TargetId,
    msg_id: &MessageId,
    ip_version: IpVersion,
    proto: Proto,
) -> anyhow::Result<()> {
    let ip_ver_code = match ip_version {
        IpVersion::IPv4 => "4",
        IpVersion::IPv6 => "6",
        IpVersion::SplitStackV6Primary => "s6",
        IpVersion::SplitStackV4Primary => "s4",
    };
    let ip_display = match ip_version {
        IpVersion::IPv4 => "IPv4",
        IpVersion::IPv6 => "IPv6",
        IpVersion::SplitStackV6Primary => &t!("xray.split_v6_up"),
        IpVersion::SplitStackV4Primary => &t!("xray.split_v4_up"),
    };

    let (exec_prefix, title) = match proto {
        Proto::Vision => ("u_batch_exec:", "Reality"),
        Proto::XHTTP => ("u_xhttp_batch_exec:", "XHTTP"),
        Proto::Kcp => unreachable!("KCP uses separate UI flow"),
        // Hysteria2 routes the quantity step through the obfs/hop choice steps
        // before dispatch; the exec prefix is `u_hy2_batch_obfs:` here.
        Proto::Hysteria2 => ("u_hy2_batch_obfs:", "Hysteria2"),
        Proto::XDrive => unreachable!("XDrive does not use quantity UI flow"),
    };

    let buttons = vec![
        vec![
            InlineButton {
                text: "1".into(),
                data: format!("{exec_prefix}{ip_ver_code}:1"),
            },
            InlineButton {
                text: "3".into(),
                data: format!("{exec_prefix}{ip_ver_code}:3"),
            },
            InlineButton {
                text: "5".into(),
                data: format!("{exec_prefix}{ip_ver_code}:5"),
            },
        ],
        vec![
            InlineButton {
                text: "10".into(),
                data: format!("{exec_prefix}{ip_ver_code}:10"),
            },
            InlineButton {
                text: "20".into(),
                data: format!("{exec_prefix}{ip_ver_code}:20"),
            },
            InlineButton {
                text: "50".into(),
                data: format!("{exec_prefix}{ip_ver_code}:50"),
            },
        ],
        vec![InlineButton {
            text: t!("menu.back_user").into(),
            data: "m_usr".into(),
        }],
    ];

    adapter
        .edit_message(
            target,
            msg_id,
            MessageContent {
                text: t!(
                    "xray.batch_title",
                    "0" => title,
                    "1" => "",
                    "2" => t!("xray.batch_step_qty", "0" => ip_display)
                )
                .into_owned(),
                markup: Some(Markup { buttons }),
            },
        )
        .await?;
    Ok(())
}

fn trigger_reality_auto_init(adapter: Arc<dyn BotAdapter>, target: TargetId, msg_id: MessageId) {
    tokio::spawn(async move {
        match RealityInstaller::run(adapter.as_ref(), &target, Some(&msg_id)).await {
            Ok(RealityInstallOutcome::AlreadyReady) => {
                let _ = show_reality_batch_prompt(&*adapter, &target, &msg_id, Proto::Vision).await;
            }
            Ok(RealityInstallOutcome::Completed) => {
                let _ = show_reality_batch_prompt(&*adapter, &target, &msg_id, Proto::Vision).await;
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.reality_ready").into_owned(),
                            markup: None,
                        },
                    )
                    .await;
            }
            Ok(RealityInstallOutcome::InProgress) => {}
            Err(e) => {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.reality_init_fail", "0" => e).into_owned(),
                            markup: None,
                        },
                    )
                    .await;
            }
        }
    });
}

// ── mgmt ─────────────────────────────────────────────────────────────

async fn handle_mgmt(event: &CallbackEvent) -> HandlerResult {
    let inbounds = ConfigManager::list_all_inbound_files()
        .await
        .unwrap_or_default();
    let mut rows = Vec::new();

    if inbounds.is_empty() {
        rows.push(vec![InlineButton {
            text: t!("xray.batch_menu_btn").into(),
            data: "m_batch_menu".into(),
        }]);
        rows.push(vec![
            InlineButton {
                text: t!("xray.pq_mgmt").into(),
                data: "m_pq_mgmt".into(),
            },
            InlineButton {
                text: t!("xray.routing_mgmt_btn").into(),
                data: "m_routing".into(),
            },
        ]);
        rows.push(vec![InlineButton {
            text: t!("menu.back_user").into(),
            data: "m_usr".into(),
        }]);
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.mgmt_no_cfg").into_owned(),
                    markup: Some(Markup { buttons: rows }),
                },
            )
            .await?;
    } else {
        for (i, path) in inbounds.iter().enumerate() {
            let filename = path.split('/').next_back().unwrap_or("Unknown");
            rows.push(vec![InlineButton {
                text: t!("xray.file_btn", "0" => filename).into(),
                data: format!("u_l:{}", i),
            }]);
        }
        rows.push(vec![InlineButton {
            text: t!("xray.del_mgmt_btn").into(),
            data: "m_del_cfg".into(),
        }]);
        rows.push(vec![InlineButton {
            text: t!("xray.batch_menu_btn").into(),
            data: "m_batch_menu".into(),
        }]);
        rows.push(vec![
            InlineButton {
                text: t!("xray.pq_mgmt").into(),
                data: "m_pq_mgmt".into(),
            },
            InlineButton {
                text: t!("xray.routing_mgmt_btn").into(),
                data: "m_routing".into(),
            },
        ]);
        rows.push(vec![InlineButton {
            text: t!("menu.back_user").into(),
            data: "m_usr".into(),
        }]);
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.mgmt_title").into_owned(),
                    markup: Some(Markup { buttons: rows }),
                },
            )
            .await?;
    }

    Ok(HandlerAction::Done)
}

async fn handle_batch_menu(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.batch_reality").into(),
                data: "u_batch_init".into(),
            },
            InlineButton {
                text: t!("xray.batch_xhttp").into(),
                data: "u_xhttp_batch_init".into(),
            },
        ],
        vec![
            InlineButton {
                text: t!("xray.batch_kcp").into(),
                data: "u_kcp_init".into(),
            },
            InlineButton {
                text: t!("xray.batch_hysteria2").into(),
                data: "u_hy2_batch_init".into(),
            },
        ],
        vec![InlineButton {
            text: t!("xray.xdrive_menu_btn").into(),
            data: "u_xdrive_menu".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_xray_mgmt".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.batch_menu_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_xdrive_menu(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.xdrive_region_cn").into(),
            data: "u_xdrive_r:cn".into(),
        }],
        vec![InlineButton {
            text: t!("xray.xdrive_region_ru").into(),
            data: "u_xdrive_r:ru".into(),
        }],
        vec![InlineButton {
            text: t!("xray.xdrive_region_ir").into(),
            data: "u_xdrive_r:ir".into(),
        }],
        vec![InlineButton {
            text: t!("xray.xdrive_region_global").into(),
            data: "u_xdrive_r:global".into(),
        }],
        vec![InlineButton {
            text: t!("xray.xdrive_btn_custom_s3").into(),
            data: "u_xdrive_p:s3".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_batch_menu".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.xdrive_menu_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_xdrive_region_submenu(event: &CallbackEvent, region: &str) -> HandlerResult {
    let (title, buttons) = match region {
        "cn" => (
            t!("xray.xdrive_submenu_cn_title"),
            vec![
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_r2").into(),
                    data: "u_xdrive_p:r2".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_b2").into(),
                    data: "u_xdrive_p:b2".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_onedrive").into(),
                    data: "u_xdrive_p:onedrive".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_filebase").into(),
                    data: "u_xdrive_p:filebase".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_ibm").into(),
                    data: "u_xdrive_p:ibm".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_back_to_regions").into(),
                    data: "u_xdrive_r:menu".into(),
                }],
            ],
        ),
        "ru" => (
            t!("xray.xdrive_submenu_ru_title"),
            vec![
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_yandex").into(),
                    data: "u_xdrive_p:yandex".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_gdrive").into(),
                    data: "u_xdrive_p:gdrive".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_back_to_regions").into(),
                    data: "u_xdrive_r:menu".into(),
                }],
            ],
        ),
        "ir" => (
            t!("xray.xdrive_submenu_ir_title"),
            vec![
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_arvan").into(),
                    data: "u_xdrive_p:arvan".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_gdrive").into(),
                    data: "u_xdrive_p:gdrive".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_back_to_regions").into(),
                    data: "u_xdrive_r:menu".into(),
                }],
            ],
        ),
        "global" => (
            t!("xray.xdrive_submenu_global_title"),
            vec![
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_aws").into(),
                    data: "u_xdrive_p:aws".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_btn_oracle").into(),
                    data: "u_xdrive_p:oracle".into(),
                }],
                vec![InlineButton {
                    text: t!("xray.xdrive_back_to_regions").into(),
                    data: "u_xdrive_r:menu".into(),
                }],
            ],
        ),
        _ => return handle_xdrive_menu(event).await,
    };

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: title.into_owned(),
                markup: Some(Markup { buttons }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_xdrive_provider_prompt(
    event: &CallbackEvent,
    state: &AppState,
    provider: &str,
) -> HandlerResult {
    let _step = state
        .start_xdrive_wizard(event.target.0.clone(), provider)
        .await;

    let prompt_text = match provider {
        "aws" => t!("xray.xdrive_guide_aws_step1"),
        "oracle" => t!("xray.xdrive_guide_oracle_step1"),
        "b2" => t!("xray.xdrive_guide_b2_step1"),
        "r2" | "cn" => t!("xray.xdrive_guide_cn_step1"),
        "onedrive" => t!("xray.xdrive_guide_onedrive_step1"),
        "gdrive" | "google-drive" => t!("xray.xdrive_guide_gdrive_step1"),
        "ru" | "yandex" => t!("xray.xdrive_guide_ru_step1"),
        "ir" | "arvan" => t!("xray.xdrive_guide_ir_step1"),
        "filebase" => t!("xray.xdrive_guide_filebase_step1"),
        "ibm" => t!("xray.xdrive_guide_ibm_step1"),
        _ => t!("xray.xdrive_guide_custom_step1"),
    };

    let rows = vec![vec![InlineButton {
        text: t!("xray.xdrive_cancel_btn").into(),
        data: "u_xdrive_cancel".into(),
    }]];

    event
        .adapter
        .answer_callback(&event.target, &event.callback_id, None)
        .await?;

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: prompt_text.into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_xdrive_cancel(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    state.clear_xdrive_wizard(&event.target.0).await;

    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.xdrive_cancelled").into_owned()),
        )
        .await?;

    handle_xdrive_menu(event).await
}

async fn handle_pq_mgmt(event: &CallbackEvent) -> HandlerResult {
    let configured = ConfigManager::is_reality_pq_configured();
    let status = if configured {
        t!("xray.pq_status_enabled")
    } else {
        t!("xray.pq_status_disabled")
    };
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.pq_delete").into(),
            data: "m_pq_del".into(),
        }],
        vec![InlineButton {
            text: t!("xray.pq_init").into(),
            data: "m_pq_init".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_xray_mgmt".into(),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.pq_title", "0" => status).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_pq_del(event: &CallbackEvent) -> HandlerResult {
    let Some(_op_guard) = try_begin_exclusive_op() else {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("ops.op_busy").into_owned()),
            )
            .await?;
        return Ok(HandlerAction::Redirect("m_pq_mgmt".to_string()));
    };
    match ConfigManager::delete_reality_pq().await {
        Ok(()) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.pq_del_success").into_owned()),
                )
                .await?;
        }
        Err(e) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.pq_del_fail", "0" => e).into_owned()),
                )
                .await?;
        }
    }
    Ok(HandlerAction::Redirect("m_pq_mgmt".to_string()))
}

async fn handle_pq_init(event: &CallbackEvent) -> HandlerResult {
    let Some(_op_guard) = try_begin_exclusive_op() else {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("ops.op_busy").into_owned()),
            )
            .await?;
        return Ok(HandlerAction::Redirect("m_pq_mgmt".to_string()));
    };
    match ConfigManager::generate_reality_pq_keys().await {
        Ok(()) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.pq_init_success").into_owned()),
                )
                .await?;
        }
        Err(e) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.pq_init_fail", "0" => e).into_owned()),
                )
                .await?;
        }
    }
    Ok(HandlerAction::Redirect("m_pq_mgmt".to_string()))
}

// ── routing ──────────────────────────────────────────────────────────

/// 开关型规则按钮：每行一条规则，图标反映启用状态；文案走
/// `xray.routing_rule_<id>`（三语 key 由 message.rs 的存在性测试兜底）。
fn routing_rule_rows(rules: &[(&'static RuleDef, bool)]) -> Vec<Vec<InlineButton>> {
    rules
        .iter()
        .map(|(def, enabled)| {
            let i18n_key = format!("xray.routing_rule_{}", def.id);
            let name = t!(i18n_key.as_str());
            let icon = if *enabled { "✅" } else { "⬜" };
            vec![InlineButton {
                text: format!("{} {}", icon, name),
                data: format!("routing_toggle:{}", def.id),
            }]
        })
        .collect()
}

async fn handle_routing_menu(event: &CallbackEvent) -> HandlerResult {
    let rules = RoutingManager::get_all_with_status()
        .await
        .map_err(|e| anyhow::anyhow!("获取路由规则失败: {}", e))?;

    let active_count = rules.iter().filter(|(_, enabled)| *enabled).count();
    let mut text = t!("xray.routing_title").to_string();
    text.push_str(&format!(
        "\n\n{}",
        t!("xray.routing_active_count", "count" => active_count.to_string())
    ));

    let mut rows: Vec<Vec<InlineButton>> = routing_rule_rows(&rules);

    // 导航型入口：自成一行，且【不带】✅/⬜ —— 与上面 9 条开关型规则按钮
    // 保持视觉可分（开关标记意味着按钮自身有开/关状态）。
    rows.push(vec![custom_direct_entry_button(
        custom_direct_count().await,
    )]);

    rows.push(vec![InlineButton {
        text: t!("menu.back").into(),
        data: "m_xray_mgmt".into(),
    }]);

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text,
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_routing_toggle(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let rule_id = data.strip_prefix("routing_toggle:").unwrap_or("");
    if rule_id.is_empty() {
        return Ok(HandlerAction::Redirect("m_routing".to_string()));
    }

    match RoutingManager::toggle(rule_id).await {
        Ok(enabled) => {
            let i18n_key = format!("xray.routing_rule_{}", rule_id);
            let name = t!(i18n_key.as_str());
            let msg = if enabled {
                t!("xray.routing_toggled_on", "name" => name)
            } else {
                t!("xray.routing_toggled_off", "name" => name)
            };
            event
                .adapter
                .answer_callback(&event.target, &event.callback_id, Some(msg.into()))
                .await?;
        }
        Err(e) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(format!("{}: {}", t!("xray.routing_reload_failed"), e)),
                )
                .await?;
        }
    }

    Ok(HandlerAction::Redirect("m_routing".to_string()))
}

// ── 自定义放行（custom_direct）───────────────────────────────────────
//
// 「入口 + 列表 + 按序号删除 + 添加域名 + 生效自检」全部就位。
// 菜单只渲染已接好 dispatch 分支的按钮：渲染还没有 handler 的按钮会得到
// 点了没反应的死按钮（同 1.2.7 的 wwps-core 事故）。

/// 入口按钮是导航型，故意不加 ✅/⬜，与开关型规则按钮区分。
fn custom_direct_entry_button(count: usize) -> InlineButton {
    InlineButton {
        text: t!("xray.routing_custom_btn", "count" => count.to_string()).into_owned(),
        data: "m_routing_custom".into(),
    }
}

fn custom_direct_menu_rows() -> Vec<Vec<InlineButton>> {
    vec![
        // 「查看列表」与「添加域名」同处一行：两者都是常用操作，并排省一次滑动；
        // 「生效自检」单独一行：它是排查类操作，与写操作分开摆可降低误点概率；
        // 「返回」单独占末行，与其它菜单的导航位置保持一致。
        vec![
            InlineButton {
                text: t!("xray.routing_custom_list").into_owned(),
                data: "routing_custom_list".into(),
            },
            InlineButton {
                text: t!("xray.routing_custom_add").into_owned(),
                data: "routing_custom_add".into(),
            },
        ],
        vec![InlineButton {
            text: t!("xray.routing_custom_check").into_owned(),
            data: "routing_custom_check".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into_owned(),
            data: "m_routing".into(),
        }],
    ]
}

fn custom_direct_list_rows(domains: &[String]) -> Vec<Vec<InlineButton>> {
    let mut rows: Vec<Vec<InlineButton>> = domains
        .iter()
        .enumerate()
        .map(|(idx, domain)| {
            vec![InlineButton {
                // 显示序号从 1 开始（面向人），data 里的序号直接用列表下标，
                // 避免 handler 为了「人性化」再减一次 1 而引入 off-by-one。
                text: format!("{}. {}", idx + 1, domain),
                data: format!("routing_custom_del:{}", idx),
            }]
        })
        .collect();
    rows.push(vec![InlineButton {
        text: t!("menu.back").into_owned(),
        data: "m_routing_custom".into(),
    }]);
    rows
}

/// 读当前条数：失败按 0 处理（菜单渲染不应因为一次读盘失败而整页报错）。
async fn custom_direct_count() -> usize {
    RoutingManager::list_custom_direct_domains()
        .await
        .map(|v| v.len())
        .unwrap_or(0)
}

/// 解析 `routing_custom_del:<idx>`。失败返回 None（回调可能来自过期菜单或被伪造），
/// 绝不回退成 0：那会让任何非法回调都变成「删除第一条」。
fn parse_custom_del_idx(data: &str) -> Option<usize> {
    data.strip_prefix("routing_custom_del:")?
        .trim()
        .parse::<usize>()
        .ok()
}

async fn handle_routing_custom_menu(event: &CallbackEvent) -> HandlerResult {
    let count = custom_direct_count().await;
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.routing_custom_title", "count" => count.to_string()).into_owned(),
                markup: Some(Markup {
                    buttons: custom_direct_menu_rows(),
                }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_routing_custom_list(event: &CallbackEvent) -> HandlerResult {
    // 这里不能像入口按钮那样把读失败当成空列表：列表为空意味着「无可删除项」，
    // 会把「读盘失败」误导成「没有配置」。
    let domains = match RoutingManager::list_custom_direct_domains().await {
        Ok(v) => v,
        Err(e) => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(format!("{}: {}", t!("xray.routing_reload_failed"), e)),
                )
                .await?;
            return Ok(HandlerAction::Redirect("m_routing_custom".to_string()));
        }
    };

    let text = if domains.is_empty() {
        t!("xray.routing_custom_empty_list").into_owned()
    } else {
        t!("xray.routing_custom_title", "count" => domains.len().to_string()).into_owned()
    };

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text,
                markup: Some(Markup {
                    buttons: custom_direct_list_rows(&domains),
                }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_routing_custom_del(event: &CallbackEvent) -> HandlerResult {
    let msg = match parse_custom_del_idx(event.data.as_str()) {
        // 解析失败按非法处理，绝不当作 0（见 parse_custom_del_idx 注释）。
        None => t!("xray.routing_custom_del_bad_index").into_owned(),
        Some(idx) => match RoutingManager::remove_custom_direct_at(idx).await {
            Ok(domain) => t!("xray.routing_custom_removed", "domain" => domain).into_owned(),
            Err(e) => {
                // 失败有两类：序号已失效（并发会话删空/伪造回调）与写盘、重载失败。
                // 重读一次列表长度就能区分，且不必依赖 routing.rs 的错误文案做匹配。
                let stale = RoutingManager::list_custom_direct_domains()
                    .await
                    .map(|v| idx >= v.len())
                    .unwrap_or(false);
                if stale {
                    t!("xray.routing_custom_del_bad_index").into_owned()
                } else {
                    format!("{}: {}", t!("xray.routing_reload_failed"), e)
                }
            }
        },
    };

    event
        .adapter
        .answer_callback(&event.target, &event.callback_id, Some(msg))
        .await?;

    // 提示后统一回列表页：列表会重新读盘，天然展示删除后的最新状态。
    Ok(HandlerAction::Redirect("routing_custom_list".to_string()))
}

/// T6b：点「添加域名」后进入等待输入状态，随后 message.rs 会接管文本消息。
/// 这里只负责置状态 + 发引导文案，真正的分流/校验/写盘在 message.rs。
async fn handle_routing_custom_add(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    // 沿用 handle_domain_yes 的既有形态：置入 CustomAllowlist 输入态，120 秒窗口
    // 由 message.rs 侧把关（引导文案已向用户承诺 120 秒）。
    state
        .start_domain_input(
            event.target.0.clone(),
            DomainFlowSource::CustomAllowlist,
            std::time::Instant::now(),
        )
        .await;

    // 无 markup：下一步用户要直接发域名文本，而不是再点按钮。
    event
        .adapter
        .send_message(
            &event.target,
            MessageContent {
                text: t!("xray.routing_custom_input_prompt").into_owned(),
                markup: None,
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

/// T7b：点「生效自检」后进入同一个输入状态，但来源标为 `CustomAllowlistCheck`，
/// message.rs 据此只做只读判定（不进写盘分支），引导文案与「添加域名」完全一致——
/// 用户看到的是同一套「请输入域名」提示，差别只在回报。
async fn handle_routing_custom_check(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    state
        .start_domain_input(
            event.target.0.clone(),
            DomainFlowSource::CustomAllowlistCheck,
            std::time::Instant::now(),
        )
        .await;

    // 无 markup：下一步用户要直接发域名文本，而不是再点按钮。
    event
        .adapter
        .send_message(
            &event.target,
            MessageContent {
                text: t!("xray.routing_custom_input_prompt").into_owned(),
                markup: None,
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

// ── delete ───────────────────────────────────────────────────────────

async fn handle_del_cfg(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.filter_all").into(),
                data: "cfg_filter:all".into(),
            },
            InlineButton {
                text: t!("xray.filter_reality").into(),
                data: "cfg_filter:reality".into(),
            },
            InlineButton {
                text: t!("xray.filter_xhttp").into(),
                data: "cfg_filter:xhttp".into(),
            },
            InlineButton {
                text: t!("xray.filter_kcp").into(),
                data: "cfg_filter:kcp".into(),
            },
            InlineButton {
                text: t!("xray.filter_hysteria2").into(),
                data: "cfg_filter:hysteria2".into(),
            },
        ],
        vec![InlineButton {
            text: t!("xray.del_all").into(),
            data: "cfg_del_all_confirm:all".into(),
        }],
        vec![InlineButton {
            text: t!("xray.del_count").into(),
            data: "cfg_del_count:all".into(),
        }],
        vec![InlineButton {
            text: t!("xray.del_select").into(),
            data: "cfg_del_select:all".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_xray_mgmt".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.del_title", "0" => t!("xray.filter_all")).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_cfg_filter(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let filter = data.strip_prefix("cfg_filter:").unwrap_or("all");
    let filter_label_val = match filter {
        "reality" => t!("xray.filter_reality"),
        "xhttp" => t!("xray.filter_xhttp"),
        "kcp" => t!("xray.filter_kcp"),
        "hysteria2" => t!("xray.filter_hysteria2"),
        _ => t!("xray.filter_all"),
    };
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.filter_all").into(),
                data: "cfg_filter:all".into(),
            },
            InlineButton {
                text: t!("xray.filter_reality").into(),
                data: "cfg_filter:reality".into(),
            },
            InlineButton {
                text: t!("xray.filter_xhttp").into(),
                data: "cfg_filter:xhttp".into(),
            },
            InlineButton {
                text: t!("xray.filter_kcp").into(),
                data: "cfg_filter:kcp".into(),
            },
            InlineButton {
                text: t!("xray.filter_hysteria2").into(),
                data: "cfg_filter:hysteria2".into(),
            },
        ],
        vec![InlineButton {
            text: t!("xray.del_all").into(),
            data: format!("cfg_del_all_confirm:{}", filter),
        }],
        vec![InlineButton {
            text: t!("xray.del_count").into(),
            data: format!("cfg_del_count:{}", filter),
        }],
        vec![InlineButton {
            text: t!("xray.del_select").into(),
            data: format!("cfg_del_select:{}", filter),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_xray_mgmt".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.del_title", "0" => filter_label_val).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_cfg_del_all_confirm(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let filter = data.strip_prefix("cfg_del_all_confirm:").unwrap_or("all");
    let filter_type_label = match filter {
        "reality" => t!("xray.type_reality"),
        "xhttp" => t!("xray.type_xhttp"),
        "kcp" => t!("xray.type_kcp"),
        "hysteria2" => t!("xray.type_hysteria2"),
        _ => t!("xray.type_all"),
    };
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.confirm_clear_btn").into(),
            data: format!("cfg_del_all_exec:{}", filter),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_del_cfg".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.confirm_del_all", "0" => filter_type_label).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_cfg_del_all_exec(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let filter = data.strip_prefix("cfg_del_all_exec:").unwrap_or("all");
    let count = if filter == "all" {
        ConfigManager::delete_all_configurations()
            .await
            .unwrap_or(0)
    } else {
        let proto = match filter {
            "reality" => Proto::Vision,
            "xhttp" => Proto::XHTTP,
            "kcp" => Proto::Kcp,
            "hysteria2" => Proto::Hysteria2,
            _ => {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("xray.del_unknown_filter").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Redirect("m_del_cfg".to_string()));
            }
        };
        let files = ConfigManager::list_inbound_files_by_proto(proto)
            .await
            .unwrap_or_default();
        // Goes through the core delete path so hop ranges are released. A bare
        // `fs::remove_file` loop left them locked in `.port_alloc` forever.
        let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        ConfigManager::delete_files_at(&paths, None).await
    };
    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.del_success_all", "0" => count).into_owned()),
        )
        .await?;

    Ok(HandlerAction::Redirect("m_del_cfg".to_string()))
}

// ── delete_count ─────────────────────────────────────────────────────

async fn handle_cfg_del_count(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let filter = data.strip_prefix("cfg_del_count:").unwrap_or("all");
    let filter_label = match filter {
        "reality" => t!("xray.filter_reality"),
        "xhttp" => t!("xray.filter_xhttp"),
        "kcp" => t!("xray.filter_kcp"),
        "hysteria2" => t!("xray.filter_hysteria2"),
        _ => t!("xray.filter_all"),
    };
    let rows = vec![
        vec![
            InlineButton {
                text: "10".into(),
                data: format!("cfg_del_exec_count:{}:10", filter),
            },
            InlineButton {
                text: "50".into(),
                data: format!("cfg_del_exec_count:{}:50", filter),
            },
        ],
        vec![
            InlineButton {
                text: "100".into(),
                data: format!("cfg_del_exec_count:{}:100", filter),
            },
            InlineButton {
                text: "500".into(),
                data: format!("cfg_del_exec_count:{}:500", filter),
            },
        ],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "cfg_filter:all".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.del_count_title", "0" => filter_label).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_cfg_del_exec_count(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let parts: Vec<&str> = data.split(':').collect();
    let filter = parts.get(1).unwrap_or(&"all");
    let n: usize = parts.get(2).unwrap_or(&"0").parse().unwrap_or(0);

    let files = if *filter == "all" {
        ConfigManager::list_all_inbound_files()
            .await
            .unwrap_or_default()
    } else {
        let proto = match *filter {
            "reality" => Proto::Vision,
            "xhttp" => Proto::XHTTP,
            "kcp" => Proto::Kcp,
            "hysteria2" => Proto::Hysteria2,
            _ => Proto::Vision,
        };
        ConfigManager::list_inbound_files_by_proto(proto)
            .await
            .unwrap_or_default()
    };

    let mut file_with_time = Vec::new();
    for f in files {
        if let Ok(meta) = std::fs::metadata(&f)
            && let Ok(time) = meta.modified()
        {
            file_with_time.push((f, time));
        }
    }
    file_with_time.sort_by_key(|a| a.1);

    let to_delete: Vec<PathBuf> = file_with_time
        .iter()
        .take(n)
        .map(|(f, _)| PathBuf::from(f))
        .collect();
    // Shared core path so hop ranges are released; a bare `fs::remove_file`
    // loop leaked them into `.port_alloc` permanently.
    let deleted_count = ConfigManager::delete_files_at(&to_delete, None).await;
    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.del_success_count", "0" => deleted_count).into_owned()),
        )
        .await?;

    Ok(HandlerAction::Redirect(format!("cfg_del_count:{}", filter)))
}

// ── delete browser: 分组 → 分页 → 单条 ───────────────────────────────

/// 「删本组最旧 N 个」的 N（Spec §5.4）。
const GROUP_BATCH_N: usize = 10;

/// 分组屏 / 组内页 / 单条确认 / 组级删除的 callback 前缀。
///
/// `shared/handlers/mod.rs::route_callback` 按这张表登记路由：漏登记一个，点击会
/// 在「没有任何报错」的情况下被丢弃（`route_callback` 返回 `None`，事件直接结束）。
pub(crate) const DEL_BROWSER_PREFIXES: [&str; 8] =
    ["xd:", "xp:", "xf:", "xc:", "xn:", "xny:", "xg:", "xgy:"];

/// 当前列表里的文件路径：名字已在列表里精确命中，所以只需拼回同一目录。
fn config_path(name: &str) -> PathBuf {
    Path::new(crate::core::paths::xray::CONF_DIR).join(name)
}

/// `xf:<name>` / `xc:<name>` → basename。前缀不符、空名、带分隔符都判非法，
/// 让调用方在碰盘之前 return。
fn parse_file_callback<'a>(data: &'a str, prefix: &str) -> Option<&'a str> {
    let name = data.strip_prefix(prefix)?;
    if name.is_empty() || name.contains(['/', ':']) {
        return None;
    }
    Some(name)
}

/// `xd:<key>`（第 1 页）与 `xp:<key>:<page>`：页码 1 起算，组 key 必须能反查。
fn parse_group_page(data: &str) -> Option<(ConfigGroup, usize)> {
    if let Some(key) = data.strip_prefix("xd:") {
        return Some((ConfigGroup::from_key(key)?, 1));
    }
    let (key, page) = data.strip_prefix("xp:")?.rsplit_once(':')?;
    let group = ConfigGroup::from_key(key)?;
    let page: usize = page.parse().ok()?;
    (page > 0).then_some((group, page))
}

/// `<prefix><key>:<n>`（`xn:` / `xny:`）。n 必须为正：删 0 个是死按钮。
fn parse_group_n(data: &str, prefix: &str) -> Option<(ConfigGroup, usize)> {
    let (key, n) = data.strip_prefix(prefix)?.rsplit_once(':')?;
    let group = ConfigGroup::from_key(key)?;
    let n: usize = n.parse().ok()?;
    (n > 0).then_some((group, n))
}

/// `<prefix><key>`（`xg:` / `xgy:`）。
fn parse_group_key(data: &str, prefix: &str) -> Option<ConfigGroup> {
    ConfigGroup::from_key(data.strip_prefix(prefix)?)
}

/// 在用户正看的这份列表里按 basename 精确匹配。命不中就是已经不在（或被伪造），
/// 调用方据此一个文件都不删——按下标取文件的旧实现正是删错的病根。
fn resolve_entry<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries.iter().find(|e| e.name == name)
}

fn group_display_name(group: ConfigGroup) -> &'static str {
    match group {
        ConfigGroup::Reality => "Reality",
        ConfigGroup::Xhttp => "XHTTP",
        ConfigGroup::Kcp => "KCP",
        ConfigGroup::XrayHysteria2 => "Hysteria2 (Xray)",
        ConfigGroup::Hy2 => "Hysteria2 (Sing-box)",
        ConfigGroup::Xdrive => "XDrive",
        ConfigGroup::Tuic => "TUIC",
        ConfigGroup::Other => "Other",
    }
}

fn json_port(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// 当前列表的条目（label 已填充）。每次渲染都重新枚举：回调不带任何位置状态。
async fn list_entries() -> Vec<Entry> {
    let mut entries = Vec::new();
    for path in ConfigManager::list_all_inbound_files()
        .await
        .unwrap_or_default()
    {
        let Some(name) = Path::new(&path).file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let (group, ts) = config_browser::parse_entry(name);
        // 读不到 / JSON 坏掉都不能让这条消失：Value::Null 会让 label 退化成
        // `{proto} · {name}`，用户仍然能认出它并把它删掉。
        let json: serde_json::Value = match tokio::fs::read_to_string(&path).await {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => serde_json::Value::Null,
        };
        entries.push(Entry {
            name: name.to_string(),
            group,
            ts,
            label: config_browser::label_from_config(name, &json, false),
        });
    }
    entries
}

/// 某组的条目（ts 降序）；组不在列表里说明已经被删空。
fn group_bucket(entries: Vec<Entry>, group: ConfigGroup) -> Option<Vec<Entry>> {
    config_browser::group_entries(entries)
        .into_iter()
        .find(|(g, _)| *g == group)
        .map(|(_, bucket)| bucket)
}

async fn load_group(group: ConfigGroup) -> Option<Vec<Entry>> {
    group_bucket(list_entries().await, group)
}

/// 分组屏的行：`📁 组名 · n 个 · 最新 …`，末行返回删除管理。
fn group_rows(groups: &[(ConfigGroup, Vec<Entry>)]) -> Vec<Vec<InlineButton>> {
    let mut rows: Vec<Vec<InlineButton>> = groups
        .iter()
        .map(|(group, entries)| {
            let name = group_display_name(*group);
            let count = entries.len().to_string();
            let latest = entries.iter().filter_map(|e| e.ts).max();
            let text = match latest {
                Some(ts) => t!(
                    "xray.group_row",
                    "0" => name,
                    "1" => count,
                    "2" => config_browser::format_ts(Some(ts))
                )
                .into_owned(),
                None => t!("xray.group_row_no_time", "0" => name, "1" => count).into_owned(),
            };
            vec![InlineButton {
                text,
                data: format!("xd:{}", group.key()),
            }]
        })
        .collect();
    rows.push(vec![InlineButton {
        text: t!("menu.back").into_owned(),
        data: "m_del_cfg".into(),
    }]);
    rows
}

/// 组内页：每条一行（`xf:{完整名}`），翻页、组级删除、返回。
fn page_rows(group: ConfigGroup, paged: &Page<'_>, total: usize) -> Vec<Vec<InlineButton>> {
    let mut rows: Vec<Vec<InlineButton>> = paged
        .items
        .iter()
        .map(|entry| {
            vec![InlineButton {
                text: format!(
                    "🗑 {} · {}",
                    config_browser::format_ts(entry.ts),
                    entry.label
                ),
                data: format!("xf:{}", entry.name),
            }]
        })
        .collect();

    let mut nav = Vec::new();
    if paged.page > 1 {
        nav.push(InlineButton {
            text: t!("xray.page_prev").into_owned(),
            data: format!("xp:{}:{}", group.key(), paged.page - 1),
        });
    }
    if paged.page < paged.total_pages {
        nav.push(InlineButton {
            text: t!("xray.page_next").into_owned(),
            data: format!("xp:{}:{}", group.key(), paged.page + 1),
        });
    }
    if !nav.is_empty() {
        rows.push(nav);
    }

    // 一页装得下的组不需要「删最旧 N 个」：与「删除本组全部」是同一件事。
    if total > GROUP_BATCH_N {
        rows.push(vec![InlineButton {
            text: t!("xray.del_group_n", "0" => GROUP_BATCH_N.to_string()).into_owned(),
            data: format!("xn:{}:{}", group.key(), GROUP_BATCH_N),
        }]);
    }
    rows.push(vec![InlineButton {
        text: t!("xray.del_group_all", "0" => total.to_string()).into_owned(),
        data: format!("xg:{}", group.key()),
    }]);
    rows.push(vec![InlineButton {
        text: t!("xray.back_to_group").into_owned(),
        data: "cfg_del_select:all".into(),
    }]);
    rows
}

/// 组内位置 → 页码（1 起算），确认页与删完之后的「回原页」都用它。
fn entry_page(entries: &[Entry], name: &str) -> usize {
    entries
        .iter()
        .position(|e| e.name == name)
        .map_or(1, |idx| idx / config_browser::PAGE_SIZE + 1)
}

/// 组内最旧的 n 条：排序结果的尾部。ts=None 的旧名文件本就在末尾，因此最先被删。
fn oldest_entries(entries: &[Entry], n: usize) -> &[Entry] {
    &entries[entries.len().saturating_sub(n)..]
}

/// 将释放的 hop 段：主端口 + 99 个跳跃端口（与 `release_hop_ports` 的区间一致）。
fn hop_ranges(ports: &[u16]) -> String {
    if ports.is_empty() {
        return "—".to_string();
    }
    ports
        .iter()
        .map(|p| format!("{p}–{}", p + 99))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 名字已不在当前列表：只报一条提示，绝不回退去删别的文件。
async fn answer_del_not_found(event: &CallbackEvent) -> HandlerResult {
    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.del_not_found").into_owned()),
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_cfg_del_select(event: &CallbackEvent) -> HandlerResult {
    let entries = list_entries().await;
    let text = if entries.is_empty() {
        t!("xray.del_nonexist").into_owned()
    } else {
        t!("xray.group_title").into_owned()
    };
    let groups = config_browser::group_entries(entries);

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text,
                markup: Some(Markup {
                    buttons: group_rows(&groups),
                }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

/// `xd:{group}`：进组即第 1 页，交给 `xp:` 一处渲染。
async fn handle_cfg_group_enter(event: &CallbackEvent) -> HandlerResult {
    let Some((group, page)) = parse_group_page(event.data.as_str()) else {
        return answer_del_not_found(event).await;
    };
    Ok(HandlerAction::Redirect(format!(
        "xp:{}:{}",
        group.key(),
        page
    )))
}

async fn handle_cfg_group_page(event: &CallbackEvent) -> HandlerResult {
    let Some((group, page)) = parse_group_page(event.data.as_str()) else {
        return answer_del_not_found(event).await;
    };
    let Some(bucket) = load_group(group).await else {
        return answer_del_not_found(event).await;
    };

    let paged = config_browser::paginate(&bucket, page);
    if paged.page != page {
        // 页码越界（别人删过 / 手改回调）：收敛到末页并说明，避免「点了没反应」。
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.page_overflow").into_owned()),
            )
            .await?;
    }

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.page_title",
                    "0" => group_display_name(group),
                    "1" => paged.page.to_string(),
                    "2" => paged.total_pages.to_string(),
                    "3" => bucket.len().to_string()
                )
                .into_owned(),
                markup: Some(Markup {
                    buttons: page_rows(group, &paged, bucket.len()),
                }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

/// `xf:{name}`：确认页把代价摊开——标签、完整文件名、端口、将释放的 hop 段。
async fn handle_cfg_del_file(event: &CallbackEvent) -> HandlerResult {
    let Some(name) = parse_file_callback(event.data.as_str(), "xf:") else {
        return answer_del_not_found(event).await;
    };
    let entries = list_entries().await;
    let Some(entry) = resolve_entry(&entries, name) else {
        return answer_del_not_found(event).await;
    };
    let group = entry.group;
    let label = entry.label.clone();
    let Some(bucket) = group_bucket(entries, group) else {
        return answer_del_not_found(event).await;
    };
    let page = entry_page(&bucket, name);

    // 端口与 hop 段直接读这一份文件：列表只带 label，不重复解析。
    let json: serde_json::Value = tokio::fs::read_to_string(config_path(name))
        .await
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    let port = json_port(&json["inbounds"][0]["port"])
        .map_or_else(|| "—".to_string(), |port| port.to_string());
    let hops = ConfigManager::extract_xray_hy2_hop_ports(&config_path(name).to_string_lossy())
        .await
        .unwrap_or_default();

    let rows = vec![
        vec![InlineButton {
            text: t!("xray.confirm_delete").into_owned(),
            data: format!("xc:{name}"),
        }],
        vec![InlineButton {
            text: t!("xray.back_to_group").into_owned(),
            data: format!("xp:{}:{}", group.key(), page),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.confirm_detail",
                    "0" => utils::escape_html(&label),
                    "1" => utils::escape_html(name),
                    "2" => port,
                    "3" => hop_ranges(&hops)
                )
                .into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

/// `xc:{name}`：删的必须是回调里那一份，且它此刻仍在列表里。
async fn handle_cfg_del_confirm(event: &CallbackEvent) -> HandlerResult {
    let Some(name) = parse_file_callback(event.data.as_str(), "xc:") else {
        return answer_del_not_found(event).await;
    };
    let entries = list_entries().await;
    let Some(entry) = resolve_entry(&entries, name) else {
        return answer_del_not_found(event).await;
    };
    let group = entry.group;
    let Some(bucket) = group_bucket(entries, group) else {
        return answer_del_not_found(event).await;
    };
    let page = entry_page(&bucket, name);

    // 走共享原语：hop 段释放与核心 reload 都在里面，自己拼 remove_file 会漏。
    let deleted = ConfigManager::delete_files_at(&[config_path(name)], None).await;
    let text = if deleted == 0 {
        t!("xray.del_nonexist").into_owned()
    } else {
        t!("xray.del_success").into_owned()
    };
    event
        .adapter
        .answer_callback(&event.target, &event.callback_id, Some(text))
        .await?;

    Ok(HandlerAction::Redirect(format!(
        "xp:{}:{}",
        group.key(),
        page
    )))
}

/// 组级删除的确认页：条数 + 时间跨度，用户才知道删的是哪一段。
async fn show_group_confirm(
    event: &CallbackEvent,
    group: ConfigGroup,
    batch: &[Entry],
    exec_data: String,
) -> HandlerResult {
    let earliest = config_browser::format_ts(batch.iter().filter_map(|e| e.ts).min());
    let latest = config_browser::format_ts(batch.iter().filter_map(|e| e.ts).max());
    let text = format!(
        "{}\n\n⏱ {} → {}",
        t!("xray.del_group_confirm",
            "0" => group_display_name(group),
            "1" => batch.len().to_string()
        ),
        earliest,
        latest
    );
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.confirm_delete").into_owned(),
            data: exec_data,
        }],
        vec![InlineButton {
            text: t!("xray.back_to_group").into_owned(),
            data: format!("xp:{}:1", group.key()),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text,
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_cfg_group_n_confirm(event: &CallbackEvent) -> HandlerResult {
    let Some((group, n)) = parse_group_n(event.data.as_str(), "xn:") else {
        return answer_del_not_found(event).await;
    };
    let Some(bucket) = load_group(group).await else {
        return answer_del_not_found(event).await;
    };
    show_group_confirm(
        event,
        group,
        oldest_entries(&bucket, n),
        format!("xny:{}:{}", group.key(), n),
    )
    .await
}

async fn handle_cfg_group_n_exec(event: &CallbackEvent) -> HandlerResult {
    let Some((group, n)) = parse_group_n(event.data.as_str(), "xny:") else {
        return answer_del_not_found(event).await;
    };
    let Some(bucket) = load_group(group).await else {
        return answer_del_not_found(event).await;
    };
    let paths: Vec<PathBuf> = oldest_entries(&bucket, n)
        .iter()
        .map(|e| config_path(&e.name))
        .collect();
    // 按钮只在整组比一页多时出现，所以删完 N 个组一定还在。
    answer_group_deleted(event, &paths, format!("xp:{}:1", group.key())).await
}

async fn handle_cfg_group_all_confirm(event: &CallbackEvent) -> HandlerResult {
    let Some(group) = parse_group_key(event.data.as_str(), "xg:") else {
        return answer_del_not_found(event).await;
    };
    let Some(bucket) = load_group(group).await else {
        return answer_del_not_found(event).await;
    };
    show_group_confirm(event, group, &bucket, format!("xgy:{}", group.key())).await
}

async fn handle_cfg_group_all_exec(event: &CallbackEvent) -> HandlerResult {
    let Some(group) = parse_group_key(event.data.as_str(), "xgy:") else {
        return answer_del_not_found(event).await;
    };
    let Some(bucket) = load_group(group).await else {
        return answer_del_not_found(event).await;
    };
    let paths: Vec<PathBuf> = bucket.iter().map(|e| config_path(&e.name)).collect();
    // 整组删完就没有组页面可回了，直接回分组屏。
    answer_group_deleted(event, &paths, "cfg_del_select".to_string()).await
}

/// 组级删除都走 `delete_files_at`：逐个释放 hop 段，最后 reload 一次。
async fn answer_group_deleted(
    event: &CallbackEvent,
    paths: &[PathBuf],
    redirect: String,
) -> HandlerResult {
    if paths.is_empty() {
        return answer_del_not_found(event).await;
    }
    let deleted = ConfigManager::delete_files_at(paths, None).await;
    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.del_success_group", "0" => deleted.to_string()).into_owned()),
        )
        .await?;
    Ok(HandlerAction::Redirect(redirect))
}

// ── batch ────────────────────────────────────────────────────────────

async fn handle_batch_init(event: &CallbackEvent) -> HandlerResult {
    if MaintenanceManager::is_reality_base_ready().await {
        show_reality_batch_prompt(&*event.adapter, &event.target, &event.msg_id, Proto::Vision)
            .await?;
    } else {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.preparing_reality").into_owned()),
            )
            .await?;
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.init_reality").into_owned(),
                    markup: None,
                },
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
    }
    Ok(HandlerAction::Done)
}

async fn handle_xhttp_batch_init(event: &CallbackEvent) -> HandlerResult {
    show_domain_choice(event, DomainFlowSource::Standalone).await?;
    Ok(HandlerAction::Done)
}

/// 只有批量备份仍让用户选 H2/H3；一键部署改为选灰云/橙云。
fn tls_alpn_flow(source: DomainFlowSource) -> Option<&'static str> {
    match source {
        DomainFlowSource::Standalone => Some("standalone"),
        _ => None,
    }
}

fn domain_source_for_flow(flow: &str) -> Option<DomainFlowSource> {
    match flow {
        "standalone" => Some(DomainFlowSource::Standalone),
        "standalone_grey" => Some(DomainFlowSource::XhttpH2Grey),
        _ => None,
    }
}

fn h3_source_for_flow(flow: &str) -> Option<DomainFlowSource> {
    match flow {
        "standalone" => Some(DomainFlowSource::XhttpH3),
        _ => None,
    }
}

/// 一键部署「有域名」后的云类型选择（灰云 / 橙云），与批量的 H2/H3 选择分开。
async fn show_one_click_cloud_choice(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.one_click_cloud_grey").into(),
                data: "u_one_click_cloud:grey".into(),
            },
            InlineButton {
                text: t!("xray.one_click_cloud_orange").into(),
                data: "u_one_click_cloud:orange".into(),
            },
        ],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "u_one_click_cloud:back".into(),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.one_click_cloud_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_one_click_cloud(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    match data.strip_prefix("u_one_click_cloud:") {
        Some("grey") => {
            event
                .adapter
                .send_message(
                    &event.target,
                    MessageContent {
                        text: t!("ops.one_click_grey_cloud_notice").into_owned(),
                        markup: None,
                    },
                )
                .await?;
            start_domain_flow(event, state, DomainFlowSource::OneClickGrey).await
        }
        Some("orange") => start_domain_flow(event, state, DomainFlowSource::OneClickOrange).await,
        Some("back") => show_domain_choice(event, DomainFlowSource::OneClick).await,
        _ => Ok(HandlerAction::Done),
    }
}

/// `u_xhttp_tls_alpn:<flow>:<h2_grey|h2|h3|menu|back>`
fn parse_tls_alpn_choice(data: &str) -> Option<(&str, &str)> {
    data.strip_prefix("u_xhttp_tls_alpn:")?.split_once(':')
}

async fn show_tls_alpn_choice(event: &CallbackEvent, flow: &str) -> HandlerResult {
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.xhttp_tls_alpn_h2_grey").into(),
                data: format!("u_xhttp_tls_alpn:{flow}:h2_grey"),
            },
            InlineButton {
                text: t!("xray.xhttp_tls_alpn_h2").into(),
                data: format!("u_xhttp_tls_alpn:{flow}:h2"),
            },
        ],
        vec![InlineButton {
            text: t!("xray.xhttp_tls_alpn_h3").into(),
            data: format!("u_xhttp_tls_alpn:{flow}:h3"),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_xhttp_tls_alpn:{flow}:back"),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.xhttp_tls_alpn_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn start_domain_flow(
    event: &CallbackEvent,
    state: &AppState,
    source: DomainFlowSource,
) -> HandlerResult {
    state
        .start_domain_input(event.target.0.clone(), source, std::time::Instant::now())
        .await;
    event
        .adapter
        .send_message(
            &event.target,
            MessageContent {
                text: t!("domain.input_prompt").into_owned(),
                markup: None,
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn show_h3_notice(event: &CallbackEvent, flow: &str) -> HandlerResult {
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.xhttp_h3_continue").into(),
            data: format!("u_xhttp_h3_begin:{flow}"),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_xhttp_tls_alpn:{flow}:menu"),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.xhttp_h3_notice", "0" => "443").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

/// 灰云 H2 ECH 前置说明：与服务端自建 ECH 密钥相关，确认后才能进入域名输入。
async fn show_h2_grey_notice(event: &CallbackEvent, flow: &str) -> HandlerResult {
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.xhttp_h3_continue").into(),
            data: format!("u_xhttp_h2_grey_begin:{flow}"),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_xhttp_tls_alpn:{flow}:menu"),
        }],
    ];
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.xhttp_h2_ech_notice").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_tls_alpn_choice(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    let Some((flow, choice)) = parse_tls_alpn_choice(data) else {
        return Ok(HandlerAction::Done);
    };
    let Some(source) = domain_source_for_flow(flow) else {
        return Ok(HandlerAction::Done);
    };
    match choice {
        "h2_grey" => show_h2_grey_notice(event, flow).await,
        "h2" => start_domain_flow(event, state, source).await,
        "h3" => show_h3_notice(event, flow).await,
        "menu" => show_tls_alpn_choice(event, flow).await,
        "back" => show_domain_choice(event, source).await,
        _ => Ok(HandlerAction::Done),
    }
}

async fn handle_xhttp_h2_grey_begin(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    let flow = data.strip_prefix("u_xhttp_h2_grey_begin:").unwrap_or("");
    let source = match flow {
        "standalone" => DomainFlowSource::XhttpH2Grey,
        "one_click" => DomainFlowSource::OneClickGrey,
        _ => return Ok(HandlerAction::Done),
    };
    start_domain_flow(event, state, source).await
}

async fn handle_xhttp_h3_begin(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    let flow = data.strip_prefix("u_xhttp_h3_begin:").unwrap_or("");
    let Some(source) = h3_source_for_flow(flow) else {
        return Ok(HandlerAction::Done);
    };
    start_domain_flow(event, state, source).await
}

async fn handle_batch_ip_init(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_batch_ip_init:";
    let proto = Proto::Vision;
    let ip_ver_code = data.strip_prefix(prefix).unwrap_or("");
    let ip_version = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s6" => IpVersion::SplitStackV6Primary,
        "s4" => IpVersion::SplitStackV4Primary,
        _ => IpVersion::IPv4,
    };
    show_reality_qty_prompt(
        &*event.adapter,
        &event.target,
        &event.msg_id,
        ip_version,
        proto,
    )
    .await?;
    Ok(HandlerAction::Done)
}

async fn handle_xhttp_batch_ip_init(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_xhttp_batch_ip_init:";
    let proto = Proto::XHTTP;
    let ip_ver_code = data.strip_prefix(prefix).unwrap_or("");
    let ip_version = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s6" => IpVersion::SplitStackV6Primary,
        "s4" => IpVersion::SplitStackV4Primary,
        _ => IpVersion::IPv4,
    };
    show_reality_qty_prompt(
        &*event.adapter,
        &event.target,
        &event.msg_id,
        ip_version,
        proto,
    )
    .await?;
    Ok(HandlerAction::Done)
}

async fn handle_batch_exec(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_batch_exec:";
    let proto = Proto::Vision;
    let parts: Vec<&str> = data
        .strip_prefix(prefix)
        .unwrap_or(data)
        .split(':')
        .collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let ip_ver_code = parts[0];
    let n: usize = parts[1].parse().unwrap_or(0);

    let ip_version = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s6" => IpVersion::SplitStackV6Primary,
        "s4" => IpVersion::SplitStackV4Primary,
        _ => IpVersion::IPv4,
    };

    if !MaintenanceManager::is_reality_base_ready().await {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.base_missing").into_owned()),
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
        return Ok(HandlerAction::Done);
    }

    let ip_str: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV6Primary => t!("xray.split_v6_up").into(),
        IpVersion::SplitStackV4Primary => t!("xray.split_v4_up").into(),
    };

    let proto_str = match proto {
        Proto::Vision => "Reality",
        Proto::XHTTP => "XHTTP",
        Proto::Kcp => "KCP",
        Proto::Hysteria2 => "Hysteria2",
        Proto::XDrive => "XDRIVE",
    };

    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(
                t!("xray.gen_progress", "0" => n, "1" => proto_str, "2" => ip_str.as_str())
                    .into_owned(),
            ),
        )
        .await?;

    let res = match proto {
        Proto::Vision => ConfigManager::batch_create_reality_vision_enhanced(n, ip_version).await,
        Proto::XHTTP => {
            ConfigManager::batch_create_xhttp_reality_enhanced(n, ip_version, true).await
        }
        Proto::Kcp => unreachable!("KCP uses separate batch handler"),
        Proto::Hysteria2 => unreachable!("Hysteria2 uses its own handler"),
        Proto::XDrive => unreachable!("XDrive uses separate handler"),
    };

    let adapter = event.adapter.clone();
    let target = event.target.clone();

    match res {
        Ok(result) => {
            let mut message_ids: Vec<String> = Vec::with_capacity(result.links.len());

            let mut combined_links = String::new();
            for link in &result.links {
                combined_links.push_str(link);
                combined_links.push_str("\n\n");
            }
            if !combined_links.is_empty() {
                match adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: combined_links,
                            markup: None,
                        },
                    )
                    .await
                {
                    Ok(msg) => message_ids.push(msg.0),
                    Err(e) => log::warn!("批量配置链接发送失败（敏感内容改投落点可能失效）: {e}"),
                }
            }

            let mut result_msg = t!(
                "xray.batch_done",
                "0" => result.created_count,
                "1" => ip_str.as_str()
            )
            .into_owned();

            if let Some(filename) = result.config_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_config_file", "0" => filename)
                ));
            }

            if let Some(backup_file) = result.backup_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_backup_file", "0" => backup_file)
                ));
            }

            match adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: result_msg,
                        markup: None,
                    },
                )
                .await
            {
                Ok(msg) => message_ids.push(msg.0),
                Err(e) => log::warn!("批量结果消息发送失败: {e}"),
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let err_msg = e.to_string();
            if err_msg.contains("未找到 Reality 配置文件") {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.master_missing").to_string(),
                            markup: None,
                        },
                    )
                    .await;
                trigger_reality_auto_init(
                    event.adapter.clone(),
                    event.target.clone(),
                    event.msg_id.clone(),
                );
            } else {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.gen_fail", "0" => err_msg).to_string(),
                            markup: None,
                        },
                    )
                    .await;
            }
        }
    }

    Ok(HandlerAction::Done)
}

async fn handle_xhttp_batch_exec(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_xhttp_batch_exec:";
    let proto = Proto::XHTTP;
    let parts: Vec<&str> = data
        .strip_prefix(prefix)
        .unwrap_or(data)
        .split(':')
        .collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let ip_ver_code = parts[0];
    let n: usize = parts[1].parse().unwrap_or(0);

    let ip_version = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s6" => IpVersion::SplitStackV6Primary,
        "s4" => IpVersion::SplitStackV4Primary,
        _ => IpVersion::IPv4,
    };

    if !MaintenanceManager::is_reality_base_ready().await {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.base_missing").into_owned()),
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
        return Ok(HandlerAction::Done);
    }

    let ip_str: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV6Primary => t!("xray.split_v6_up").into(),
        IpVersion::SplitStackV4Primary => t!("xray.split_v4_up").into(),
    };

    let proto_str = match proto {
        Proto::Vision => "Reality",
        Proto::XHTTP => "XHTTP",
        Proto::Kcp => "KCP",
        Proto::Hysteria2 => "Hysteria2",
        Proto::XDrive => "XDRIVE",
    };

    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(
                t!("xray.gen_progress", "0" => n, "1" => proto_str, "2" => ip_str.as_str())
                    .into_owned(),
            ),
        )
        .await?;

    let res = match proto {
        Proto::Vision => ConfigManager::batch_create_reality_vision_enhanced(n, ip_version).await,
        Proto::XHTTP => {
            ConfigManager::batch_create_xhttp_reality_enhanced(n, ip_version, true).await
        }
        Proto::Kcp => unreachable!("KCP uses separate batch handler"),
        Proto::Hysteria2 => unreachable!("Hysteria2 uses its own handler"),
        Proto::XDrive => unreachable!("XDrive uses separate handler"),
    };

    let adapter = event.adapter.clone();
    let target = event.target.clone();

    match res {
        Ok(result) => {
            let mut message_ids: Vec<String> = Vec::with_capacity(result.links.len());

            let mut combined_links = String::new();
            for link in &result.links {
                combined_links.push_str(link);
                combined_links.push_str("\n\n");
            }
            if !combined_links.is_empty() {
                match adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: combined_links,
                            markup: None,
                        },
                    )
                    .await
                {
                    Ok(msg) => message_ids.push(msg.0),
                    Err(e) => log::warn!("批量配置链接发送失败（敏感内容改投落点可能失效）: {e}"),
                }
            }

            let mut result_msg = t!(
                "xray.batch_done",
                "0" => result.created_count,
                "1" => ip_str.as_str()
            )
            .into_owned();

            if let Some(filename) = result.config_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_config_file", "0" => filename)
                ));
            }

            if let Some(backup_file) = result.backup_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_backup_file", "0" => backup_file)
                ));
            }

            match adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: result_msg,
                        markup: None,
                    },
                )
                .await
            {
                Ok(msg) => message_ids.push(msg.0),
                Err(e) => log::warn!("批量结果消息发送失败: {e}"),
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let err_msg = e.to_string();
            if err_msg.contains("未找到 Reality 配置文件") {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.master_missing").to_string(),
                            markup: None,
                        },
                    )
                    .await;
                trigger_reality_auto_init(
                    event.adapter.clone(),
                    event.target.clone(),
                    event.msg_id.clone(),
                );
            } else {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.gen_fail", "0" => err_msg).to_string(),
                            markup: None,
                        },
                    )
                    .await;
            }
        }
    }

    Ok(HandlerAction::Done)
}

/// Parse `u_hy2_batch_exec:<ip>:<count>:<obfs>:<hop>:<style>` callback data.
///
/// `obfs`: 0 none, 1 salamander, 2 gecko. `hop`: "0"/"1". `style`: "v2rayn"
/// selects the v2rayN link form, anything else the official form.
fn parse_hy2_exec_params(
    body: &str,
) -> Option<(
    IpVersion,
    usize,
    Option<Hysteria2ObfsType>,
    bool,
    Hy2LinkStyle,
)> {
    let parts: Vec<&str> = body.split(':').collect();
    if parts.len() != 5 {
        return None;
    }
    let ip_version = match parts[0] {
        "6" => IpVersion::IPv6,
        "4" => IpVersion::IPv4,
        _ => return None,
    };
    let count: usize = parts[1].parse().ok()?;
    let obfs = match parts[2] {
        "1" => Some(Hysteria2ObfsType::Salamander),
        "2" => Some(Hysteria2ObfsType::Gecko),
        "0" => None,
        _ => return None,
    };
    let enable_hopping = match parts[3] {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let link_style = match parts[4] {
        "v2rayn" => Hy2LinkStyle::V2rayN,
        _ => Hy2LinkStyle::Official,
    };
    Some((ip_version, count, obfs, enable_hopping, link_style))
}

async fn handle_hy2_batch_init(event: &CallbackEvent) -> HandlerResult {
    if MaintenanceManager::is_reality_base_ready().await {
        show_reality_batch_prompt(
            &*event.adapter,
            &event.target,
            &event.msg_id,
            Proto::Hysteria2,
        )
        .await?;
    } else {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.preparing_reality").into_owned()),
            )
            .await?;
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.init_reality").into_owned(),
                    markup: None,
                },
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
    }
    Ok(HandlerAction::Done)
}

async fn handle_hy2_batch_ip_init(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_hy2_batch_ip_init:";
    let proto = Proto::Hysteria2;
    let ip_ver_code = data.strip_prefix(prefix).unwrap_or("");
    let ip_version = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s6" => IpVersion::SplitStackV6Primary,
        "s4" => IpVersion::SplitStackV4Primary,
        _ => IpVersion::IPv4,
    };
    show_reality_qty_prompt(
        &*event.adapter,
        &event.target,
        &event.msg_id,
        ip_version,
        proto,
    )
    .await?;
    Ok(HandlerAction::Done)
}

/// Obfuscation choice step: `u_hy2_batch_obfs:<ip>:<count>`.
///
/// Offers none / salamander / gecko and forwards to the hop step with the
/// chosen obfs code (0/1/2). Back returns to the quantity prompt.
async fn handle_hy2_batch_obfs(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let parts: Vec<&str> = data
        .strip_prefix("u_hy2_batch_obfs:")
        .unwrap_or("")
        .split(':')
        .collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let ip_ver = parts[0];
    let count = parts[1];
    let ip_display = match ip_ver {
        "6" => "IPv6".to_string(),
        "s6" => t!("xray.split_v6_up").into_owned(),
        "s4" => t!("xray.split_v4_up").into_owned(),
        _ => "IPv4".to_string(),
    };

    let rows = vec![
        vec![InlineButton {
            text: t!("xray.hy2_obfs_none").into(),
            data: format!("u_hy2_batch_hop:{}:{}:0", ip_ver, count),
        }],
        vec![InlineButton {
            text: t!("xray.hy2_obfs_salamander").into(),
            data: format!("u_hy2_batch_hop:{}:{}:1", ip_ver, count),
        }],
        vec![InlineButton {
            text: t!("xray.hy2_obfs_gecko").into(),
            data: format!("u_hy2_batch_hop:{}:{}:2", ip_ver, count),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_hy2_batch_ip_init:{}", ip_ver),
        }],
    ];

    let title = t!(
        "xray.hy2_obfs_step_title",
        "0" => ip_display.as_str(),
        "1" => count,
        "2" => t!("xray.hy2_obfs_title")
    )
    .into_owned();

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: title,
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

/// Hop choice step: `u_hy2_batch_hop:<ip>:<count>:<obfs>`.
///
/// Shows the already-selected obfs state, offers hop off/on, and forwards to
/// dispatch with the full 5-part exec encoding. Back returns to the obfs step.
/// Exec callbacks the hop step offers: (label key, hop enabled, link style).
///
/// Extracted so the choice is testable without a live event: the previous
/// `include_str!`-based check was self-satisfying (it searched the file that
/// contained the assertion itself).
fn hy2_hop_choices() -> [(&'static str, bool, Hy2LinkStyle); 3] {
    [
        ("xray.hy2_hop_off", false, Hy2LinkStyle::Official),
        ("xray.hy2_hop_on_official", true, Hy2LinkStyle::Official),
        ("xray.hy2_hop_on_v2rayn", true, Hy2LinkStyle::V2rayN),
    ]
}

/// Build the hop-step callback data for one choice.
fn hy2_hop_exec_data(
    ip_ver: &str,
    count: &str,
    obfs_code: &str,
    hop: bool,
    style: Hy2LinkStyle,
) -> String {
    let style_code = match style {
        Hy2LinkStyle::V2rayN => "v2rayn",
        Hy2LinkStyle::Official => "official",
    };
    format!(
        "u_hy2_batch_exec:{}:{}:{}:{}:{}",
        ip_ver,
        count,
        obfs_code,
        usize::from(hop),
        style_code
    )
}

async fn handle_hy2_batch_hop(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let parts: Vec<&str> = data
        .strip_prefix("u_hy2_batch_hop:")
        .unwrap_or("")
        .split(':')
        .collect();
    if parts.len() != 3 {
        return Ok(HandlerAction::Done);
    }
    let ip_ver = parts[0];
    let count = parts[1];
    let obfs_code = parts[2];
    let ip_display = match ip_ver {
        "6" => "IPv6".to_string(),
        "s6" => t!("xray.split_v6_up").into_owned(),
        "s4" => t!("xray.split_v4_up").into_owned(),
        _ => "IPv4".to_string(),
    };
    let obfs_status = match obfs_code {
        "1" => t!("xray.hy2_obfs_salamander").to_string(),
        "2" => t!("xray.hy2_obfs_gecko").to_string(),
        _ => t!("xray.hy2_obfs_none").to_string(),
    };

    let rows: Vec<Vec<InlineButton>> = hy2_hop_choices()
        .into_iter()
        .map(|(label_key, hop, style)| {
            vec![InlineButton {
                text: t!(label_key).into(),
                data: hy2_hop_exec_data(ip_ver, count, obfs_code, hop, style),
            }]
        })
        .chain(std::iter::once(vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_hy2_batch_obfs:{}:{}", ip_ver, count),
        }]))
        .collect();

    let title = t!(
        "xray.hy2_hop_step_title",
        "0" => ip_display.as_str(),
        "1" => count,
        "2" => obfs_status.as_str(),
        "3" => t!("xray.hy2_hop_title")
    )
    .into_owned();

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: title,
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_hy2_batch_exec(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let prefix = "u_hy2_batch_exec:";
    let proto = Proto::Hysteria2;
    let Some((ip_version, n, obfs_type, enable_hopping, link_style)) =
        parse_hy2_exec_params(data.strip_prefix(prefix).unwrap_or(""))
    else {
        return Ok(HandlerAction::Done);
    };

    if !MaintenanceManager::is_reality_base_ready().await {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.base_missing").into_owned()),
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
        return Ok(HandlerAction::Done);
    }

    let ip_str: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV6Primary => t!("xray.split_v6_up").into(),
        IpVersion::SplitStackV4Primary => t!("xray.split_v4_up").into(),
    };

    let proto_str = match proto {
        Proto::Vision => "Reality",
        Proto::XHTTP => "XHTTP",
        Proto::Kcp => "KCP",
        Proto::Hysteria2 => "Hysteria2",
        Proto::XDrive => "XDRIVE",
    };

    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(
                t!("xray.gen_progress", "0" => n, "1" => proto_str, "2" => ip_str.as_str())
                    .into_owned(),
            ),
        )
        .await?;

    let res = match proto {
        Proto::Vision => ConfigManager::batch_create_reality_vision_enhanced(n, ip_version).await,
        Proto::XHTTP => {
            ConfigManager::batch_create_xhttp_reality_enhanced(n, ip_version, true).await
        }
        Proto::Kcp => unreachable!("KCP uses separate batch handler"),
        // Values come from the obfs/hop choice steps via parse_hy2_exec_params.
        Proto::Hysteria2 => {
            ConfigManager::batch_create_hysteria2_xray(
                n,
                ip_version,
                obfs_type,
                enable_hopping,
                link_style,
            )
            .await
        }
        Proto::XDrive => unreachable!("XDrive uses separate handler"),
    };

    let adapter = event.adapter.clone();
    let target = event.target.clone();

    match res {
        Ok(result) => {
            let mut message_ids: Vec<String> = Vec::with_capacity(result.links.len());

            let mut combined_links = String::new();
            for link in &result.links {
                combined_links.push_str(link);
                combined_links.push_str("\n\n");
            }
            if !combined_links.is_empty() {
                match adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: combined_links,
                            markup: None,
                        },
                    )
                    .await
                {
                    Ok(msg) => message_ids.push(msg.0),
                    Err(e) => log::warn!("批量配置链接发送失败（敏感内容改投落点可能失效）: {e}"),
                }
            }

            let mut result_msg = t!(
                "xray.batch_done",
                "0" => result.created_count,
                "1" => ip_str.as_str()
            )
            .into_owned();

            if let Some(filename) = result.config_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_config_file", "0" => filename)
                ));
            }

            if let Some(backup_file) = result.backup_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.batch_backup_file", "0" => backup_file)
                ));
            }

            match adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: result_msg,
                        markup: None,
                    },
                )
                .await
            {
                Ok(msg) => message_ids.push(msg.0),
                Err(e) => log::warn!("批量结果消息发送失败: {e}"),
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let err_msg = e.to_string();
            if err_msg.contains("未找到 Reality 配置文件") {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.master_missing").to_string(),
                            markup: None,
                        },
                    )
                    .await;
                trigger_reality_auto_init(
                    event.adapter.clone(),
                    event.target.clone(),
                    event.msg_id.clone(),
                );
            } else {
                let _ = adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: t!("xray.gen_fail", "0" => err_msg).to_string(),
                            markup: None,
                        },
                    )
                    .await;
            }
        }
    }

    Ok(HandlerAction::Done)
}

// ── batch (KCP) ──────────────────────────────────────────────────────

async fn handle_kcp_init(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![
            InlineButton {
                text: t!("xray.kcp_cat_enc").into(),
                data: "u_kcp_cat:enc".into(),
            },
            InlineButton {
                text: t!("xray.kcp_cat_obf").into(),
                data: "u_kcp_cat:obf".into(),
            },
        ],
        vec![
            InlineButton {
                text: t!("xray.kcp_cat_dis").into(),
                data: "u_kcp_cat:dis".into(),
            },
            InlineButton {
                text: t!("xray.kcp_cat_ext").into(),
                data: "u_kcp_cat:ext".into(),
            },
        ],
        vec![InlineButton {
            text: t!("xray.kcp_xdns_btn").into(),
            data: "u_xdns_init".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "m_xray_mgmt".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.kcp_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

// ── XDNS（独立节点流程：自有域名 + NS 委派 + UDP 53） ──────────────────

async fn handle_xdns_init(event: &CallbackEvent) -> HandlerResult {
    let rows = vec![
        vec![InlineButton {
            text: t!("xray.xdns_begin_btn").into(),
            data: "u_xdns_begin".into(),
        }],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: "u_kcp_init".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.xdns_title").into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_xdns_begin(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    state
        .start_domain_input(
            event.target.0.clone(),
            DomainFlowSource::Xdns,
            std::time::Instant::now(),
        )
        .await;
    // 域名提示 + 多域名提示拼成一条：个数上限只由 `XDNS_MAX_DOMAINS` 决定，
    // 文案里不写死数字，改常量就不用改三份 yml。
    let text = format!(
        "{}\n{}",
        t!("xray.xdns_domain_prompt"),
        t!("xray.xdns_multi_domain_hint", "0" => XDNS_MAX_DOMAINS.to_string())
    );
    event
        .adapter
        .send_message(&event.target, MessageContent { text, markup: None })
        .await?;
    Ok(HandlerAction::Done)
}

async fn handle_xdns_resolver(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    let flow = state.domain_input_snapshot(&event.target.0).await;
    // 先判定再消费：非法回调码不该把用户已经输好的域名状态弄丢。
    let Some((domains, resolver)) = xdns_ready_target(flow.as_ref(), data) else {
        return Ok(HandlerAction::Done);
    };
    state.take_domain_input(&event.target.0).await;

    let adapter = event.adapter.clone();
    let target = event.target.clone();
    tokio::spawn(async move {
        if let Err(e) = run_standalone_xdns(domains, resolver, adapter, target).await {
            log::error!("run_standalone_xdns failed: {}", e);
        }
    });

    Ok(HandlerAction::Done)
}

/// 「返回」：丢掉解析器选择会话再回 KCP 菜单。
///
/// 不直接复用 `u_kcp_init`：那样会把会话留在 `AwaitXdnsResolver`，
/// 用户回到菜单后随便发条消息都会被吞掉，直到 120 秒超时。
async fn handle_xdns_cancel(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    state.take_domain_input(&event.target.0).await;
    handle_kcp_init(event).await
}

async fn handle_kcp_cat(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let cat_code = data.strip_prefix("u_kcp_cat:").unwrap_or("enc");
    let cat_name = KcpMask::category_from_code(cat_code).unwrap_or("unknown");

    let variants = KcpMask::variants_by_category(cat_code);
    let mut rows: Vec<Vec<InlineButton>> = Vec::with_capacity(variants.len());

    for mask in &variants {
        rows.push(vec![InlineButton {
            text: format!("✅ {}", mask.display_name()),
            data: format!("u_kcp_add:{}", mask.code()),
        }]);
    }

    rows.push(vec![InlineButton {
        text: t!("xray.kcp_back_cat").into(),
        data: "u_kcp_init".into(),
    }]);

    let mask_list: String = variants
        .iter()
        .map(|m| format!("<b>{}</b>\n{}", m.display_name(), m.brief()))
        .collect::<Vec<_>>()
        .join("\n\n");

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: format!(
                    "{}\n\n{}",
                    t!("xray.kcp_select_mask", "0" => cat_name),
                    mask_list
                ),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_add(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let code = data.strip_prefix("u_kcp_add:").unwrap_or("ml");
    if code == "rl" {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.kcp_realm_note").into_owned()),
            )
            .await?;
        let m = KcpMask::from_code(code).unwrap();
        let stack_display = format!("1️⃣ {}", m.display_name());
        let rows = vec![
            vec![InlineButton {
                text: t!("xray.kcp_add_more").into(),
                data: format!("u_kcp_more:{}", code),
            }],
            vec![InlineButton {
                text: t!("xray.kcp_done_btn").into(),
                data: format!("u_kcp_done:{}", code),
            }],
            vec![InlineButton {
                text: t!("xray.kcp_clear_btn").into(),
                data: "u_kcp_init".into(),
            }],
        ];
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: format!(
                        "{}\n\n{}",
                        t!("xray.kcp_stack_more", "0" => stack_display),
                        t!("xray.kcp_realm_note")
                    ),
                    markup: Some(Markup { buttons: rows }),
                },
            )
            .await?;
        return Ok(HandlerAction::Done);
    }
    if let Some(m) = KcpMask::from_code(code) {
        if let Err(e) = m.is_compatible_with(&[]) {
            event
                .adapter
                .answer_callback(&event.target, &event.callback_id, Some(format!("❌ {}", e)))
                .await?;
            return Ok(HandlerAction::Done);
        }
        let stack_display = format!("1️⃣ {}", m.display_name());
        let rows = vec![
            vec![InlineButton {
                text: t!("xray.kcp_add_more").into(),
                data: format!("u_kcp_more:{}", code),
            }],
            vec![InlineButton {
                text: t!("xray.kcp_done_btn").into(),
                data: format!("u_kcp_done:{}", code),
            }],
            vec![InlineButton {
                text: t!("xray.kcp_clear_btn").into(),
                data: "u_kcp_init".into(),
            }],
        ];
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.kcp_stack_more", "0" => stack_display).into_owned(),
                    markup: Some(Markup { buttons: rows }),
                },
            )
            .await?;
    }

    Ok(HandlerAction::Done)
}

async fn handle_kcp_more(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let existing = data.strip_prefix("u_kcp_more:").unwrap_or("");
    let existing_codes: Vec<&str> = existing.split(',').collect();

    let stack_display: Vec<String> = existing_codes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let m = KcpMask::from_code(c);
            format!("{}️⃣ {}", i + 1, m.map(|m| m.display_name()).unwrap_or("???"))
        })
        .collect();

    let mut rows: Vec<Vec<InlineButton>> = Vec::new();

    let current_masks: Vec<KcpMask> = existing_codes
        .iter()
        .filter(|c| !c.is_empty())
        .filter_map(|c| KcpMask::from_code(c))
        .collect();

    let has_sudoku = current_masks.iter().any(|m| m.is_sudoku());
    let has_encryption = current_masks.iter().any(|m| m.is_encryption());

    let cat_counts = [
        (
            "enc",
            "🔐 Encryption",
            KcpMask::variants_by_category("enc").len(),
        ),
        (
            "obf",
            "🌀 Obfuscation",
            KcpMask::variants_by_category("obf").len(),
        ),
        (
            "ext",
            "⚡ Extension",
            KcpMask::variants_by_category("ext").len(),
        ),
    ];

    for (code, name, total) in &cat_counts {
        let added_count = existing_codes
            .iter()
            .filter(|ec| {
                KcpMask::from_code(ec)
                    .map(|m| m.category_code() == *code)
                    .unwrap_or(false)
            })
            .count();
        let remaining = total - added_count;

        let disabled_reason = match *code {
            "enc" if has_encryption => Some("added"),
            "obf" if has_sudoku => Some("sudoku added"),
            _ => None,
        };

        if let Some(reason) = disabled_reason {
            rows.push(vec![InlineButton {
                text: format!("⛔ {} ({})", name, reason),
                data: "noop".into(),
            }]);
        } else if remaining > 0 {
            if rows.is_empty() || rows.last().unwrap().len() >= 2 {
                rows.push(Vec::new());
            }
            rows.last_mut().unwrap().push(InlineButton {
                text: format!("{} ({})", name, remaining),
                data: format!("u_kcp_mcat:{}:{}", existing, code),
            });
        } else {
            rows.push(vec![InlineButton {
                text: format!("⛔ {} (max reached)", name),
                data: "noop".into(),
            }]);
        }
    }

    rows.push(vec![InlineButton {
        text: t!("xray.kcp_done_btn").into(),
        data: format!("u_kcp_done:{}", existing),
    }]);
    rows.push(vec![InlineButton {
        text: t!("xray.kcp_clear_btn").into(),
        data: "u_kcp_init".into(),
    }]);

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!(
                    "xray.kcp_select_cat_stack",
                    "0" => stack_display.join("\n"),
                    "1" => existing_codes.len()
                )
                .into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_mcat(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let rest = data.strip_prefix("u_kcp_mcat:").unwrap_or("");
    let parts: Vec<&str> = rest.splitn(2, ':').collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let existing = parts[0];
    let cat_code = parts[1];
    let existing_codes: Vec<&str> = existing.split(',').collect();
    let cat_name = KcpMask::category_from_code(cat_code).unwrap_or("unknown");

    let variants = KcpMask::variants_by_category(cat_code);

    let current_masks: Vec<KcpMask> = existing_codes
        .iter()
        .filter(|c| !c.is_empty())
        .filter_map(|c| KcpMask::from_code(c))
        .collect();

    let stack_display: Vec<String> = existing_codes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let m = KcpMask::from_code(c);
            format!("{}️⃣ {}", i + 1, m.map(|m| m.display_name()).unwrap_or("???"))
        })
        .collect();

    let mut rows: Vec<Vec<InlineButton>> = Vec::with_capacity(variants.len());

    for mask in &variants {
        let code = mask.code();
        if existing_codes.contains(&code) {
            rows.push(vec![InlineButton {
                text: format!("☑️ {}", mask.display_name()),
                data: "noop".into(),
            }]);
        } else {
            match mask.is_compatible_with(&current_masks) {
                Ok(()) => {
                    rows.push(vec![InlineButton {
                        text: format!("✅ {}", mask.display_name()),
                        data: format!("u_kcp_push:{}:{}", existing, code),
                    }]);
                }
                Err(e) => {
                    rows.push(vec![InlineButton {
                        text: format!("⛔ {} ({})", mask.display_name(), e),
                        data: format!("noop:⛔:{}", code),
                    }]);
                }
            }
        }
    }

    rows.push(vec![InlineButton {
        text: t!("xray.kcp_back_cat").into(),
        data: format!("u_kcp_more:{}", existing),
    }]);
    rows.push(vec![InlineButton {
        text: t!("xray.kcp_done_btn").into(),
        data: format!("u_kcp_done:{}", existing),
    }]);
    rows.push(vec![InlineButton {
        text: t!("xray.kcp_clear_btn").into(),
        data: "u_kcp_init".into(),
    }]);

    let mask_list: String = variants
        .iter()
        .map(|m| format!("<b>{}</b>\n{}", m.display_name(), m.brief()))
        .collect::<Vec<_>>()
        .join("\n\n");

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: format!(
                    "{}\n{}\n\n{}\n\n{}",
                    t!("xray.kcp_current_stack"),
                    stack_display.join("\n"),
                    t!("xray.kcp_select_mask", "0" => cat_name),
                    mask_list
                ),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_push(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let rest = data.strip_prefix("u_kcp_push:").unwrap_or("");
    let parts: Vec<&str> = rest.splitn(2, ':').collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let existing = parts[0];
    let new_code = parts[1];

    let existing_codes: Vec<&str> = if existing.is_empty() {
        vec![]
    } else {
        existing.split(',').collect()
    };

    let current_masks: Vec<KcpMask> = existing_codes
        .iter()
        .filter(|c| !c.is_empty())
        .filter_map(|c| KcpMask::from_code(c))
        .collect();

    let new_mask = match KcpMask::from_code(new_code) {
        Some(m) => m,
        None => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.kcp_unknown_type").into_owned()),
                )
                .await?;
            return Ok(HandlerAction::Done);
        }
    };

    if let Err(e) = new_mask.is_compatible_with(&current_masks) {
        event
            .adapter
            .answer_callback(&event.target, &event.callback_id, Some(format!("❌ {}", e)))
            .await?;
        return Ok(HandlerAction::Done);
    }

    let new_stack = if existing.is_empty() {
        new_code.to_string()
    } else {
        format!("{},{}", existing, new_code)
    };
    let codes: Vec<&str> = new_stack.split(',').collect();

    let stack_display: Vec<String> = codes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let m = KcpMask::from_code(c);
            format!("{}️⃣ {}", i + 1, m.map(|m| m.display_name()).unwrap_or("???"))
        })
        .collect();

    let rows = vec![
        vec![InlineButton {
            text: t!("xray.kcp_add_more").into(),
            data: format!("u_kcp_more:{}", new_stack),
        }],
        vec![InlineButton {
            text: t!("xray.kcp_done_btn").into(),
            data: format!("u_kcp_done:{}", new_stack),
        }],
        vec![InlineButton {
            text: t!("xray.kcp_clear_btn").into(),
            data: "u_kcp_init".into(),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!("xray.kcp_stack_more", "0" => stack_display.join("\n")).into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_done(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let mask_codes_str = data.strip_prefix("u_kcp_done:").unwrap_or("");
    let codes: Vec<&str> = mask_codes_str.split(',').collect();

    if codes.is_empty() {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.kcp_min_one").into_owned()),
            )
            .await?;
        return Ok(HandlerAction::Done);
    }

    let masks: Vec<KcpMask> = codes.iter().filter_map(|c| KcpMask::from_code(c)).collect();

    let ordered = KcpMask::canonical_order(&masks);

    if let Err(e) = KcpMask::validate_stack(&ordered) {
        event
            .adapter
            .answer_callback(&event.target, &event.callback_id, Some(format!("❌ {}", e)))
            .await?;
        return Ok(HandlerAction::Done);
    }

    let warnings = KcpMask::get_stack_warnings(&ordered);
    let stack_display: Vec<String> = ordered
        .iter()
        .map(|m| m.display_name().to_string())
        .collect();

    let ordered_codes: Vec<String> = ordered.iter().map(|m| m.code().to_string()).collect();
    let ordered_str = ordered_codes.join(",");

    let has_ipv6 = SystemMonitor::get_public_ipv6().await.is_ok();
    let mut rows = vec![vec![InlineButton {
        text: "🌐 IPv4 (0.0.0.0)".into(),
        data: format!("u_kcp_ip:{}:4", ordered_str),
    }]];
    if has_ipv6 {
        rows[0].push(InlineButton {
            text: "🌐 IPv6 (::)".into(),
            data: format!("u_kcp_ip:{}:6", ordered_str),
        });
    }
    rows.push(vec![InlineButton {
        text: t!("xray.dual_v4").into(),
        data: format!("u_kcp_ip:{}:s4", ordered_str),
    }]);
    rows.push(vec![InlineButton {
        text: t!("xray.dual_v6").into(),
        data: format!("u_kcp_ip:{}:s6", ordered_str),
    }]);
    rows.push(vec![InlineButton {
        text: t!("menu.back").into(),
        data: format!("u_kcp_more:{}", mask_codes_str),
    }]);

    let warning_text = if warnings.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", warnings.join("\n"))
    };

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!(
                    "xray.kcp_stack_config",
                    "0" => stack_display.join(" → "),
                    "1" => warning_text,
                    "2" => t!("xray.batch_step_ip")
                )
                .into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_ip(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let rest = data.strip_prefix("u_kcp_ip:").unwrap_or("");
    let last_colon = rest.rfind(':').unwrap_or(rest.len());
    let mask_codes_str = &rest[..last_colon];
    let ip_ver_code = &rest[last_colon + 1..];
    let codes: Vec<&str> = mask_codes_str.split(',').collect();

    let ip_version: IpVersion = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s4" => IpVersion::SplitStackV4Primary,
        "s6" => IpVersion::SplitStackV6Primary,
        _ => IpVersion::IPv4,
    };
    let ip_display: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV4Primary => t!("xray.dual_v4").into(),
        IpVersion::SplitStackV6Primary => t!("xray.dual_v6").into(),
    };

    let stack_display: Vec<String> = codes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let m = KcpMask::from_code(c);
            format!("{}️⃣ {}", i + 1, m.map(|m| m.display_name()).unwrap_or("???"))
        })
        .collect();

    let rows = vec![
        vec![
            InlineButton {
                text: "1".into(),
                data: format!("u_kcp_ok:{}:{}:1", mask_codes_str, ip_ver_code),
            },
            InlineButton {
                text: "3".into(),
                data: format!("u_kcp_ok:{}:{}:3", mask_codes_str, ip_ver_code),
            },
            InlineButton {
                text: "5".into(),
                data: format!("u_kcp_ok:{}:{}:5", mask_codes_str, ip_ver_code),
            },
        ],
        vec![
            InlineButton {
                text: "10".into(),
                data: format!("u_kcp_ok:{}:{}:10", mask_codes_str, ip_ver_code),
            },
            InlineButton {
                text: "20".into(),
                data: format!("u_kcp_ok:{}:{}:20", mask_codes_str, ip_ver_code),
            },
            InlineButton {
                text: "50".into(),
                data: format!("u_kcp_ok:{}:{}:50", mask_codes_str, ip_ver_code),
            },
        ],
        vec![InlineButton {
            text: t!("menu.back").into(),
            data: format!("u_kcp_done:{}", mask_codes_str),
        }],
    ];

    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!(
                    "xray.kcp_batch_title",
                    "0" => stack_display.join("\n"),
                    "1" => ip_display,
                    "2" => "⬇️ <b>Please select quantity:</b>"
                )
                .into_owned(),
                markup: Some(Markup { buttons: rows }),
            },
        )
        .await?;

    Ok(HandlerAction::Done)
}

async fn handle_kcp_ok(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let rest = data.strip_prefix("u_kcp_ok:").unwrap_or("");
    let parts: Vec<&str> = rest.rsplitn(2, ':').collect();
    if parts.len() != 2 {
        return Ok(HandlerAction::Done);
    }
    let n: usize = parts[0].parse().unwrap_or(0);
    let remaining = parts[1];
    let last_colon = remaining.rfind(':').unwrap_or(remaining.len());
    let mask_codes_str = &remaining[..last_colon];
    let ip_ver_code = &remaining[last_colon + 1..];

    let ip_version: IpVersion = match ip_ver_code {
        "6" => IpVersion::IPv6,
        "s4" => IpVersion::SplitStackV4Primary,
        "s6" => IpVersion::SplitStackV6Primary,
        _ => IpVersion::IPv4,
    };
    let ip_str: String = match ip_version {
        IpVersion::IPv4 => "IPv4".into(),
        IpVersion::IPv6 => "IPv6".into(),
        IpVersion::SplitStackV4Primary => t!("xray.dual_v4").into(),
        IpVersion::SplitStackV6Primary => t!("xray.dual_v6").into(),
    };

    let mask_codes: Vec<&str> = mask_codes_str.split(',').collect();

    let mask_names: Vec<&str> = mask_codes
        .iter()
        .filter_map(|c| KcpMask::from_code(c).map(|m| m.display_name()))
        .collect();
    let mask_label = mask_names.join("+");

    event
        .adapter
        .answer_callback(
            &event.target,
            &event.callback_id,
            Some(t!("xray.gen_kcp_progress", "0" => n).into_owned()),
        )
        .await?;

    let res = ConfigManager::batch_create_kcp(n, ip_version, &mask_codes).await;

    let adapter = event.adapter.clone();
    let target = event.target.clone();

    match res {
        Ok(result) => {
            let mut message_ids: Vec<String> = Vec::with_capacity(result.links.len());

            let mut combined_links = String::new();
            for link in &result.links {
                combined_links.push_str(link);
                combined_links.push_str("\n\n");
            }
            if !combined_links.is_empty() {
                match adapter
                    .send_message(
                        &target,
                        MessageContent {
                            text: combined_links,
                            markup: None,
                        },
                    )
                    .await
                {
                    Ok(msg) => message_ids.push(msg.0),
                    Err(e) => log::warn!("批量配置链接发送失败（敏感内容改投落点可能失效）: {e}"),
                }
            }

            let mut result_msg = t!(
                "xray.kcp_batch_done",
                "0" => result.created_count,
                "1" => ip_str.as_str(),
                "2" => mask_label
            )
            .into_owned();

            if let Some(filename) = result.config_file {
                result_msg.push_str(&format!(
                    "\n\n{}",
                    t!("xray.kcp_config_file", "0" => filename)
                ));
            }

            match adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: result_msg,
                        markup: None,
                    },
                )
                .await
            {
                Ok(msg) => message_ids.push(msg.0),
                Err(e) => log::warn!("批量结果消息发送失败: {e}"),
            }

            let adapter_clone = adapter.clone();
            let target_clone = target.clone();
            tokio::spawn(async move {
                sleep(Duration::from_secs(60)).await;
                for id_str in message_ids {
                    let mid = MessageId(id_str);
                    if let Err(e) = adapter_clone.delete_message(&target_clone, &mid).await {
                        log::warn!("删除消息失败: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            let _ = adapter
                .send_message(
                    &target,
                    MessageContent {
                        text: t!("xray.gen_fail", "0" => e).to_string(),
                        markup: None,
                    },
                )
                .await;
        }
    }

    Ok(HandlerAction::Done)
}

// ── batch (user list/delete) ─────────────────────────────────────────

async fn handle_user_list(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let idx: usize = data
        .strip_prefix("u_l:")
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    let inbounds = ConfigManager::list_all_inbound_files()
        .await
        .unwrap_or_default();
    if let Err(e) = utils::validate_idx(idx, inbounds.len(), &t!("xray.user_label")) {
        event
            .adapter
            .answer_callback(&event.target, &event.callback_id, Some(format!("❌ {}", e)))
            .await?;
        return Ok(HandlerAction::Done);
    }
    if let Some(path) = inbounds.get(idx) {
        let clients = ConfigManager::get_clients_from_config(path)
            .await
            .unwrap_or_default();
        let mut rows = Vec::new();
        for client in clients {
            let email = client["email"]
                .as_str()
                .or(client["name"].as_str())
                .unwrap_or("Unknown");
            rows.push(vec![InlineButton {
                text: format!("👤 {}", email),
                data: format!("u_d:{}:{}", idx, email),
            }]);
        }
        rows.push(vec![InlineButton {
            text: t!("menu.back_user").into(),
            data: "m_usr".into(),
        }]);
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!(
                        "xray.user_list_title",
                        "0" => path.split('/').next_back().unwrap_or("Unknown")
                    )
                    .into_owned(),
                    markup: Some(Markup { buttons: rows }),
                },
            )
            .await?;
    }

    Ok(HandlerAction::Done)
}

async fn handle_user_del(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let parts: Vec<&str> = data
        .strip_prefix("u_d:")
        .unwrap_or(data)
        .split(':')
        .collect();
    if parts.len() == 2 {
        let idx: usize = parts[0].parse().unwrap_or(0);
        let email = parts[1];
        let inbounds = ConfigManager::list_all_inbound_files()
            .await
            .unwrap_or_default();

        if inbounds.get(idx).is_some() {
            let rows = vec![
                vec![InlineButton {
                    text: "⚠️ Confirm Delete".into(),
                    data: format!("u_d_confirm:{}:{}", idx, email),
                }],
                vec![InlineButton {
                    text: t!("menu.back").into(),
                    data: format!("u_l:{}", idx),
                }],
            ];
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!(
                            "xray.user_del_confirm",
                            "0" => utils::escape_html(email)
                        )
                        .into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;
        } else {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("xray.user_cfg_not_found").into_owned()),
                )
                .await?;
        }
    }

    Ok(HandlerAction::Done)
}

async fn handle_user_del_confirm(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();
    let parts: Vec<&str> = data
        .strip_prefix("u_d_confirm:")
        .unwrap_or(data)
        .split(':')
        .collect();
    if parts.len() == 2 {
        let email = parts[1];
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.user_del_not_supported", "0" => email).into_owned()),
            )
            .await?;
    }

    Ok(HandlerAction::Done)
}

// ── Main dispatch ─────────────────────────────────────────────────────

pub async fn handle(event: &CallbackEvent, state: &AppState) -> HandlerResult {
    let data = event.data.as_str();
    match data {
        "m_xray_mgmt" => handle_mgmt(event).await,
        "m_batch_menu" => handle_batch_menu(event).await,
        "noop" => {
            event
                .adapter
                .answer_callback(&event.target, &event.callback_id, None)
                .await?;
            Ok(HandlerAction::Done)
        }
        "u_xdrive_menu" => handle_xdrive_menu(event).await,
        "u_xdrive_cancel" => handle_xdrive_cancel(event, state).await,
        d if d.starts_with("u_xdrive_p:") => {
            let provider = d.strip_prefix("u_xdrive_p:").unwrap_or("r2");
            handle_xdrive_provider_prompt(event, state, provider).await
        }
        d if d.starts_with("u_xdrive_r:") => {
            let region = d.strip_prefix("u_xdrive_r:").unwrap_or("menu");
            if region == "menu" {
                handle_xdrive_menu(event).await
            } else {
                handle_xdrive_region_submenu(event, region).await
            }
        }
        "m_pq_mgmt" => handle_pq_mgmt(event).await,
        "m_pq_del" => handle_pq_del(event).await,
        "m_pq_init" => handle_pq_init(event).await,

        "m_del_cfg" => handle_del_cfg(event).await,
        d if d.starts_with("cfg_filter:") => handle_cfg_filter(event).await,
        d if d == "cfg_del_all_confirm" || d.starts_with("cfg_del_all_confirm:") => {
            handle_cfg_del_all_confirm(event).await
        }
        d if d == "cfg_del_all_exec" || d.starts_with("cfg_del_all_exec:") => {
            handle_cfg_del_all_exec(event).await
        }

        d if d == "cfg_del_count" || d.starts_with("cfg_del_count:") => {
            handle_cfg_del_count(event).await
        }
        d if d.starts_with("cfg_del_exec_count:") => handle_cfg_del_exec_count(event).await,

        d if d == "cfg_del_select" || d.starts_with("cfg_del_select:") => {
            handle_cfg_del_select(event).await
        }
        d if d.starts_with("xd:") => handle_cfg_group_enter(event).await,
        d if d.starts_with("xp:") => handle_cfg_group_page(event).await,
        d if d.starts_with("xf:") => handle_cfg_del_file(event).await,
        d if d.starts_with("xc:") => handle_cfg_del_confirm(event).await,
        d if d.starts_with("xn:") => handle_cfg_group_n_confirm(event).await,
        d if d.starts_with("xny:") => handle_cfg_group_n_exec(event).await,
        d if d.starts_with("xg:") => handle_cfg_group_all_confirm(event).await,
        d if d.starts_with("xgy:") => handle_cfg_group_all_exec(event).await,

        "a_inst_base" | "u_batch_init" => handle_batch_init(event).await,
        d if d.starts_with("u_batch_ip_init:") => handle_batch_ip_init(event).await,
        d if d.starts_with("u_batch_exec:") => handle_batch_exec(event).await,
        "u_xhttp_batch_init" => handle_xhttp_batch_init(event).await,
        d if d.starts_with("u_xhttp_tls_alpn:") => handle_tls_alpn_choice(event, state, d).await,
        d if d.starts_with("u_xhttp_h2_grey_begin:") => {
            handle_xhttp_h2_grey_begin(event, state, d).await
        }
        d if d.starts_with("u_xhttp_h3_begin:") => handle_xhttp_h3_begin(event, state, d).await,
        d if d.starts_with("u_one_click_cloud:") => handle_one_click_cloud(event, state, d).await,
        d if d.starts_with("u_xhttp_batch_ip_init:") => handle_xhttp_batch_ip_init(event).await,
        d if d.starts_with("u_xhttp_batch_exec:") => handle_xhttp_batch_exec(event).await,
        "u_hy2_batch_init" => handle_hy2_batch_init(event).await,
        d if d.starts_with("u_hy2_batch_ip_init:") => handle_hy2_batch_ip_init(event).await,
        d if d.starts_with("u_hy2_batch_obfs:") => handle_hy2_batch_obfs(event).await,
        d if d.starts_with("u_hy2_batch_hop:") => handle_hy2_batch_hop(event).await,
        d if d.starts_with("u_hy2_batch_exec:") => handle_hy2_batch_exec(event).await,
        "u_kcp_init" => handle_kcp_init(event).await,
        "u_xdns_init" => handle_xdns_init(event).await,
        "u_xdns_begin" => handle_xdns_begin(event, state).await,
        "u_xdns_cancel" => handle_xdns_cancel(event, state).await,
        d if d.starts_with("u_xdns_resolver:") => handle_xdns_resolver(event, state, d).await,
        d if d.starts_with("u_kcp_cat:") => handle_kcp_cat(event).await,
        d if d.starts_with("u_kcp_add:") => handle_kcp_add(event).await,
        d if d.starts_with("u_kcp_more:") => handle_kcp_more(event).await,
        d if d.starts_with("u_kcp_mcat:") => handle_kcp_mcat(event).await,
        d if d.starts_with("u_kcp_push:") => handle_kcp_push(event).await,
        d if d.starts_with("u_kcp_done:") => handle_kcp_done(event).await,
        d if d.starts_with("u_kcp_ip:") => handle_kcp_ip(event).await,
        d if d.starts_with("u_kcp_ok:") => handle_kcp_ok(event).await,
        d if d.starts_with("u_l:") => handle_user_list(event).await,
        d if d.starts_with("u_d:") => handle_user_del(event).await,
        d if d.starts_with("u_d_confirm:") => handle_user_del_confirm(event).await,

        "m_routing" => handle_routing_menu(event).await,
        "m_routing_custom" => handle_routing_custom_menu(event).await,
        "routing_custom_list" => handle_routing_custom_list(event).await,
        "routing_custom_add" => handle_routing_custom_add(event, state).await,
        "routing_custom_check" => handle_routing_custom_check(event, state).await,
        d if d.starts_with("routing_custom_del:") => handle_routing_custom_del(event).await,
        d if d.starts_with("routing_toggle:") => handle_routing_toggle(event).await,

        d if d.starts_with("xhttp_domain_yes:") => handle_domain_yes(event, state, d).await,
        d if d.starts_with("xhttp_domain_no:") => handle_domain_no(event, d).await,
        d if d.starts_with("xhttp_domain_provider:") => {
            handle_domain_provider(event, state, d).await
        }

        _ => Ok(HandlerAction::Done),
    }
}

async fn handle_domain_yes(event: &CallbackEvent, state: &AppState, data: &str) -> HandlerResult {
    let Some(source) = parse_domain_source(data) else {
        return Ok(HandlerAction::Done);
    };
    // 批量备份选 H2/H3；一键部署选灰云/橙云。
    if let Some(flow) = tls_alpn_flow(source) {
        return show_tls_alpn_choice(event, flow).await;
    }
    if source == DomainFlowSource::OneClick {
        return show_one_click_cloud_choice(event).await;
    }
    start_domain_flow(event, state, source).await
}

async fn handle_domain_no(event: &CallbackEvent, data: &str) -> HandlerResult {
    if let Some(mode) = one_click_domain_no_mode(data) {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("ops.deploy_start").into_owned()),
            )
            .await?;
        let event = CallbackEvent {
            adapter: event.adapter.clone(),
            target: event.target.clone(),
            user_id: event.user_id.clone(),
            msg_id: event.msg_id.clone(),
            data: "a_one_click_reality".into(),
            callback_id: event.callback_id.clone(),
            session_timeout_secs: event.session_timeout_secs,
        };
        tokio::spawn(async move {
            if let Err(e) = crate::shared::handlers::ops::run_one_click(
                event,
                (),
                mode,
                crate::shared::handlers::ops::OneClickTlsPlan::OrangeH2,
            )
            .await
            {
                log::error!("run_one_click Reality failed: {}", e);
            }
        });
        return Ok(HandlerAction::Done);
    }

    if MaintenanceManager::is_reality_base_ready().await {
        show_reality_batch_prompt(&*event.adapter, &event.target, &event.msg_id, Proto::XHTTP)
            .await?;
    } else {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("xray.preparing_reality").into_owned()),
            )
            .await?;
        event
            .adapter
            .edit_message(
                &event.target,
                &event.msg_id,
                MessageContent {
                    text: t!("xray.init_reality").into_owned(),
                    markup: None,
                },
            )
            .await?;
        trigger_reality_auto_init(
            event.adapter.clone(),
            event.target.clone(),
            event.msg_id.clone(),
        );
    }
    Ok(HandlerAction::Done)
}

async fn handle_domain_provider(
    event: &CallbackEvent,
    state: &AppState,
    data: &str,
) -> HandlerResult {
    let provider = parse_provider_callback(data);
    if provider.is_none() {
        return Ok(HandlerAction::Done);
    }
    let provider = provider.unwrap();
    let target_str = &event.target.0;
    let transitioned = state
        .transition_domain_input(
            target_str,
            crate::core::types::DomainInputStep::AwaitProvider,
            crate::core::types::DomainInputStep::AwaitCredentials(provider),
            None,
        )
        .await;
    if !transitioned {
        event
            .adapter
            .answer_callback(
                &event.target,
                &event.callback_id,
                Some(t!("domain.flow_expired").into_owned()),
            )
            .await?;
        return Ok(HandlerAction::Done);
    }
    event
        .adapter
        .send_message(
            &event.target,
            MessageContent {
                text: provider_credential_guidance(provider),
                markup: None,
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::xray::routing::ROUTING_RULES;

    /// T4：序号必须按 usize 严格解析；任何非法输入都要判为非法，
    /// 绝不能默认成 0——那会把「删除第一条」变成兜底行为，造成数据事故。
    #[test]
    fn test_custom_del_idx_rejects_bad_input() {
        assert_eq!(parse_custom_del_idx("routing_custom_del:0"), Some(0));
        assert_eq!(parse_custom_del_idx("routing_custom_del:12"), Some(12));
        assert_eq!(parse_custom_del_idx("routing_custom_del:"), None, "空序号");
        assert_eq!(parse_custom_del_idx("routing_custom_del:-1"), None, "负数");
        assert_eq!(
            parse_custom_del_idx("routing_custom_del:abc"),
            None,
            "非数字"
        );
        assert_eq!(parse_custom_del_idx("routing_custom_del:1.5"), None, "小数");
        assert_eq!(
            parse_custom_del_idx("routing_custom_del:99999999999999999999"),
            None,
            "溢出 usize 不能 panic 也不能回绕成小序号"
        );
        assert_eq!(parse_custom_del_idx("routing_custom_del"), None, "缺冒号");
        assert_eq!(parse_custom_del_idx("m_routing_custom"), None, "非删除回调");
    }

    /// T4：按钮显示序号从 1 开始、data 序号从 0 开始，且必须与列表下标一致，
    /// 否则用户点「2」会删掉第 1 条。
    #[test]
    fn test_custom_direct_rows_index_matches_list_order() {
        let domains = vec!["decodo.cn".to_string(), "a.example.com".to_string()];
        let rows = custom_direct_list_rows(&domains);
        assert_eq!(rows.len(), 3, "两条条目 + 一行返回");
        assert_eq!(rows[0][0].text, "1. decodo.cn");
        assert_eq!(rows[0][0].data, "routing_custom_del:0");
        assert_eq!(rows[1][0].text, "2. a.example.com");
        assert_eq!(rows[1][0].data, "routing_custom_del:1");
        assert_eq!(rows[2][0].data, "m_routing_custom", "末行回子菜单");
        // 按钮与 handler 用同一个解析器闭环：序号还原后必须等于原下标。
        for (idx, row) in rows[..domains.len()].iter().enumerate() {
            assert_eq!(parse_custom_del_idx(&row[0].data), Some(idx));
        }
    }

    /// 空列表不渲染任何删除按钮（没有条目可删），只留返回行。
    #[test]
    fn test_custom_direct_rows_empty_has_no_delete_buttons() {
        let rows = custom_direct_list_rows(&[]);
        assert_eq!(rows.len(), 1);
        assert!(
            rows.iter()
                .all(|r| r.iter().all(|b| !b.data.starts_with("routing_custom_del:"))),
            "空列表不能出现删除按钮: {rows:?}"
        );
        assert_eq!(rows[0][0].data, "m_routing_custom");
    }

    /// T7b：子菜单应齐备「查看列表」+「添加域名」+「生效自检」，末行是「返回」。
    /// 少任何一个都会得到「点了没反应」的死按钮；多渲染未接 dispatch 的按钮同理。
    #[test]
    fn test_custom_direct_menu_rows_has_list_add_and_check() {
        let rows = custom_direct_menu_rows();
        let datas: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.iter().map(|b| b.data.as_str()))
            .collect();
        assert!(
            datas.contains(&"routing_custom_list"),
            "应含查看列表: {datas:?}"
        );
        assert!(
            datas.contains(&"routing_custom_add"),
            "应含添加域名: {datas:?}"
        );
        assert!(
            datas.contains(&"routing_custom_check"),
            "应含生效自检: {datas:?}"
        );
        assert!(datas.contains(&"m_routing"), "应含返回行: {datas:?}");
        assert_eq!(datas.len(), 4, "本子菜单恰为四个按钮: {datas:?}");
        // 「返回」必须是最后一行，避免把导航按钮夹在中间。
        assert_eq!(rows.last().unwrap()[0].data, "m_routing", "末行应为返回");
    }

    /// T7b：「生效自检」按钮的文本走 i18n、data 精确为 `routing_custom_check`，
    /// 与 dispatch 里的分支字面量保持一致（否则点了没反应）。
    #[test]
    fn test_custom_direct_menu_has_check_button_with_i18n_text() {
        let rows = custom_direct_menu_rows();
        let check = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|b| b.data == "routing_custom_check")
            .expect("必须存在「生效自检」按钮");
        assert_eq!(
            check.text,
            t!("xray.routing_custom_check").into_owned(),
            "按钮文本必须走 i18n xray.routing_custom_check"
        );
        assert_eq!(check.data, "routing_custom_check");
    }

    /// T6b：「添加域名」按钮必须存在，文本走 i18n、data 精确为 `routing_custom_add`，
    /// 与 dispatch 里的分支字面量保持一致（否则点了没反应）。
    #[test]
    fn test_custom_direct_menu_has_add_button_with_i18n_text() {
        let rows = custom_direct_menu_rows();
        let add = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|b| b.data == "routing_custom_add")
            .expect("必须存在「添加域名」按钮");
        assert_eq!(
            add.text,
            t!("xray.routing_custom_add").into_owned(),
            "按钮文本必须走 i18n xray.routing_custom_add"
        );
        assert_eq!(add.data, "routing_custom_add");
    }

    /// 入口按钮是【导航型】：不得带 ✅/⬜（那是开关型规则按钮的标记），
    /// 且文本必须含当前条数。
    #[test]
    fn test_custom_direct_entry_button_is_navigation_style() {
        let btn = custom_direct_entry_button(3);
        assert_eq!(btn.data, "m_routing_custom");
        assert!(
            !btn.text.contains('✅') && !btn.text.contains('⬜'),
            "入口按钮不能带开关图标: {}",
            btn.text
        );
        assert!(btn.text.contains('3'), "文本应含条数: {}", btn.text);
    }

    /// E7：规则菜单必须为 essential_direct 渲染开关按钮，且按钮文案与
    /// `xray.routing_rule_essential_direct` 一致。清单取自 ROUTING_RULES 现算，
    /// 这样新增规则却漏渲染时也会被这条测试拦住。
    #[test]
    fn test_routing_menu_includes_essential_direct_toggle() {
        let rules: Vec<(&'static RuleDef, bool)> =
            ROUTING_RULES.iter().map(|def| (def, false)).collect();
        let rows = routing_rule_rows(&rules);
        let btn = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|b| b.data == "routing_toggle:essential_direct")
            .expect("菜单必须含 essential_direct 开关按钮");
        assert_eq!(
            btn.text,
            format!("⬜ {}", t!("xray.routing_rule_essential_direct")),
            "按钮文案必须等于 xray.routing_rule_essential_direct"
        );
    }

    #[test]
    fn parse_domain_source_accepts_xhttp_h3() {
        assert_eq!(
            parse_domain_source("xhttp_domain_yes:xhttp_h3"),
            Some(DomainFlowSource::XhttpH3)
        );
        assert_eq!(
            parse_domain_source("xhttp_domain_no:xhttp_h3"),
            Some(DomainFlowSource::XhttpH3)
        );
    }

    #[test]
    fn parse_domain_source_accepts_xhttp_h2_grey() {
        assert_eq!(
            parse_domain_source("xhttp_domain_yes:standalone_grey"),
            Some(DomainFlowSource::XhttpH2Grey)
        );
        assert_eq!(
            parse_domain_source("xhttp_domain_no:standalone_grey"),
            Some(DomainFlowSource::XhttpH2Grey)
        );
        assert_eq!(
            domain_source_for_flow("standalone_grey"),
            Some(DomainFlowSource::XhttpH2Grey)
        );
    }

    #[test]
    fn standalone_xhttp_alpn_mapping() {
        assert_eq!(alpn_for_source(DomainFlowSource::Standalone), XhttpAlpn::H2);
        assert_eq!(
            alpn_for_source(DomainFlowSource::XhttpH2Grey),
            XhttpAlpn::H2
        );
        assert_eq!(alpn_for_source(DomainFlowSource::XhttpH3), XhttpAlpn::H3);
    }

    #[test]
    fn ech_mode_for_source_maps_full_table() {
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::XhttpH2Grey, true),
            XhttpEchMode::Grey
        );
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::XhttpH2Grey, false),
            XhttpEchMode::Grey
        );
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::Standalone, true),
            XhttpEchMode::Orange
        );
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::Standalone, false),
            XhttpEchMode::None
        );
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::XhttpH3, true),
            XhttpEchMode::None
        );
        assert_eq!(
            ech_mode_for_source(DomainFlowSource::XhttpH3, false),
            XhttpEchMode::None
        );
    }

    #[test]
    fn orange_ech_probe_needed_only_for_standalone() {
        for source in [
            DomainFlowSource::Standalone,
            DomainFlowSource::OneClick,
            DomainFlowSource::CustomAllowlist,
            DomainFlowSource::CustomAllowlistCheck,
            DomainFlowSource::Xdns,
            DomainFlowSource::XhttpH2Grey,
            DomainFlowSource::XhttpH3,
            DomainFlowSource::OneClickOrange,
            DomainFlowSource::OneClickGrey,
        ] {
            assert_eq!(
                orange_ech_probe_needed(source),
                source == DomainFlowSource::Standalone,
                "{source:?}"
            );
        }
    }

    fn alpn_event(adapter: &Arc<XdriveMockAdapter>, data: &str) -> CallbackEvent {
        CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("42".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: data.into(),
            callback_id: "cb_1".into(),
            session_timeout_secs: 60,
        }
    }

    fn alpn_state(adapter: &Arc<XdriveMockAdapter>) -> AppState {
        AppState::new(
            None,
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        )
    }

    async fn run_alpn(data: &str) -> (Arc<XdriveMockAdapter>, AppState) {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = alpn_state(&adapter);
        handle_tls_alpn_choice(&alpn_event(&adapter, data), &state, data)
            .await
            .unwrap();
        (adapter, state)
    }

    #[test]
    fn tls_alpn_selector_only_for_standalone() {
        assert_eq!(
            tls_alpn_flow(DomainFlowSource::Standalone),
            Some("standalone")
        );
        assert_eq!(tls_alpn_flow(DomainFlowSource::OneClick), None);
    }

    #[tokio::test]
    async fn domain_yes_standalone_still_shows_alpn_choice() {
        let data = "xhttp_domain_yes:standalone";
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = alpn_state(&adapter);

        handle_domain_yes(&alpn_event(&adapter, data), &state, data)
            .await
            .unwrap();

        let sent = adapter.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "standalone 不应额外发送灰云说明");
        assert!(
            !sent
                .iter()
                .any(|s| s == t!("ops.one_click_grey_cloud_notice").as_ref()),
            "standalone 不应出现一键部署灰云说明"
        );
        assert_eq!(
            sent.last().map(String::as_str),
            Some(t!("xray.xhttp_tls_alpn_title").as_ref()),
            "standalone 应显示 ALPN 选择标题"
        );
        let buttons = adapter.button_data.lock().unwrap().clone();
        for action in ["h2_grey", "h2", "h3", "back"] {
            let want = format!("u_xhttp_tls_alpn:standalone:{action}");
            assert!(buttons.contains(&want), "缺少 {want}: {buttons:?}");
        }
        assert!(
            state.domain_input_snapshot("42").await.is_none(),
            "standalone 不应直接进入域名输入"
        );
    }

    #[tokio::test]
    async fn domain_yes_one_click_shows_cloud_choice() {
        let data = "xhttp_domain_yes:one_click";
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = alpn_state(&adapter);

        handle_domain_yes(&alpn_event(&adapter, data), &state, data)
            .await
            .unwrap();

        let sent = adapter.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "一键部署「有域名」应只显示云类型选择");
        assert_eq!(
            sent[0],
            t!("xray.one_click_cloud_title").as_ref(),
            "应显示灰云/橙云选择标题"
        );
        let buttons = adapter.button_data.lock().unwrap().clone();
        assert_eq!(
            buttons,
            vec![
                "u_one_click_cloud:grey".to_string(),
                "u_one_click_cloud:orange".to_string(),
                "u_one_click_cloud:back".to_string(),
            ],
            "一键部署应只提供灰云 / 橙云 / 返回"
        );
        assert!(
            state.domain_input_snapshot("42").await.is_none(),
            "选择云类型之前不应进入域名输入"
        );
    }

    #[tokio::test]
    async fn one_click_cloud_grey_starts_grey_dual_and_orange_starts_orange_h2() {
        for (choice, source, extra_notice) in [
            ("grey", DomainFlowSource::OneClickGrey, true),
            ("orange", DomainFlowSource::OneClickOrange, false),
        ] {
            let data = format!("u_one_click_cloud:{choice}");
            let adapter = Arc::new(XdriveMockAdapter::default());
            let state = alpn_state(&adapter);

            handle_one_click_cloud(&alpn_event(&adapter, &data), &state, &data)
                .await
                .unwrap();

            let snapshot = state
                .domain_input_snapshot("42")
                .await
                .expect("应进入域名输入");
            assert_eq!(
                (snapshot.source, snapshot.step),
                (source, DomainInputStep::AwaitDomain),
                "{choice}"
            );
            let sent = adapter.sent.lock().unwrap().clone();
            assert_eq!(
                sent.last().map(String::as_str),
                Some(t!("domain.input_prompt").as_ref()),
                "{choice} 应发送域名输入提示"
            );
            assert_eq!(
                sent.len(),
                if extra_notice { 2 } else { 1 },
                "{choice} 消息数"
            );
            if extra_notice {
                assert_eq!(
                    sent[0],
                    t!("ops.one_click_grey_cloud_notice").as_ref(),
                    "灰云应先发双栈说明"
                );
            }
        }
    }

    #[tokio::test]
    async fn xhttp_h3_alpn_h2_starts_source_and_prompts() {
        let (adapter, state) = run_alpn("u_xhttp_tls_alpn:standalone:h2").await;
        let snapshot = state
            .domain_input_snapshot("42")
            .await
            .expect("H2 应启动域名输入");
        assert_eq!(
            (snapshot.source, snapshot.step),
            (DomainFlowSource::Standalone, DomainInputStep::AwaitDomain)
        );
        let sent = adapter.sent.lock().unwrap().clone();
        assert_eq!(
            sent.last().map(String::as_str),
            Some(t!("domain.input_prompt").as_ref()),
            "应发送域名输入提示"
        );
    }

    #[tokio::test]
    async fn xhttp_tls_alpn_menu_buttons_in_order() {
        let (adapter, _) = run_alpn("u_xhttp_tls_alpn:standalone:menu").await;
        assert_eq!(
            adapter.button_data.lock().unwrap().clone(),
            vec![
                "u_xhttp_tls_alpn:standalone:h2_grey",
                "u_xhttp_tls_alpn:standalone:h2",
                "u_xhttp_tls_alpn:standalone:h3",
                "u_xhttp_tls_alpn:standalone:back",
            ]
        );
    }

    #[tokio::test]
    async fn xhttp_h2_grey_alpn_shows_notice_with_flow_context() {
        for flow in ["standalone"] {
            let (adapter, state) = run_alpn(&format!("u_xhttp_tls_alpn:{flow}:h2_grey")).await;
            let sent = adapter.sent.lock().unwrap().clone();
            let text = sent.last().expect("应显示灰云 H2 ECH 前置说明");
            assert_eq!(
                text.as_str(),
                t!("xray.xhttp_h2_ech_notice").as_ref(),
                "{flow}"
            );
            assert!(
                text.contains("ECH") && text.contains("DNS only"),
                "{flow}: {text}"
            );
            assert!(
                state.domain_input_snapshot("42").await.is_none(),
                "{flow} 说明页不应进入域名输入"
            );
            assert_eq!(
                adapter.button_data.lock().unwrap().clone(),
                vec![
                    format!("u_xhttp_h2_grey_begin:{flow}"),
                    format!("u_xhttp_tls_alpn:{flow}:menu"),
                ],
                "{flow}"
            );
        }
    }

    #[tokio::test]
    async fn xhttp_h3_alpn_h3_shows_notice_with_flow_context() {
        for flow in ["standalone"] {
            let (adapter, state) = run_alpn(&format!("u_xhttp_tls_alpn:{flow}:h3")).await;
            let sent = adapter.sent.lock().unwrap().clone();
            let text = sent.last().expect("应显示 H3 前置说明");
            assert!(
                text.contains("XHTTP TLS H3") && text.contains("UDP 443"),
                "{flow}: {text}"
            );
            assert!(
                state.domain_input_snapshot("42").await.is_none(),
                "{flow} 说明页不应进入域名输入"
            );
            assert_eq!(
                adapter.button_data.lock().unwrap().clone(),
                vec![
                    format!("u_xhttp_h3_begin:{flow}"),
                    format!("u_xhttp_tls_alpn:{flow}:menu"),
                ],
                "{flow}"
            );
        }
    }

    /// H3 说明页的返回回 H2/H3 选择；选择页自身的返回回「有域名」。
    #[tokio::test]
    async fn xhttp_h3_alpn_back_navigation_targets() {
        let title = t!("xray.xhttp_tls_alpn_title").into_owned();
        let domain_prompt = t!("domain.prompt").into_owned();
        let cases = [
            (
                "standalone:menu",
                title.as_str(),
                "u_xhttp_tls_alpn:standalone:h3",
            ),
            (
                "standalone:back",
                domain_prompt.as_str(),
                "xhttp_domain_yes:standalone",
            ),
        ];
        for (action, expected_text, expected_button) in cases {
            let (adapter, _) = run_alpn(&format!("u_xhttp_tls_alpn:{action}")).await;
            let sent = adapter.sent.lock().unwrap().clone();
            assert_eq!(
                sent.last().map(String::as_str),
                Some(expected_text),
                "{action}: 返回目标错误"
            );
            assert!(
                adapter
                    .button_data
                    .lock()
                    .unwrap()
                    .contains(&expected_button.to_string()),
                "{action}: 缺少按钮 {expected_button}"
            );
        }
    }

    #[test]
    fn xhttp_h3_i18n_keys_exist_and_render_in_all_locales() {
        let i18n_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/resources/i18n");
        for loc in ["en", "zh", "ja"] {
            let text = std::fs::read_to_string(format!("{i18n_dir}/{loc}.yml"))
                .unwrap_or_else(|e| panic!("read {loc}.yml: {e}"));
            let value = |key: &str| -> String {
                let prefix = format!("  {key}: \"");
                let line = text
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{loc}.yml 缺少 xray.{key}"));
                line[prefix.len()..].trim_end_matches('"').to_string()
            };

            let title = value("xhttp_tls_alpn_title");
            assert!(
                title.contains("TLS") && !title.contains("%{"),
                "{loc} title: {title}"
            );
            assert_eq!(value("xhttp_tls_alpn_h3"), "H3 (QUIC)", "{loc}");
            for key in ["xhttp_tls_alpn_h2", "xhttp_tls_alpn_h2_grey"] {
                let label = value(key);
                assert!(!label.is_empty(), "{loc}.yml xray.{key} 为空");
                assert!(label.contains("ECH"), "{loc} {key}: {label}");
            }
            for key in [
                "one_click_cloud_title",
                "one_click_cloud_grey",
                "one_click_cloud_orange",
            ] {
                assert!(!value(key).is_empty(), "{loc}.yml xray.{key} 为空");
            }
            for key in [
                "xhttp_h3_notice",
                "xhttp_h3_continue",
                "xhttp_h3_done",
                "xhttp_h2_ech_notice",
                "xhttp_orange_ech_skipped",
            ] {
                assert!(!value(key).is_empty(), "{loc}.yml xray.{key} 为空");
            }
            let skipped = crate::core::i18n::render_for_test(
                &value("xhttp_orange_ech_skipped"),
                &[("0", "example.com")],
            );
            assert!(
                skipped.contains("example.com"),
                "{loc} skipped lost domain: {skipped}"
            );
            assert!(
                !skipped.contains("%{"),
                "{loc} skipped kept placeholder: {skipped}"
            );
            assert!(
                !text.contains("\n  batch_xhttp_h3:"),
                "{loc}.yml 仍含独立 H3 菜单文案"
            );
        }
    }

    #[test]
    fn xhttp_h3_copies_render_with_placeholders_and_warnings() {
        let i18n_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/resources/i18n");
        let fallback_token = [
            ("zh", "回退"),
            ("en", "falls back"),
            ("ja", "フォールバック"),
        ];
        for (loc, fallback) in fallback_token {
            let text = std::fs::read_to_string(format!("{i18n_dir}/{loc}.yml"))
                .unwrap_or_else(|e| panic!("read {loc}.yml: {e}"));
            let value = |key: &str| -> String {
                let prefix = format!("  {key}: \"");
                let line = text
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{loc}.yml missing {key}"));
                line[prefix.len()..].trim_end_matches('"').to_string()
            };

            let notice =
                crate::core::i18n::render_for_test(&value("xhttp_h3_notice"), &[("0", "443")]);
            assert!(notice.contains("443"), "{loc} notice lost port: {notice}");
            assert!(notice.contains("UDP"), "{loc} notice lost UDP: {notice}");
            assert!(
                notice.contains("DNS only"),
                "{loc} notice lost grey-cloud warning: {notice}"
            );
            assert!(
                notice.contains(fallback),
                "{loc} notice lost fallback wording: {notice}"
            );
            assert!(
                !notice.contains("%{"),
                "{loc} notice kept a placeholder: {notice}"
            );

            let done = crate::core::i18n::render_for_test(
                &value("xhttp_h3_done"),
                &[("0", "3"), ("1", "example.com")],
            );
            assert!(
                done.contains('3') && done.contains("example.com"),
                "{loc} done lost count/domain: {done}"
            );
            assert!(done.contains("UDP"), "{loc} done lost UDP: {done}");
            assert!(
                done.contains("DNS only"),
                "{loc} done lost grey-cloud warning: {done}"
            );
            assert!(
                !done.contains("443"),
                "{loc} done still claims a fixed UDP 443: {done}"
            );
            assert!(
                !done.contains("%{"),
                "{loc} done kept a placeholder: {done}"
            );
        }
    }

    #[tokio::test]
    async fn xhttp_h3_batch_menu_has_no_standalone_entry() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        handle_batch_menu(&alpn_event(&adapter, "m_batch_menu"))
            .await
            .unwrap();
        let buttons = adapter.button_data.lock().unwrap().clone();
        assert!(
            !buttons.contains(&"u_xhttp_h3_init".to_string()),
            "批量菜单不应再有独立 H3 入口: {buttons:?}"
        );
    }

    #[tokio::test]
    async fn xhttp_h2_grey_begin_starts_flow_source_and_prompts() {
        for (flow, source) in [
            ("standalone", DomainFlowSource::XhttpH2Grey),
            ("one_click", DomainFlowSource::OneClickGrey),
        ] {
            let data = format!("u_xhttp_h2_grey_begin:{flow}");
            let adapter = Arc::new(XdriveMockAdapter::default());
            let state = alpn_state(&adapter);

            handle_xhttp_h2_grey_begin(&alpn_event(&adapter, &data), &state, &data)
                .await
                .unwrap();

            let snapshot = state
                .domain_input_snapshot("42")
                .await
                .expect("应启动域名输入");
            assert_eq!(
                (snapshot.source, snapshot.step),
                (source, DomainInputStep::AwaitDomain),
                "{flow}"
            );
            let sent = adapter.sent.lock().unwrap().clone();
            assert_eq!(
                sent.last().map(String::as_str),
                Some(t!("domain.input_prompt").as_ref()),
                "{flow} 应发送域名输入提示"
            );
        }
    }

    #[tokio::test]
    async fn xhttp_h2_grey_begin_ignores_unknown_flow() {
        let data = "u_xhttp_h2_grey_begin:unknown";
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = alpn_state(&adapter);

        let action = handle_xhttp_h2_grey_begin(&alpn_event(&adapter, data), &state, data)
            .await
            .unwrap();

        assert_eq!(action, HandlerAction::Done);
        assert!(state.domain_input_snapshot("42").await.is_none());
        assert!(adapter.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn xhttp_h3_begin_starts_flow_source_and_prompts() {
        for (flow, source) in [("standalone", DomainFlowSource::XhttpH3)] {
            let data = format!("u_xhttp_h3_begin:{flow}");
            let adapter = Arc::new(XdriveMockAdapter::default());
            let state = alpn_state(&adapter);

            handle_xhttp_h3_begin(&alpn_event(&adapter, &data), &state, &data)
                .await
                .unwrap();

            let snapshot = state
                .domain_input_snapshot("42")
                .await
                .expect("应启动域名输入");
            assert_eq!(
                (snapshot.source, snapshot.step),
                (source, DomainInputStep::AwaitDomain),
                "{flow}"
            );
            let sent = adapter.sent.lock().unwrap().clone();
            assert_eq!(
                sent.last().map(String::as_str),
                Some(t!("domain.input_prompt").as_ref()),
                "{flow} 应发送域名输入提示"
            );
        }
    }

    #[test]
    fn one_click_domain_no_selects_reality_backend() {
        assert!(matches!(
            one_click_domain_no_mode("xhttp_domain_no:one_click"),
            Some(XhttpDeployMode::Reality)
        ));
        assert!(one_click_domain_no_mode("xhttp_domain_no:standalone").is_none());
        assert!(one_click_domain_no_mode("xhttp_domain_maybe:one_click").is_none());
    }

    /// Asserts the placeholder order without rendering through the global
    /// locale: `rust-i18n` has no locale-scoped lookup, so calling `t!` for
    /// three locales would mutate process-global state and race every other
    /// locale-dependent test. Reading the same YAML the macro reads and
    /// running it through `replace_patterns` tests the identical contract
    /// with no shared state.
    #[test]
    fn hy2_step_titles_substitute_their_placeholders() {
        let i18n_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/resources/i18n");
        for loc in ["en", "zh", "ja"] {
            let text = std::fs::read_to_string(format!("{i18n_dir}/{loc}.yml"))
                .unwrap_or_else(|e| panic!("read {loc}.yml: {e}"));

            let value = |key: &str| -> String {
                let prefix = format!("  {key}: \"");
                let line = text
                    .lines()
                    .find(|l| l.starts_with(&prefix))
                    .unwrap_or_else(|| panic!("{loc}.yml missing {key}"));
                line[prefix.len()..].trim_end_matches('"').to_string()
            };

            let obfs = crate::core::i18n::render_for_test(
                &value("hy2_obfs_step_title"),
                &[("0", "IPv4"), ("1", "3"), ("2", "OBFS")],
            );
            assert!(
                obfs.contains("IPv4") && obfs.contains('3') && obfs.contains("OBFS"),
                "{loc} obfs title: {obfs}"
            );
            // Order matters: swapping %{0}/%{1} would still satisfy a plain
            // `contains` check while rendering "3 × IPv4" to the user.
            assert!(
                obfs.find("IPv4") < obfs.find('3'),
                "{loc} obfs title has swapped placeholders: {obfs}"
            );
            assert!(
                !obfs.contains("%{"),
                "{loc} obfs title kept a placeholder: {obfs}"
            );

            let hop = crate::core::i18n::render_for_test(
                &value("hy2_hop_step_title"),
                &[("0", "IPv4"), ("1", "3"), ("2", "STATUS"), ("3", "PROMPT")],
            );
            assert!(
                hop.contains("STATUS") && hop.contains("PROMPT"),
                "{loc} hop title: {hop}"
            );
            assert!(
                hop.find("IPv4") < hop.find('3')
                    && hop.find('3') < hop.find("STATUS")
                    && hop.find("STATUS") < hop.find("PROMPT"),
                "{loc} hop title has out-of-order placeholders: {hop}"
            );
            assert!(
                !hop.contains("%{"),
                "{loc} hop title kept a placeholder: {hop}"
            );
        }
    }

    #[test]
    fn test_hy2_exec_params_parse_all_combinations() {
        // Mirrors the sing-box encoding so users see one convention.
        assert_eq!(
            parse_hy2_exec_params("4:3:0:0:official"),
            Some((IpVersion::IPv4, 3, None, false, Hy2LinkStyle::Official))
        );
        assert_eq!(
            parse_hy2_exec_params("4:3:1:0:v2rayn"),
            Some((
                IpVersion::IPv4,
                3,
                Some(Hysteria2ObfsType::Salamander),
                false,
                Hy2LinkStyle::V2rayN
            ))
        );
        assert_eq!(
            parse_hy2_exec_params("6:5:2:1:official"),
            Some((
                IpVersion::IPv6,
                5,
                Some(Hysteria2ObfsType::Gecko),
                true,
                Hy2LinkStyle::Official
            ))
        );
        // Malformed input must be rejected, not silently defaulted to a
        // surprising combination.
        assert_eq!(parse_hy2_exec_params("4:3"), None);
        assert_eq!(parse_hy2_exec_params(""), None);
        // Every field's rejection path, so a future relaxation of any single
        // validator cannot pass unnoticed.
        assert_eq!(parse_hy2_exec_params("5:3:1:0:official"), None, "bad ip");
        assert_eq!(parse_hy2_exec_params("4:x:1:0:official"), None, "bad count");
        assert_eq!(parse_hy2_exec_params("4:3:9:0:official"), None, "bad obfs");
        assert_eq!(parse_hy2_exec_params("4:3:1:7:official"), None, "bad hop");
        assert_eq!(
            parse_hy2_exec_params("4:3:1:0:official:extra"),
            None,
            "too many"
        );
    }

    #[test]
    fn test_hy2_hop_step_offers_both_link_styles() {
        // The parser and link generator both support Hy2LinkStyle::V2rayN and
        // sing-box offers the equivalent choice. If no UI path produces
        // v2rayN, the style is unreachable and the feature is half-delivered.
        //
        // Tested through the pure builders, NOT `include_str!`: a file search
        // would match this very assertion and pass no matter what the handler
        // did.
        let styles: Vec<Hy2LinkStyle> = hy2_hop_choices()
            .iter()
            .filter(|(_, hop, _)| *hop)
            .map(|(_, _, s)| *s)
            .collect();
        assert!(
            styles.contains(&Hy2LinkStyle::V2rayN),
            "hop step must offer v2rayN, got {styles:?}"
        );
        assert!(
            styles.contains(&Hy2LinkStyle::Official),
            "hop step must offer the official style, got {styles:?}"
        );

        // Every emitted callback must round-trip through the parser with the
        // style preserved, so the button and the handler cannot drift.
        for (label, hop, style) in hy2_hop_choices() {
            let data = hy2_hop_exec_data("4", "3", "1", hop, style);
            let parsed = parse_hy2_exec_params(data.strip_prefix("u_hy2_batch_exec:").unwrap())
                .unwrap_or_else(|| panic!("choice {label} emitted unparseable data {data:?}"));
            assert_eq!(parsed.4, style, "style lost for {label}");
            assert_eq!(parsed.3, hop, "hop flag lost for {label}");
        }
    }

    use crate::common::{Platform, PlatformCapabilities};
    use crate::core::security::SelfDestructExecutor;

    #[derive(Default)]
    struct XdriveMockAdapter {
        pub sent: std::sync::Mutex<Vec<String>>,
        pub button_data: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl BotAdapter for XdriveMockAdapter {
        fn platform(&self) -> Platform {
            Platform::Telegram
        }
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::TELEGRAM
        }
        async fn send_message(
            &self,
            _target: &TargetId,
            content: MessageContent,
        ) -> anyhow::Result<MessageId> {
            self.sent.lock().unwrap().push(content.text);
            Ok(MessageId("0".to_string()))
        }
        async fn edit_message(
            &self,
            _target: &TargetId,
            _msg_id: &MessageId,
            content: MessageContent,
        ) -> anyhow::Result<()> {
            self.sent.lock().unwrap().push(content.text);
            if let Some(markup) = &content.markup {
                for row in &markup.buttons {
                    for btn in row {
                        self.button_data.lock().unwrap().push(btn.data.clone());
                    }
                }
            }
            Ok(())
        }
        async fn delete_message(
            &self,
            _target: &TargetId,
            _msg_id: &MessageId,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn answer_callback(
            &self,
            _target: &TargetId,
            _callback_id: &str,
            _text: Option<String>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct NoopDestruct;
    impl SelfDestructExecutor for NoopDestruct {
        fn execute(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send>>
        {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn test_xdrive_region_menu_renders_regions() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let event = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("42".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_xdrive_menu".into(),
            callback_id: "cb_1".into(),
            session_timeout_secs: 60,
        };

        let res = handle_xdrive_menu(&event).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let buttons = adapter.button_data.lock().unwrap().clone();
        assert_eq!(
            buttons,
            vec![
                "u_xdrive_r:cn",
                "u_xdrive_r:ru",
                "u_xdrive_r:ir",
                "u_xdrive_r:global",
                "u_xdrive_p:s3",
                "m_batch_menu",
            ]
        );
    }

    #[tokio::test]
    async fn test_xdrive_region_submenus() {
        let test_cases = [
            (
                "cn",
                vec![
                    "u_xdrive_p:r2",
                    "u_xdrive_p:b2",
                    "u_xdrive_p:onedrive",
                    "u_xdrive_p:filebase",
                    "u_xdrive_p:ibm",
                    "u_xdrive_r:menu",
                ],
            ),
            (
                "ru",
                vec!["u_xdrive_p:yandex", "u_xdrive_p:gdrive", "u_xdrive_r:menu"],
            ),
            (
                "ir",
                vec!["u_xdrive_p:arvan", "u_xdrive_p:gdrive", "u_xdrive_r:menu"],
            ),
            (
                "global",
                vec!["u_xdrive_p:aws", "u_xdrive_p:oracle", "u_xdrive_r:menu"],
            ),
        ];

        for (region, expected_buttons) in test_cases {
            let adapter = Arc::new(XdriveMockAdapter::default());
            let event = CallbackEvent {
                adapter: adapter.clone(),
                target: TargetId("42".into()),
                user_id: "42".into(),
                msg_id: MessageId("100".into()),
                data: format!("u_xdrive_r:{region}"),
                callback_id: "cb_1".into(),
                session_timeout_secs: 60,
            };

            let res = handle_xdrive_region_submenu(&event, region).await.unwrap();
            assert_eq!(res, HandlerAction::Done);

            let buttons = adapter.button_data.lock().unwrap().clone();
            assert_eq!(
                buttons, expected_buttons,
                "Failed assertion for region: {region}"
            );
        }
    }

    #[tokio::test]
    async fn test_xdrive_region_callback_routing() {
        let test_cases = [
            (
                "u_xdrive_r:cn",
                vec![
                    "u_xdrive_p:r2",
                    "u_xdrive_p:b2",
                    "u_xdrive_p:onedrive",
                    "u_xdrive_p:filebase",
                    "u_xdrive_p:ibm",
                    "u_xdrive_r:menu",
                ],
            ),
            (
                "u_xdrive_r:ru",
                vec!["u_xdrive_p:yandex", "u_xdrive_p:gdrive", "u_xdrive_r:menu"],
            ),
            (
                "u_xdrive_r:ir",
                vec!["u_xdrive_p:arvan", "u_xdrive_p:gdrive", "u_xdrive_r:menu"],
            ),
            (
                "u_xdrive_r:global",
                vec!["u_xdrive_p:aws", "u_xdrive_p:oracle", "u_xdrive_r:menu"],
            ),
            (
                "u_xdrive_r:menu",
                vec![
                    "u_xdrive_r:cn",
                    "u_xdrive_r:ru",
                    "u_xdrive_r:ir",
                    "u_xdrive_r:global",
                    "u_xdrive_p:s3",
                    "m_batch_menu",
                ],
            ),
        ];

        for (data, expected_buttons) in test_cases {
            let adapter = Arc::new(XdriveMockAdapter::default());
            let state = AppState::new(
                Some(42),
                None,
                None,
                Arc::new(NoopDestruct),
                None,
                60,
                adapter.clone(),
            );

            let event = CallbackEvent {
                adapter: adapter.clone(),
                target: TargetId("user_routing".into()),
                user_id: "42".into(),
                msg_id: MessageId("100".into()),
                data: data.into(),
                callback_id: "cb_test".into(),
                session_timeout_secs: 60,
            };

            let res = handle(&event, &state).await.unwrap();
            assert_eq!(res, HandlerAction::Done);

            let buttons = adapter.button_data.lock().unwrap().clone();
            assert_eq!(
                buttons, expected_buttons,
                "Failed callback routing assertion for: {data}"
            );
        }
    }

    #[test]
    fn test_xdrive_onedrive_i18n_keys_and_menu() {
        assert!(!t!("xray.xdrive_btn_onedrive", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_btn_onedrive", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_btn_onedrive", locale = "ja").is_empty());

        assert!(!t!("xray.xdrive_onedrive_auto_detected", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_onedrive_auto_detected", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_onedrive_auto_detected", locale = "ja").is_empty());

        assert!(!t!("xray.xdrive_guide_onedrive_step1", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step2", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step3", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step4", locale = "zh").is_empty());

        assert!(!t!("xray.xdrive_guide_onedrive_step1", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step2", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step3", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step4", locale = "en").is_empty());

        assert!(!t!("xray.xdrive_guide_onedrive_step1", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step2", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step3", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_onedrive_step4", locale = "ja").is_empty());
    }

    #[test]
    fn test_xdrive_aws_i18n_keys_and_menu() {
        assert!(!t!("xray.xdrive_btn_aws", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_btn_aws", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_btn_aws", locale = "ja").is_empty());

        assert!(!t!("xray.xdrive_aws_auto_detected", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_aws_auto_detected", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_aws_auto_detected", locale = "ja").is_empty());

        assert!(!t!("xray.xdrive_guide_aws_step1", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step2", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step3", locale = "zh").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step4", locale = "zh").is_empty());

        assert!(!t!("xray.xdrive_guide_aws_step1", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step2", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step3", locale = "en").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step4", locale = "en").is_empty());

        assert!(!t!("xray.xdrive_guide_aws_step1", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step2", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step3", locale = "ja").is_empty());
        assert!(!t!("xray.xdrive_guide_aws_step4", locale = "ja").is_empty());
    }

    #[test]
    fn test_xdrive_new_free_providers_i18n_keys() {
        for locale in ["zh", "en", "ja"] {
            for key in [
                "xray.xdrive_btn_filebase",
                "xray.xdrive_btn_ibm",
                "xray.xdrive_guide_filebase_step1",
                "xray.xdrive_guide_filebase_step2",
                "xray.xdrive_guide_filebase_step3",
                "xray.xdrive_guide_ibm_step1",
                "xray.xdrive_guide_ibm_step2",
                "xray.xdrive_guide_ibm_step3",
            ] {
                assert!(
                    !t!(key, locale = locale).is_empty(),
                    "i18n key {key} is empty for locale {locale}"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_xdrive_provider_routing_and_legacy_compatibility() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = AppState::new(
            Some(42),
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        );

        // 0. Provider callback: onedrive
        let event_od = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("user_od".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_xdrive_p:onedrive".into(),
            callback_id: "cb_od".into(),
            session_timeout_secs: 60,
        };
        let res = handle(&event_od, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let session = state.get_xdrive_wizard("user_od").await.unwrap();
        assert_eq!(session.region, "onedrive");
        assert_eq!(session.step, crate::app::state::XdriveWizardStep::FolderId);

        // 1. New provider callback: gdrive
        let event_gdrive = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("user_gd".into()),
            user_id: "42".into(),
            msg_id: MessageId("101".into()),
            data: "u_xdrive_p:gdrive".into(),
            callback_id: "cb_gd".into(),
            session_timeout_secs: 60,
        };
        let res = handle(&event_gdrive, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let session = state.get_xdrive_wizard("user_gd").await.unwrap();
        assert_eq!(session.region, "gdrive");
        assert_eq!(session.step, crate::app::state::XdriveWizardStep::FolderId);

        // 2. Provider callback: r2
        let event_cn = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("user_cn".into()),
            user_id: "42".into(),
            msg_id: MessageId("102".into()),
            data: "u_xdrive_p:r2".into(),
            callback_id: "cb_cn".into(),
            session_timeout_secs: 60,
        };
        let res = handle(&event_cn, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let session = state.get_xdrive_wizard("user_cn").await.unwrap();
        assert_eq!(session.region, "r2");
        assert_eq!(session.step, crate::app::state::XdriveWizardStep::AccountId);

        // 3. Provider callback: yandex
        let event_ru = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("user_ru".into()),
            user_id: "42".into(),
            msg_id: MessageId("103".into()),
            data: "u_xdrive_p:yandex".into(),
            callback_id: "cb_ru".into(),
            session_timeout_secs: 60,
        };
        let res = handle(&event_ru, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let session = state.get_xdrive_wizard("user_ru").await.unwrap();
        assert_eq!(session.region, "yandex");
        assert_eq!(session.step, crate::app::state::XdriveWizardStep::Bucket);

        // 4. Provider callback: aws
        let event_aws = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("user_aws".into()),
            user_id: "42".into(),
            msg_id: MessageId("104".into()),
            data: "u_xdrive_p:aws".into(),
            callback_id: "cb_aws".into(),
            session_timeout_secs: 60,
        };
        let res = handle(&event_aws, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let session = state.get_xdrive_wizard("user_aws").await.unwrap();
        assert_eq!(session.region, "aws");
        assert_eq!(session.step, crate::app::state::XdriveWizardStep::Region);
        let last_text = adapter
            .sent
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        assert!(last_text.contains("AWS S3"));
    }

    // ── XDNS ─────────────────────────────────────────────────────────

    /// 预检的三种失败各有独立文案，且必须是按变体选键而不是共用一条兜底：
    /// 版本过低要带上读到的版本号（用户才知道该升什么），端口占用要提 53。
    #[test]
    fn test_xdns_preflight_error_text_maps_each_variant() {
        let core = xdns_preflight_error_text(&XdnsPreflightError::CoreVersion("26.9.30".into()));
        let busy = xdns_preflight_error_text(&XdnsPreflightError::PortBusy);
        let exists = xdns_preflight_error_text(&XdnsPreflightError::Exists);

        assert_eq!(
            core,
            t!("xray.xdns_version_low", "0" => "26.9.30").into_owned(),
            "版本过低必须走 xray.xdns_version_low 并代入版本号"
        );
        assert!(
            core.contains("26.9.30"),
            "文案里必须出现读到的版本号: {core}"
        );
        assert_eq!(busy, t!("xray.xdns_port_busy").into_owned());
        assert!(busy.contains("53"), "端口占用必须提到 53: {busy}");
        assert_eq!(exists, t!("xray.xdns_exists").into_owned());

        assert_ne!(core, busy, "三种失败不能有同一份文案");
        assert_ne!(busy, exists, "三种失败不能有同一份文案");
        assert_ne!(core, exists, "三种失败不能有同一份文案");
    }

    /// 回调里只有 udp/doh2/doh3 三个合法码；`tcp`（旧版发送有 bug，v1 不提供）
    /// 与空码都必须判为非法，且绝不能被兜底成 UDP。
    #[test]
    fn test_xdns_resolver_from_callback_parses_known_codes() {
        assert_eq!(
            xdns_resolver_from_callback("u_xdns_resolver:udp"),
            Some(XdnsResolver::Udp)
        );
        assert_eq!(
            xdns_resolver_from_callback("u_xdns_resolver:doh2"),
            Some(XdnsResolver::Doh2)
        );
        assert_eq!(
            xdns_resolver_from_callback("u_xdns_resolver:doh3"),
            Some(XdnsResolver::Doh3)
        );

        assert_eq!(xdns_resolver_from_callback("u_xdns_resolver:tcp"), None);
        assert_eq!(xdns_resolver_from_callback("u_xdns_resolver:"), None);
        assert_eq!(xdns_resolver_from_callback(""), None);
        assert_eq!(xdns_resolver_from_callback("u_xdns_begin"), None);
        assert_eq!(xdns_resolver_from_callback("u_kcp_init"), None);

        // 按钮产出的 data 与解析器必须闭环，否则用户点了没反应。
        for resolver in XdnsResolver::ALL {
            let data = format!("u_xdns_resolver:{}", resolver.code());
            assert_eq!(
                xdns_resolver_from_callback(&data),
                Some(resolver),
                "按钮 data {data:?} 必须能被回调解析"
            );
        }
    }

    /// KCP 菜单必须出现 XDNS 独立入口，且「返回」仍是最后一行。
    #[tokio::test]
    async fn test_kcp_menu_has_xdns_entry() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let event = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("42".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_kcp_init".into(),
            callback_id: "cb_kcp".into(),
            session_timeout_secs: 60,
        };

        handle_kcp_init(&event).await.unwrap();

        let buttons = adapter.button_data.lock().unwrap().clone();
        assert!(
            buttons.contains(&"u_xdns_init".to_string()),
            "KCP 菜单缺 XDNS 入口: {buttons:?}"
        );
        let pos = buttons.iter().position(|d| d == "u_xdns_init").unwrap();
        let back = buttons.iter().position(|d| d == "m_xray_mgmt").unwrap();
        assert!(pos < back, "XDNS 入口必须在返回按钮上方: {buttons:?}");
    }

    /// `u_xdns_init` 只做说明 + 开始/返回，不发任何状态（开始才建状态）。
    #[tokio::test]
    async fn test_xdns_init_shows_begin_and_back() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let event = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("42".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_xdns_init".into(),
            callback_id: "cb_xdns".into(),
            session_timeout_secs: 60,
        };

        let res = handle(
            &event,
            &AppState::new(
                Some(42),
                None,
                None,
                Arc::new(NoopDestruct),
                None,
                60,
                adapter.clone(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(res, HandlerAction::Done);

        assert_eq!(
            adapter.button_data.lock().unwrap().clone(),
            vec!["u_xdns_begin", "u_kcp_init"]
        );
        let text = adapter.sent.lock().unwrap().join("\n");
        assert!(
            text.contains(&t!("xray.xdns_title").into_owned()),
            "应显示前提说明: {text}"
        );
    }

    /// 「开始配置」把会话置成 XDNS + AwaitDomain，并发出域名输入提示。
    #[tokio::test]
    async fn test_xdns_begin_starts_domain_input() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = AppState::new(
            Some(42),
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        );
        let event = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("xdns_chat".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_xdns_begin".into(),
            callback_id: "cb_begin".into(),
            session_timeout_secs: 60,
        };

        let res = handle(&event, &state).await.unwrap();
        assert_eq!(res, HandlerAction::Done);

        let flow = state
            .domain_input_snapshot("xdns_chat")
            .await
            .expect("必须建立域名输入会话");
        assert_eq!(flow.source, DomainFlowSource::Xdns);
        assert_eq!(flow.step, DomainInputStep::AwaitDomain);
        // 提示 = 域名提示 + 多域名提示（个数上限由 `XDNS_MAX_DOMAINS` 决定，
        // 不写死在 yml 里，改常量不用改三份文案）。
        assert_eq!(
            adapter
                .sent
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default(),
            format!(
                "{}\n{}",
                t!("xray.xdns_domain_prompt"),
                t!("xray.xdns_multi_domain_hint", "0" => XDNS_MAX_DOMAINS.to_string())
            )
        );
    }

    /// 「返回」清掉解析器选择会话再回 KCP 菜单。
    ///
    /// 不清就会留下 `AwaitXdnsResolver` 的僵尸会话，用户在菜单里随便发条消息
    /// 都会被静默吞掉，直到 120 秒超时。
    #[tokio::test]
    async fn test_xdns_cancel_clears_session_and_returns_to_menu() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = AppState::new(
            Some(42),
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        );
        state
            .start_domain_input(
                "cancel_chat".into(),
                DomainFlowSource::Xdns,
                std::time::Instant::now(),
            )
            .await;
        assert!(
            state
                .transition_domain_input(
                    "cancel_chat",
                    DomainInputStep::AwaitDomain,
                    DomainInputStep::AwaitXdnsResolver,
                    Some("t.example.com".into()),
                )
                .await
        );

        let event = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("cancel_chat".into()),
            user_id: "42".into(),
            msg_id: MessageId("200".into()),
            data: "u_xdns_cancel".into(),
            callback_id: "cb_cancel".into(),
            session_timeout_secs: 60,
        };
        assert_eq!(handle(&event, &state).await.unwrap(), HandlerAction::Done);

        assert!(
            state.domain_input_snapshot("cancel_chat").await.is_none(),
            "返回必须清会话"
        );
        let buttons = adapter.button_data.lock().unwrap().clone();
        assert!(
            buttons.contains(&"u_kcp_cat:enc".to_string()),
            "应回到 KCP 菜单: {buttons:?}"
        );
    }

    /// 前置条件不成立（无会话 / 会话不在 `AwaitXdnsResolver`）时必须静默返回，
    /// 绝不能顺手把别人的域名会话 take 掉。
    #[tokio::test]
    async fn test_xdns_resolver_requires_awaiting_state() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = AppState::new(
            Some(42),
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        );

        // 无会话。
        let no_state = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("nobody".into()),
            user_id: "42".into(),
            msg_id: MessageId("100".into()),
            data: "u_xdns_resolver:udp".into(),
            callback_id: "cb_none".into(),
            session_timeout_secs: 60,
        };
        assert_eq!(
            handle(&no_state, &state).await.unwrap(),
            HandlerAction::Done
        );

        // 会话仍是 AwaitDomain（域名还没校验通过）：不能被消费。
        state
            .start_domain_input(
                "early".into(),
                DomainFlowSource::Xdns,
                std::time::Instant::now(),
            )
            .await;
        let early = CallbackEvent {
            adapter: adapter.clone(),
            target: TargetId("early".into()),
            user_id: "42".into(),
            msg_id: MessageId("101".into()),
            data: "u_xdns_resolver:doh3".into(),
            callback_id: "cb_early".into(),
            session_timeout_secs: 60,
        };
        assert_eq!(handle(&early, &state).await.unwrap(), HandlerAction::Done);
        assert!(
            state.domain_input_snapshot("early").await.is_some(),
            "步骤不匹配时不得消费会话"
        );
    }

    fn xdns_state(step: DomainInputStep, domain: Option<&str>) -> DomainInputState {
        DomainInputState {
            updated_at: std::time::Instant::now(),
            source: DomainFlowSource::Xdns,
            step,
            domain: domain.map(str::to_string),
        }
    }

    /// 「选解析器」回调的启动判定：该启动的只有「XDNS 会话 + AwaitXdnsResolver +
    /// 已存域名串 + 合法码」这一种组合，其余全是 `None`。
    ///
    /// 这里刻意不跑 `handle_xdns_resolver`：真实路径会 spawn 生成流程，
    /// 在装有核心的机器上会真的写盘 + reload。
    #[test]
    fn test_xdns_ready_target_guards() {
        let awaiting = xdns_state(DomainInputStep::AwaitXdnsResolver, Some("t.example.com"));

        assert_eq!(
            xdns_ready_target(Some(&awaiting), "u_xdns_resolver:udp"),
            Some((vec!["t.example.com".to_string()], XdnsResolver::Udp))
        );
        assert_eq!(
            xdns_ready_target(Some(&awaiting), "u_xdns_resolver:doh2"),
            Some((vec!["t.example.com".to_string()], XdnsResolver::Doh2))
        );

        // 码非法：不启动，也不该丢状态。
        assert_eq!(
            xdns_ready_target(Some(&awaiting), "u_xdns_resolver:tcp"),
            None
        );
        // 步骤还停在 AwaitDomain：域名没校验通过，不能启动。
        let early = xdns_state(DomainInputStep::AwaitDomain, None);
        assert_eq!(xdns_ready_target(Some(&early), "u_xdns_resolver:udp"), None);
        // 步骤对但没存域名：不启动。
        let no_domain = xdns_state(DomainInputStep::AwaitXdnsResolver, None);
        assert_eq!(
            xdns_ready_target(Some(&no_domain), "u_xdns_resolver:udp"),
            None
        );
        // 别的流程的会话不能被这个回调消费。
        let mut other = xdns_state(DomainInputStep::AwaitXdnsResolver, Some("t.example.com"));
        other.source = DomainFlowSource::Standalone;
        assert_eq!(xdns_ready_target(Some(&other), "u_xdns_resolver:udp"), None);
        // 没有会话。
        assert_eq!(xdns_ready_target(None, "u_xdns_resolver:udp"), None);
    }

    /// 多域名：状态里的逗号串必须被解析回 `Vec`，顺序保持；坏格式静默返回 `None`。
    #[test]
    fn test_xdns_ready_target_parses_domain_list() {
        let multi = xdns_state(
            DomainInputStep::AwaitXdnsResolver,
            Some("t.example.com,t2.example.org"),
        );
        assert_eq!(
            xdns_ready_target(Some(&multi), "u_xdns_resolver:doh_ali"),
            Some((
                vec!["t.example.com".to_string(), "t2.example.org".to_string()],
                XdnsResolver::DohAli
            ))
        );

        // handler 存的是逗号串，但 split 也吃空白分隔（用户手输时可能带空格）。
        let spaced = xdns_state(
            DomainInputStep::AwaitXdnsResolver,
            Some("t.example.com t2.example.org"),
        );
        assert_eq!(
            xdns_ready_target(Some(&spaced), "u_xdns_resolver:doh_pub")
                .expect("空白分隔也要能解析")
                .0,
            vec!["t.example.com".to_string(), "t2.example.org".to_string()]
        );

        // 坏格式（带 scheme / 超 3 个 / 空串）：前置条件不成立，静默 None。
        for bad in [
            "http://x/y",
            "a.com,b.com,c.org,d.net",
            "",
            "   ",
            "localhost",
        ] {
            let flow = xdns_state(DomainInputStep::AwaitXdnsResolver, Some(bad));
            assert_eq!(
                xdns_ready_target(Some(&flow), "u_xdns_resolver:udp"),
                None,
                "坏域名串 {bad:?} 必须静默拒绝"
            );
        }
    }

    /// 生成前的非阻断提示：只有国内 DoH 多一条（解析器能看到全部 QNAME）。
    ///
    /// 断言纯函数即可：真跑 `run_standalone_xdns` 会写配置并 reload 核心。
    #[test]
    fn test_xdns_pre_generation_warnings_domestic_only() {
        let domestic: Vec<String> = XdnsResolver::ALL
            .iter()
            .filter(|resolver| resolver.is_domestic())
            .map(|resolver| {
                let spec = XdnsSpec::new(vec!["t.example.com".to_string()], *resolver);
                assert_eq!(
                    xdns_pre_generation_warnings(&spec),
                    vec![t!("xray.xdns_warn_domestic_doh").into_owned()],
                    "{resolver:?} 是国内解析器，必须多一条警告"
                );
                resolver.code().to_string()
            })
            .collect();
        assert_eq!(domestic, vec!["doh_ali", "doh_pub"]);

        for resolver in XdnsResolver::ALL.iter().filter(|r| !r.is_domestic()) {
            let spec = XdnsSpec::new(vec!["t.example.com".to_string()], *resolver);
            assert!(
                xdns_pre_generation_warnings(&spec).is_empty(),
                "{resolver:?} 不该有多余警告"
            );
        }

        // 多域名不影响这条判定的条数（只看解析器）。
        let spec = XdnsSpec::new(
            vec!["t.example.com".to_string(), "t2.example.org".to_string()],
            XdnsResolver::DohPub,
        );
        assert_eq!(xdns_pre_generation_warnings(&spec).len(), 1);
    }

    /// 未知 `u_xdns_*` 前缀不得 panic 也不得被当成合法动作（路由落到兜底）。
    #[tokio::test]
    async fn test_unknown_xdns_callback_is_ignored() {
        let adapter = Arc::new(XdriveMockAdapter::default());
        let state = AppState::new(
            Some(42),
            None,
            None,
            Arc::new(NoopDestruct),
            None,
            60,
            adapter.clone(),
        );
        for data in [
            "u_xdns_resolver",
            "u_xdns_resolver:",
            "u_xdns_bogus",
            "u_xdns_resolver:tcp",
        ] {
            let event = CallbackEvent {
                adapter: adapter.clone(),
                target: TargetId("42".into()),
                user_id: "42".into(),
                msg_id: MessageId("100".into()),
                data: data.into(),
                callback_id: "cb_unknown".into(),
                session_timeout_secs: 60,
            };
            assert_eq!(
                handle(&event, &state).await.unwrap(),
                HandlerAction::Done,
                "{data} 应被静默忽略"
            );
        }
    }

    // ── 删除浏览器：分组 → 分页 → 单条（Spec T10/T11）──────────────

    /// 文件名里的批次时间戳基准；文件名一律由它拼出来。
    const TS_BASE: i64 = 1_758_970_000;

    /// 最坏文件名（Spec §5.3）：54 字节，配 `xf:` / `xc:` 前缀后必须仍 ≤64。
    fn worst_name() -> String {
        format!("batch_xray_hysteria2_{TS_BASE}_a1b2c3d4_inbounds.json")
    }

    fn browser_entry(name: &str, ts: Option<i64>) -> Entry {
        Entry {
            name: name.to_string(),
            group: config_browser::parse_entry(name).0,
            ts,
            label: format!("label:{name}"),
        }
    }

    fn batch_name(i: i64) -> String {
        format!("batch_reality_{}_a1b2c3d4_inbounds.json", TS_BASE + i)
    }

    /// 12 条 Reality：文件名里的 ts 递增，排序后下标 0 最新、下标 9 在第二页。
    fn reality_entries() -> Vec<Entry> {
        let mut entries: Vec<Entry> = (0..12)
            .map(|i| browser_entry(&batch_name(i), Some(TS_BASE + i)))
            .collect();
        entries.reverse();
        entries
    }

    fn datas(rows: &[Vec<InlineButton>]) -> Vec<&str> {
        rows.iter()
            .flat_map(|row| row.iter().map(|b| b.data.as_str()))
            .collect()
    }

    /// T10：`xf:` / `xc:` 只接受「恰好一个文件名」。空名、带分隔符、前缀不符
    /// 一律 None，handler 据此在碰盘之前 return。
    #[test]
    fn test_parse_file_callback_rejects_bad_input() {
        assert_eq!(
            parse_file_callback("xf:a_inbounds.json", "xf:"),
            Some("a_inbounds.json")
        );
        assert_eq!(parse_file_callback("xf:", "xf:"), None, "空文件名");
        assert_eq!(
            parse_file_callback("xf:sub/a_inbounds.json", "xf:"),
            None,
            "文件名不含路径分隔符"
        );
        assert_eq!(
            parse_file_callback("xf:a:b_inbounds.json", "xf:"),
            None,
            "冒号会打断回调分段"
        );
        assert_eq!(
            parse_file_callback("cfg_del_confirm:0", "xf:"),
            None,
            "旧下标回调必须判非法（R3）"
        );
        assert_eq!(
            parse_file_callback("xc:a_inbounds.json", "xf:"),
            None,
            "确认前缀不能当成选择前缀"
        );
    }

    /// 过期/伪造的分组回调一律 None：组 key 必须能反查，页码从 1 起算。
    #[test]
    fn test_parse_group_page_rejects_bad_input() {
        assert_eq!(
            parse_group_page("xd:reality"),
            Some((ConfigGroup::Reality, 1))
        );
        assert_eq!(parse_group_page("xp:kcp:3"), Some((ConfigGroup::Kcp, 3)));
        assert_eq!(parse_group_page("xp:kcp:0"), None, "页码从 1 起算");
        assert_eq!(parse_group_page("xp:kcp:-1"), None);
        assert_eq!(parse_group_page("xp:kcp:abc"), None);
        assert_eq!(parse_group_page("xp:kcp"), None, "缺页码");
        assert_eq!(parse_group_page("xp:bogus:1"), None, "未知组 key");
        assert_eq!(parse_group_page("xd:bogus"), None);
        assert_eq!(parse_group_page("xp:kcp:1:2"), None, "多段页码");
    }

    /// `xn:` / `xny:` 的数量必须 ≥1：0 条是死按钮，负数/非数字是伪造回调。
    #[test]
    fn test_parse_group_n_rejects_bad_input() {
        assert_eq!(
            parse_group_n("xn:reality:10", "xn:"),
            Some((ConfigGroup::Reality, 10))
        );
        assert_eq!(
            parse_group_n("xny:tuic:3", "xny:"),
            Some((ConfigGroup::Tuic, 3))
        );
        assert_eq!(parse_group_n("xn:reality:0", "xn:"), None);
        assert_eq!(parse_group_n("xn:reality:-3", "xn:"), None);
        assert_eq!(parse_group_n("xn:reality:", "xn:"), None);
        assert_eq!(parse_group_n("xn:bogus:3", "xn:"), None);
        // 确认前缀不能吃下执行回调，否则「确认页」会直接变成删除。
        assert_eq!(parse_group_n("xny:reality:3", "xn:"), None);
        assert_eq!(parse_group_n("xn:reality:3", "xny:"), None);
    }

    /// T10 回归点：回调里的文件名必须能在**当前列表**里精确命中。命不中返回
    /// None，handler 据此一个文件都不删——这正是旧实现按下标取错文件的病根。
    #[test]
    fn test_resolve_entry_requires_exact_current_name() {
        let entries = vec![browser_entry(&batch_name(0), Some(TS_BASE))];
        let hit = resolve_entry(&entries, &batch_name(0)).expect("必须命中当前列表里的那一条");
        assert_eq!(hit.name, batch_name(0));

        let gone = format!("batch_reality_{}_deadbeef_inbounds.json", TS_BASE);
        assert!(
            resolve_entry(&entries, &gone).is_none(),
            "名字不存在 → None（T10）"
        );
        assert!(resolve_entry(&entries, "").is_none());
        assert!(resolve_entry(&[], &batch_name(0)).is_none());
        assert!(
            resolve_entry(&entries, &format!("{}.bak", batch_name(0))).is_none(),
            "整名不同就算不同条，不能删到兄弟文件"
        );
    }

    /// 组行文字含组名、条数与该组最新时间；data 是 `xd:{key}`，末行返回删除管理。
    #[test]
    fn test_group_rows_show_count_and_latest_time() {
        let groups = vec![
            (
                ConfigGroup::Reality,
                vec![
                    browser_entry(&batch_name(0), Some(TS_BASE)),
                    browser_entry(&batch_name(-1), Some(TS_BASE - 86_400)),
                ],
            ),
            (
                ConfigGroup::Other,
                vec![browser_entry("legacy_inbounds.json", None)],
            ),
        ];
        let rows = group_rows(&groups);
        assert_eq!(rows.len(), 3, "两组 + 返回行");
        assert_eq!(rows[0][0].data, "xd:reality");
        assert_eq!(
            rows[0][0].text,
            t!(
                "xray.group_row",
                "0" => "Reality",
                "1" => "2".to_string(),
                "2" => config_browser::format_ts(Some(TS_BASE))
            )
            .into_owned()
        );
        assert_eq!(rows[1][0].data, "xd:other");
        assert_eq!(
            rows[1][0].text,
            t!("xray.group_row_no_time", "0" => "Other", "1" => "1".to_string()).into_owned(),
            "整组都没有时间戳时用 no_time 文案"
        );
        assert_eq!(rows[2][0].data, "m_del_cfg", "末行返回删除管理");
    }

    /// 条目行：data 是 `xf:{完整名}`（不是下标），带日期，一页最多 8 条。
    #[test]
    fn test_page_rows_use_full_names_and_respect_page_size() {
        let grouped = config_browser::group_entries(reality_entries());
        let entries = &grouped[0].1;
        let paged = config_browser::paginate(entries, 1);
        assert_eq!(paged.items.len(), config_browser::PAGE_SIZE);

        let rows = page_rows(ConfigGroup::Reality, &paged, entries.len());
        for (row, entry) in rows.iter().zip(paged.items) {
            assert_eq!(row.len(), 1, "每条占一行");
            assert_eq!(row[0].data, format!("xf:{}", entry.name));
            assert!(
                row[0].text.contains(&entry.label),
                "要能认出线路: {}",
                row[0].text
            );
            assert!(
                row[0].text.contains(&config_browser::format_ts(entry.ts)),
                "要带日期: {}",
                row[0].text
            );
        }

        let all = datas(&rows);
        assert!(all.contains(&"xp:reality:2"), "第 1 页有下页: {all:?}");
        assert!(!all.contains(&"xp:reality:0"), "第 1 页没有上页: {all:?}");
        assert!(
            all.contains(&"xn:reality:10"),
            "12 条 → 提供删最旧 10 个: {all:?}"
        );
        assert!(all.contains(&"xg:reality"), "删除本组全部: {all:?}");
        assert_eq!(
            all.last().copied(),
            Some("cfg_del_select:all"),
            "末行返回分组屏"
        );
        for data in all {
            assert!(data.len() <= 64, "{data} 超出 Telegram 64 字节上限");
        }
    }

    /// 末页没有下页按钮；一页装得下的组不提供「删最旧 N 个」（与全部删除重复）。
    #[test]
    fn test_page_rows_last_page_has_no_next_and_small_group_has_no_batch() {
        let grouped = config_browser::group_entries(reality_entries());
        let entries = &grouped[0].1;
        let last = config_browser::paginate(entries, 2);
        let rows = page_rows(ConfigGroup::Reality, &last, entries.len());
        let all = datas(&rows);
        assert!(all.contains(&"xp:reality:1"), "末页有上页: {all:?}");
        assert!(!all.contains(&"xp:reality:3"), "末页没有下页: {all:?}");

        let small = config_browser::paginate(entries, 1);
        let rows = page_rows(ConfigGroup::Reality, &small, 5);
        let all = datas(&rows);
        assert!(
            !all.iter().any(|d| d.starts_with("xn:")),
            "5 条的组不该出现「删最旧 10 个」: {all:?}"
        );
        assert!(all.contains(&"xg:reality"));
    }

    /// T11：`xn:` 选出的必须是 ts 最小的 N 个；旧名文件（ts=None）排最后，也最先被删。
    #[test]
    fn test_oldest_entries_are_the_smallest_ts() {
        let legacy = "batch_reality_inbounds.json";
        let mut entries: Vec<Entry> = (0..3)
            .map(|i| browser_entry(&batch_name(i), Some(TS_BASE + i)))
            .collect();
        entries.push(browser_entry(legacy, None));

        let grouped = config_browser::group_entries(entries);
        let entries = &grouped[0].1;
        let oldest: Vec<&str> = oldest_entries(entries, 2)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            oldest,
            vec![batch_name(0).as_str(), legacy],
            "ts 最小 + 无时间戳的旧文件优先"
        );
        assert_eq!(
            oldest_entries(entries, 99).len(),
            entries.len(),
            "N 超过总数不能 panic"
        );
        assert!(oldest_entries(entries, 0).is_empty());
    }

    /// 确认页要能回到原页码：按组内排序位置换算，找不到就回第 1 页。
    #[test]
    fn test_entry_page_maps_position_to_page() {
        let grouped = config_browser::group_entries(reality_entries());
        let entries = &grouped[0].1;
        assert_eq!(entry_page(entries, &entries[0].name), 1);
        assert_eq!(
            entry_page(entries, &entries[config_browser::PAGE_SIZE].name),
            2
        );
        assert_eq!(entry_page(entries, "missing_inbounds.json"), 1);
    }

    /// 确认页的跳跃段文案：没有 hop 段显示「—」，否则是主端口 + 99。
    #[test]
    fn test_hop_ranges_text() {
        assert_eq!(hop_ranges(&[]), "—");
        assert_eq!(hop_ranges(&[10000]), "10000–10099");
        assert_eq!(hop_ranges(&[10000, 20000]), "10000–10099, 20000–20099");
    }

    /// Spec §8 T1：最坏文件名下所有新回调都必须 ≤64 字节。
    #[test]
    fn test_delete_browser_callbacks_fit_64_bytes() {
        let worst = worst_name();
        assert_eq!(worst.len(), 54, "预算表基准");
        for data in [
            format!("xf:{worst}"),
            format!("xc:{worst}"),
            "xd:xray_hysteria2".to_string(),
            "xp:xray_hysteria2:99".to_string(),
            "xn:xray_hysteria2:500".to_string(),
            "xny:xray_hysteria2:500".to_string(),
            "xg:xray_hysteria2".to_string(),
            "xgy:xray_hysteria2".to_string(),
        ] {
            assert!(data.len() <= 64, "{data} 共 {} 字节", data.len());
        }
    }

    /// 拼路径永远落在配置目录里：回调名不可能把删除引到别处。
    #[test]
    fn test_config_path_stays_inside_the_config_dir() {
        let path = config_path(&batch_name(0));
        assert_eq!(
            path,
            std::path::Path::new(crate::core::paths::xray::CONF_DIR).join(batch_name(0))
        );
        assert!(path.starts_with(crate::core::paths::xray::CONF_DIR));
    }
}
