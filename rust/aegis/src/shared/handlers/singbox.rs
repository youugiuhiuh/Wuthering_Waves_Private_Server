use std::sync::Arc;

use tokio::time::{Duration, sleep};

use crate::common::{BotAdapter, InlineButton, Markup, MessageContent, MessageId, TargetId};
use crate::core::singbox::hysteria2::{Hy2LinkStyle, Hysteria2ObfsType};
use crate::core::singbox::routing::SingBoxRoutingManager;
use crate::core::singbox::{SingBoxConfigManager, SingBoxInstaller, SingBoxUpgradeManager};
use crate::core::system::SystemMonitor;
use crate::core::types::{BatchCreationResult, IpVersion};
use crate::shared::config_browser::{
    ConfigGroup, Entry, PAGE_SIZE, Page, format_ts, group_entries, label_from_config, paginate,
    parse_entry, sort_entries,
};
use crate::shared::types::{CallbackEvent, HandlerAction, HandlerResult};
use rust_i18n::t;

/// Send SingBox batch creation results through the adapter (supports routing):
/// header message, chunked link messages, summary message,
/// then best-effort auto-delete after 60 seconds.
pub async fn send_singbox_batch_result(
    adapter: Arc<dyn BotAdapter>,
    target: &TargetId,
    protocol_name: &str,
    result: &BatchCreationResult,
    note: Option<&str>,
) -> anyhow::Result<()> {
    let mut message_ids: Vec<String> = Vec::new();

    let mut header_msg = format!(
        "✅ <b>{} 批量创建完成</b>\n\n已创建 {} 个配置:\n📁 配置文件: <code>{}</code>\n\n",
        protocol_name,
        result.created_count,
        result.config_file.as_deref().unwrap_or("未知")
    );
    if let Some(note) = note {
        header_msg.push_str(note);
        header_msg.push_str("\n\n");
    }
    if let Ok(msg) = adapter
        .send_message(
            target,
            MessageContent {
                text: header_msg,
                markup: None,
            },
        )
        .await
    {
        message_ids.push(msg.0);
    }

    let mut combined_links = String::new();
    for link in &result.links {
        combined_links.push_str(link);
        combined_links.push_str("\n\n");
    }
    if !combined_links.is_empty()
        && let Ok(msg) = adapter
            .send_message(
                target,
                MessageContent {
                    text: combined_links,
                    markup: None,
                },
            )
            .await
    {
        message_ids.push(msg.0);
    }

    let result_msg = format!("✅ 批量创建完成！\n\n📊 生成数量: {}", result.created_count);
    if let Ok(msg) = adapter
        .send_message(
            target,
            MessageContent {
                text: result_msg,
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
                log::warn!("删除批量创建消息失败: {}", e);
            }
        }
    });

    Ok(())
}

/// 分组屏 / 组内页 / 确认页的 callback 前缀（64 字节预算见 `test_new_callback_ids_fit_telegram_budget`）。
const GROUP_SELECT_PREFIX: &str = "sd:";
const GROUP_PAGE_PREFIX: &str = "sp:";
const FILE_SELECT_PREFIX: &str = "sf:";
const FILE_CONFIRM_PREFIX: &str = "sc:";
const GROUP_OLDEST_CONFIRM_PREFIX: &str = "sn:";
const GROUP_OLDEST_EXEC_PREFIX: &str = "sny:";
const GROUP_ALL_CONFIRM_PREFIX: &str = "sg:";
const GROUP_ALL_EXEC_PREFIX: &str = "sgy:";

/// 上面八个前缀的统一清单，供 `shared/handlers/mod.rs::route_callback` 登记路由：
/// 漏登记会让点击在「没有任何报错」的情况下被丢弃。
pub(crate) const DEL_BROWSER_PREFIXES: [&str; 8] = [
    GROUP_SELECT_PREFIX,
    GROUP_PAGE_PREFIX,
    FILE_SELECT_PREFIX,
    FILE_CONFIRM_PREFIX,
    GROUP_OLDEST_CONFIRM_PREFIX,
    GROUP_OLDEST_EXEC_PREFIX,
    GROUP_ALL_CONFIRM_PREFIX,
    GROUP_ALL_EXEC_PREFIX,
];

/// 组内「删最旧 N 个」一次删多少；超出组大小时按组大小收敛（Spec §5.4）。
const GROUP_OLDEST_BATCH: usize = 10;

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 组的显示名。sing-box 只会生成 HY2 / TUIC，其余组只有手工放进配置目录的文件才会出现。
fn group_name(group: ConfigGroup) -> &'static str {
    match group {
        ConfigGroup::Reality => "Reality",
        ConfigGroup::Xhttp => "XHTTP",
        ConfigGroup::Kcp => "KCP",
        ConfigGroup::XrayHysteria2 => "HY2 (Xray)",
        ConfigGroup::Xdrive => "XDrive",
        ConfigGroup::Hy2 => "HY2",
        ConfigGroup::Tuic => "TUIC",
        ConfigGroup::Other => "Other",
    }
}

/// `sd:<key>` / `sg:<key>` / `sgy:<key>` → 组。未知 key 是过期或伪造的回调，一律 None。
fn parse_group(data: &str, prefix: &str) -> Option<ConfigGroup> {
    ConfigGroup::from_key(data.strip_prefix(prefix)?)
}

/// `sp:<key>:<page>` → (组, 页码)。页码 1 起算，0 与非数字都算非法。
fn parse_group_page(data: &str) -> Option<(ConfigGroup, usize)> {
    let (key, page) = data.strip_prefix(GROUP_PAGE_PREFIX)?.split_once(':')?;
    let page: usize = page.parse().ok().filter(|page| *page >= 1)?;
    ConfigGroup::from_key(key).map(|group| (group, page))
}

/// `sn:<key>:<n>` / `sny:<key>:<n>` → (组, 条数)。n 为 0 或非数字都算非法。
fn parse_group_count(data: &str, prefix: &str) -> Option<(ConfigGroup, usize)> {
    let (key, count) = data.strip_prefix(prefix)?.split_once(':')?;
    let count: usize = count.parse().ok().filter(|count| *count >= 1)?;
    ConfigGroup::from_key(key).map(|group| (group, count))
}

/// `sf:<name>` / `sc:<name>` → 完整 basename。空名非法：放行就等于「选中全部」。
fn parse_file_name<'a>(data: &'a str, prefix: &str) -> Option<&'a str> {
    data.strip_prefix(prefix).filter(|name| !name.is_empty())
}

/// 组级删除回调 → (组, 要删的最旧条数)；整组删除用 `usize::MAX` 表示不限。
fn parse_group_delete(data: &str) -> Option<(ConfigGroup, usize)> {
    if data.starts_with(GROUP_OLDEST_EXEC_PREFIX) {
        parse_group_count(data, GROUP_OLDEST_EXEC_PREFIX)
    } else {
        parse_group(data, GROUP_ALL_EXEC_PREFIX).map(|group| (group, usize::MAX))
    }
}

/// 在「当前列表」里按 basename 精确匹配出目录内真实路径。
/// 匹配不到就是 None——绝不回退到下标，那正是删错文件的根因（Spec §0 R3）。
fn resolve_path(paths: &[String], name: &str) -> Option<String> {
    paths.iter().find(|path| basename(path) == name).cloned()
}

/// 在当前条目列表里按完整名字定位同一条；列表已经变了就是 None。
fn resolve_entry<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries.iter().find(|entry| entry.name == name)
}

/// 条目在其所属组里的页码（1 起算）；不在列表里退回第 1 页。
fn page_of(entries: &[Entry], name: &str) -> usize {
    let Some(entry) = resolve_entry(entries, name) else {
        return 1;
    };
    entries
        .iter()
        .filter(|other| other.group == entry.group)
        .position(|other| other.name == name)
        .map_or(1, |index| index / PAGE_SIZE + 1)
}

/// 组内最旧 N 条：条目按 ts 降序排列（None 在末尾），末尾即最旧；N 超过组大小就取整组。
fn oldest_of_group(entries: &[Entry], group: ConfigGroup, n: usize) -> Vec<&Entry> {
    entries
        .iter()
        .filter(|entry| entry.group == group)
        .rev()
        .take(n)
        .collect()
}

/// 把条目还原成目录内真实路径；列表里已经没有的条目直接丢弃，绝不拿它换别的文件。
fn collect_paths(paths: &[String], entries: &[&Entry]) -> Vec<std::path::PathBuf> {
    entries
        .iter()
        .filter_map(|entry| resolve_path(paths, &entry.name))
        .map(std::path::PathBuf::from)
        .collect()
}

/// 读不到文件或 JSON 坏时按空配置取退化标签（`{proto} · {name}`），条目不能从列表里消失。
fn label_for(name: &str, raw: Option<&str>) -> String {
    match raw.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok()) {
        Some(json) => label_from_config(name, &json, true),
        None => label_from_config(name, &serde_json::Value::Null, true),
    }
}

/// 构建条目列表：文件名定分组与时间，读 JSON 出可识别标签，最后按时间排序。
async fn build_entries(paths: &[String]) -> Vec<Entry> {
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let name = basename(path);
        let (group, ts) = parse_entry(name);
        let raw = tokio::fs::read_to_string(path).await.ok();
        entries.push(Entry {
            name: name.to_string(),
            group,
            ts,
            label: label_for(name, raw.as_deref()),
        });
    }
    sort_entries(&mut entries);
    entries
}

/// 组行文本里的可变部分：显示名、条数、组内最新时间。
fn group_row_parts(group: ConfigGroup, entries: &[Entry]) -> (String, String, String) {
    let latest = entries.iter().filter_map(|entry| entry.ts).max();
    (
        group_name(group).to_string(),
        entries.len().to_string(),
        format_ts(latest),
    )
}

fn group_rows(grouped: &[(ConfigGroup, Vec<Entry>)]) -> Vec<Vec<InlineButton>> {
    grouped
        .iter()
        .map(|(group, entries)| {
            let (name, count, latest) = group_row_parts(*group, entries);
            // 整组都是旧名（无时间戳）时不渲染「最新 —」：那个破折号看着像没做完。
            let text = if entries.iter().any(|entry| entry.ts.is_some()) {
                t!("menu.singbox_group_row", "0" => name, "1" => count, "2" => latest)
            } else {
                t!("menu.singbox_group_row_no_time", "0" => name, "1" => count)
            };
            vec![InlineButton {
                text: text.into_owned(),
                data: format!("{GROUP_SELECT_PREFIX}{}", group.key()),
            }]
        })
        .collect()
}

/// 组内页的条目行；data 带完整文件名，所以点哪条删哪条。
fn entry_rows(page: &Page<'_>) -> Vec<Vec<InlineButton>> {
    page.items
        .iter()
        .map(|entry| {
            vec![InlineButton {
                text: format!("🗑 {} · {}", format_ts(entry.ts), entry.label),
                data: format!("{FILE_SELECT_PREFIX}{}", entry.name),
            }]
        })
        .collect()
}

/// 上一页 / 下一页行；只有一页时为空。
fn page_nav_row(group: ConfigGroup, page: &Page<'_>) -> Vec<InlineButton> {
    let mut row = Vec::new();
    if page.page > 1 {
        row.push(InlineButton {
            text: t!("menu.singbox_page_prev").into(),
            data: format!("{GROUP_PAGE_PREFIX}{}:{}", group.key(), page.page - 1),
        });
    }
    if page.page < page.total_pages {
        row.push(InlineButton {
            text: t!("menu.singbox_page_next").into(),
            data: format!("{GROUP_PAGE_PREFIX}{}:{}", group.key(), page.page + 1),
        });
    }
    row
}

/// 确认页按钮：确认执行 + 返回来源页。
fn confirm_rows(exec_data: String, back_data: String) -> Vec<Vec<InlineButton>> {
    vec![
        vec![InlineButton {
            // Spec §7 没有菜单级的「确认删除」按钮 key，复用 xray 侧的同一句文案（三语齐备）。
            text: t!("xray.confirm_delete").into(),
            data: exec_data,
        }],
        vec![InlineButton {
            text: t!("menu.singbox_back_to_group").into(),
            data: back_data,
        }],
    ]
}

/// 确认页的端口列：hysteria2 主端口（TUIC 等没有 hy2 inbound 的文件显示「—」）。
fn ports_text(ports: &[u16]) -> String {
    if ports.is_empty() {
        return "—".to_string();
    }
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// 确认页的 hop 段列：每个主端口占 (p+1, p+99)，与 `cleanup_hysteria2_ports` 的释放范围一致。
fn hop_text(ports: &[u16]) -> String {
    if ports.is_empty() {
        return "—".to_string();
    }
    ports
        .iter()
        .map(|port| format!("{}-{}", port + 1, port + 99))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 组级删除的确认页：把要删的组与条数摊开，确认后才真正动手。
async fn confirm_group_delete(
    event: &CallbackEvent,
    group: ConfigGroup,
    count: usize,
    exec_data: String,
) -> HandlerResult {
    event
        .adapter
        .edit_message(
            &event.target,
            &event.msg_id,
            MessageContent {
                text: t!(
                    "menu.singbox_del_group_confirm",
                    "0" => group_name(group),
                    "1" => count.to_string()
                )
                .into_owned(),
                markup: Some(Markup {
                    buttons: confirm_rows(
                        exec_data,
                        format!("{GROUP_PAGE_PREFIX}{}:1", group.key()),
                    ),
                }),
            },
        )
        .await?;
    Ok(HandlerAction::Done)
}

pub async fn handle(event: &CallbackEvent) -> HandlerResult {
    let data = event.data.as_str();

    match data {
        "m_singbox_mgmt" => {
            let is_installed = SingBoxInstaller::is_installed().await;
            let inbounds = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();
            let mut rows = Vec::new();

            if !is_installed {
                rows.push(vec![InlineButton {
                    text: t!("menu.singbox_install").into(),
                    data: "sb_install".into(),
                }]);
                event
                    .adapter
                    .edit_message(
                        &event.target,
                        &event.msg_id,
                        MessageContent {
                            text: t!("menu.singbox_not_installed").into_owned(),
                            markup: Some(Markup { buttons: rows }),
                        },
                    )
                    .await?;
            } else if inbounds.is_empty() {
                rows.push(vec![
                    InlineButton {
                        text: t!("menu.singbox_h2_batch").into(),
                        data: "sb_h2_init".into(),
                    },
                    InlineButton {
                        text: t!("menu.singbox_tu_batch").into(),
                        data: "sb_tu_init".into(),
                    },
                ]);
                rows.push(vec![InlineButton {
                    text: t!("menu.singbox_routing_mgmt_btn").into(),
                    data: "m_sb_routing".into(),
                }]);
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
                            text: t!("menu.singbox_no_config").into_owned(),
                            markup: Some(Markup { buttons: rows }),
                        },
                    )
                    .await?;
            } else {
                for (i, path) in inbounds.iter().enumerate() {
                    let filename = path.split('/').next_back().unwrap_or("Unknown");
                    rows.push(vec![InlineButton {
                        text: format!("📁 {}", filename),
                        data: format!("sb_l:{}", i),
                    }]);
                }
                rows.push(vec![InlineButton {
                    text: t!("menu.singbox_delete_mgmt").into(),
                    data: "sb_del_cfg".into(),
                }]);
                rows.push(vec![InlineButton {
                    text: t!("menu.singbox_routing_mgmt_btn").into(),
                    data: "m_sb_routing".into(),
                }]);
                rows.push(vec![
                    InlineButton {
                        text: t!("menu.singbox_h2_batch").into(),
                        data: "sb_h2_init".into(),
                    },
                    InlineButton {
                        text: t!("menu.singbox_tu_batch").into(),
                        data: "sb_tu_init".into(),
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
                            text: t!("menu.singbox_mgmt_select").into_owned(),
                            markup: Some(Markup { buttons: rows }),
                        },
                    )
                    .await?;
            }

            Ok(HandlerAction::Done)
        }

        "sb_install" => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_installing").into_owned()),
                )
                .await?;

            let adapter = event.adapter.clone();
            let target = event.target.clone();
            tokio::spawn(async move {
                match SingBoxInstaller::install().await {
                    Ok(_) => {
                        let _ = adapter
                            .send_message(
                                &target,
                                MessageContent {
                                    text: t!("menu.singbox_install_success").into_owned(),
                                    markup: None,
                                },
                            )
                            .await;
                    }
                    Err(e) => {
                        let _ = adapter
                            .send_message(
                                &target,
                                MessageContent {
                                    text: t!(
                                        "menu.singbox_install_fail",
                                        "0" => e.to_string()
                                    )
                                    .into_owned(),
                                    markup: None,
                                },
                            )
                            .await;
                    }
                }
            });

            Ok(HandlerAction::Done)
        }

        "sb_upgrade_latest" => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_upgrade_checking").into_owned()),
                )
                .await?;
            let adapter = event.adapter.clone();
            let target = event.target.clone();
            tokio::spawn(async move {
                if let Err(err) =
                    SingBoxUpgradeManager::run_upgrade(None, adapter.as_ref(), &target).await
                {
                    let _ = adapter
                        .send_message(
                            &target,
                            MessageContent {
                                text: t!("menu.singbox_upgrade_fail", "0" => err.to_string())
                                    .into_owned(),
                                markup: None,
                            },
                        )
                        .await;
                }
            });
            Ok(HandlerAction::Done)
        }

        "sb_upgrade_tags" => {
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.version_tags").into_owned()),
                )
                .await?;

            let reply = async {
                let manager = SingBoxUpgradeManager::new()?;
                let current = SingBoxUpgradeManager::current_version()
                    .await
                    .unwrap_or_else(|| t!("menu.singbox_upgrade_unknown_size").to_string());
                let tags = manager.fetch_recent_tags(5).await?;
                Ok::<_, anyhow::Error>((tags, current))
            }
            .await;

            match reply {
                Ok((tags, current)) if !tags.is_empty() => {
                    let mut buttons = Vec::new();
                    for tag in &tags {
                        buttons.push(vec![InlineButton {
                            text: format!("⬆️ {}", tag),
                            data: format!("sb_tag:{}", tag),
                        }]);
                    }
                    buttons.push(vec![InlineButton {
                        text: t!("menu.back_settings").into(),
                        data: "a_wwps_box_menu".into(),
                    }]);
                    event
                        .adapter
                        .edit_message(
                            &event.target,
                            &event.msg_id,
                            MessageContent {
                                text: t!(
                                    "menu.singbox_upgrade_tags_title",
                                    "0" => &current
                                )
                                .into_owned(),
                                markup: Some(Markup { buttons }),
                            },
                        )
                        .await?;
                }
                Ok(_) => {
                    event
                        .adapter
                        .edit_message(
                            &event.target,
                            &event.msg_id,
                            MessageContent {
                                text: t!("menu.no_version_found").into_owned(),
                                markup: None,
                            },
                        )
                        .await?;
                }
                Err(err) => {
                    event
                        .adapter
                        .edit_message(
                            &event.target,
                            &event.msg_id,
                            MessageContent {
                                text: t!("menu.singbox_upgrade_fail", "0" => err.to_string())
                                    .into_owned(),
                                markup: None,
                            },
                        )
                        .await?;
                }
            }

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_tag:") => {
            let tag = d.strip_prefix("sb_tag:").unwrap_or("").to_string();
            if tag.is_empty() {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.version_tag_empty").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }

            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_upgrade_checking").into_owned()),
                )
                .await?;

            let adapter = event.adapter.clone();
            let target = event.target.clone();
            tokio::spawn(async move {
                if let Err(err) =
                    SingBoxUpgradeManager::run_upgrade(Some(tag), adapter.as_ref(), &target).await
                {
                    let _ = adapter
                        .send_message(
                            &target,
                            MessageContent {
                                text: t!("menu.singbox_upgrade_fail", "0" => err.to_string())
                                    .into_owned(),
                                markup: None,
                            },
                        )
                        .await;
                }
            });
            Ok(HandlerAction::Done)
        }

        "sb_h2_init" => {
            let has_ipv6 = SystemMonitor::get_public_ipv6().await.is_ok();
            let mut rows = vec![vec![InlineButton {
                text: "🌐 IPv4".into(),
                data: "sb_h2_ip:4".into(),
            }]];
            if has_ipv6 {
                rows[0].push(InlineButton {
                    text: "🌐 IPv6".into(),
                    data: "sb_h2_ip:6".into(),
                });
            }
            rows.push(vec![InlineButton {
                text: t!("menu.back_user").into(),
                data: "m_singbox_mgmt".into(),
            }]);

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: format!(
                            "{}\n\n{}",
                            t!("menu.singbox_h2_batch_title"),
                            t!("menu.singbox_h2_batch_ip")
                        ),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        "sb_tu_init" => {
            let has_ipv6 = SystemMonitor::get_public_ipv6().await.is_ok();
            let mut rows = vec![vec![InlineButton {
                text: "🌐 IPv4".into(),
                data: "sb_tu_ip:4".into(),
            }]];
            if has_ipv6 {
                rows[0].push(InlineButton {
                    text: "🌐 IPv6".into(),
                    data: "sb_tu_ip:6".into(),
                });
            }
            rows.push(vec![InlineButton {
                text: t!("menu.back_user").into(),
                data: "m_singbox_mgmt".into(),
            }]);

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: format!(
                            "{}\n\n{}",
                            t!("menu.singbox_tu_batch_title"),
                            t!("menu.singbox_tu_batch_ip")
                        ),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_h2_ip:") => {
            let ip_ver = d.strip_prefix("sb_h2_ip:").unwrap_or("4");
            let ip_display = if ip_ver == "4" { "IPv4" } else { "IPv6" };
            let rows = vec![
                vec![
                    InlineButton {
                        text: "1".into(),
                        data: format!("sb_h2_obfs:{}:1", ip_ver),
                    },
                    InlineButton {
                        text: "3".into(),
                        data: format!("sb_h2_obfs:{}:3", ip_ver),
                    },
                    InlineButton {
                        text: "5".into(),
                        data: format!("sb_h2_obfs:{}:5", ip_ver),
                    },
                ],
                vec![
                    InlineButton {
                        text: "10".into(),
                        data: format!("sb_h2_obfs:{}:10", ip_ver),
                    },
                    InlineButton {
                        text: "20".into(),
                        data: format!("sb_h2_obfs:{}:20", ip_ver),
                    },
                    InlineButton {
                        text: "50".into(),
                        data: format!("sb_h2_obfs:{}:50", ip_ver),
                    },
                ],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "sb_h2_init".into(),
                }],
            ];

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!("menu.singbox_h2_qty_title", "0" => ip_display).into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_h2_obfs:") => {
            let parts: Vec<&str> = d
                .strip_prefix("sb_h2_obfs:")
                .unwrap_or("")
                .split(':')
                .collect();
            if parts.len() != 2 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_param_error").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            let ip_ver = parts[0];
            let count = parts[1];
            let ip_display = if ip_ver == "4" { "IPv4" } else { "IPv6" };

            let rows = vec![
                vec![InlineButton {
                    text: t!("menu.singbox_h2_obfs_enable").into(),
                    data: format!("sb_h2_obfs_type:{}:{}", ip_ver, count),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_h2_obfs_disable").into(),
                    data: format!("sb_h2_hop:{}:{}:0", ip_ver, count),
                }],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "sb_h2_init".into(),
                }],
            ];

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!(
                            "menu.singbox_h2_obfs_title",
                            "0" => ip_display,
                            "1" => count
                        )
                        .into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_h2_obfs_type:") => {
            let parts: Vec<&str> = d
                .strip_prefix("sb_h2_obfs_type:")
                .unwrap_or("")
                .split(':')
                .collect();
            if parts.len() != 2 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_param_error").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            let ip_ver = parts[0];
            let count = parts[1];
            let ip_display = if ip_ver == "4" { "IPv4" } else { "IPv6" };

            let rows = vec![
                vec![InlineButton {
                    text: t!("menu.singbox_h2_obfs_type_salamander").into(),
                    data: format!("sb_h2_hop:{}:{}:1", ip_ver, count),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_h2_obfs_type_gecko").into(),
                    data: format!("sb_h2_hop:{}:{}:2", ip_ver, count),
                }],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: format!("sb_h2_obfs:{}:{}", ip_ver, count),
                }],
            ];

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!(
                            "menu.singbox_h2_obfs_type_title",
                            "0" => ip_display,
                            "1" => count
                        )
                        .into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_h2_hop:") => {
            let parts: Vec<&str> = d
                .strip_prefix("sb_h2_hop:")
                .unwrap_or("")
                .split(':')
                .collect();
            if parts.len() != 3 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_param_error").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            let ip_ver = parts[0];
            let count = parts[1];
            let obfs_enabled = parts[2];
            let ip_display = if ip_ver == "4" { "IPv4" } else { "IPv6" };
            let obfs_status = match obfs_enabled {
                "2" => t!("menu.singbox_h2_obfs_gecko").to_string(),
                "1" => t!("menu.singbox_h2_obfs_salamander").to_string(),
                _ => t!("menu.singbox_h2_obfs_disabled").to_string(),
            };
            let title = format!(
                "⚡ {} | {} {}\n\n{}",
                ip_display,
                t!("menu.singbox_h2_qty", "0" => count),
                obfs_status,
                t!("menu.singbox_h2_hop_title"),
            );

            let rows = vec![
                vec![InlineButton {
                    text: t!("menu.singbox_h2_hop_disable").into(),
                    data: format!("sb_h2_exec:{}:{}:{}:0:", ip_ver, count, obfs_enabled),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_h2_hop_enable_singbox").into(),
                    data: format!(
                        "sb_h2_exec:{}:{}:{}:1:official",
                        ip_ver, count, obfs_enabled
                    ),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_h2_hop_enable_v2rayn").into(),
                    data: format!("sb_h2_exec:{}:{}:{}:1:v2rayn", ip_ver, count, obfs_enabled),
                }],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: format!("sb_h2_obfs:{}:{}", ip_ver, count),
                }],
            ];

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

        d if d.starts_with("sb_tu_ip:") => {
            let ip_ver = d.strip_prefix("sb_tu_ip:").unwrap_or("4");
            let ip_display = if ip_ver == "4" { "IPv4" } else { "IPv6" };
            let rows = vec![
                vec![
                    InlineButton {
                        text: "1".into(),
                        data: format!("sb_tu_exec:{}:1", ip_ver),
                    },
                    InlineButton {
                        text: "3".into(),
                        data: format!("sb_tu_exec:{}:3", ip_ver),
                    },
                    InlineButton {
                        text: "5".into(),
                        data: format!("sb_tu_exec:{}:5", ip_ver),
                    },
                ],
                vec![
                    InlineButton {
                        text: "10".into(),
                        data: format!("sb_tu_exec:{}:10", ip_ver),
                    },
                    InlineButton {
                        text: "20".into(),
                        data: format!("sb_tu_exec:{}:20", ip_ver),
                    },
                    InlineButton {
                        text: "50".into(),
                        data: format!("sb_tu_exec:{}:50", ip_ver),
                    },
                ],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "sb_tu_init".into(),
                }],
            ];

            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!("menu.singbox_tu_qty_title", "0" => ip_display).into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_h2_exec:") => {
            let parts: Vec<&str> = d
                .strip_prefix("sb_h2_exec:")
                .unwrap_or("")
                .split(':')
                .collect();
            if parts.len() != 5 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_param_error").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            let ip_ver = parts[0];
            let count: usize = parts[1].parse().unwrap_or(1);
            let obfs_type = match parts[2] {
                "1" => Some(Hysteria2ObfsType::Salamander),
                "2" => Some(Hysteria2ObfsType::Gecko),
                _ => None,
            };
            let hopping_enabled: bool = parts[3] == "1";
            let link_style = match parts[4] {
                "v2rayn" => Hy2LinkStyle::V2rayN,
                _ => Hy2LinkStyle::Official,
            };
            let ip_version = if ip_ver == "6" {
                IpVersion::IPv6
            } else {
                IpVersion::IPv4
            };

            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_creating").into_owned()),
                )
                .await?;

            let adapter = event.adapter.clone();
            let target = event.target.clone();
            let is_gecko = matches!(obfs_type, Some(Hysteria2ObfsType::Gecko));

            tokio::spawn(async move {
                match SingBoxConfigManager::batch_create_hysteria2(
                    count,
                    ip_version,
                    obfs_type,
                    hopping_enabled,
                    link_style,
                )
                .await
                {
                    Ok(result) => {
                        let note = if is_gecko {
                            Some(t!("menu.singbox_h2_gecko_note").to_string())
                        } else {
                            None
                        };
                        if let Err(e) = send_singbox_batch_result(
                            adapter.clone(),
                            &target,
                            "Hysteria2",
                            &result,
                            note.as_deref(),
                        )
                        .await
                        {
                            log::warn!("发送批量创建结果失败: {}", e);
                        }
                    }
                    Err(e) => {
                        let _ = adapter
                            .send_message(
                                &target,
                                MessageContent {
                                    text: t!("menu.singbox_create_fail", "0" => e.to_string())
                                        .into_owned(),
                                    markup: None,
                                },
                            )
                            .await;
                    }
                }
            });

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_tu_exec:") => {
            let parts: Vec<&str> = d
                .strip_prefix("sb_tu_exec:")
                .unwrap_or("")
                .split(':')
                .collect();
            if parts.len() != 2 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_param_error").into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            let ip_ver = parts[0];
            let count: usize = parts[1].parse().unwrap_or(1);
            let ip_version = if ip_ver == "6" {
                IpVersion::IPv6
            } else {
                IpVersion::IPv4
            };

            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_creating").into_owned()),
                )
                .await?;

            let adapter = event.adapter.clone();
            let target = event.target.clone();

            tokio::spawn(async move {
                match SingBoxConfigManager::batch_create_tuic(count, ip_version).await {
                    Ok(result) => {
                        if let Err(e) = send_singbox_batch_result(
                            adapter.clone(),
                            &target,
                            "TUIC",
                            &result,
                            None,
                        )
                        .await
                        {
                            log::warn!("发送批量创建结果失败: {}", e);
                        }
                    }
                    Err(e) => {
                        let _ = adapter
                            .send_message(
                                &target,
                                MessageContent {
                                    text: t!("menu.singbox_create_fail", "0" => e.to_string())
                                        .into_owned(),
                                    markup: None,
                                },
                            )
                            .await;
                    }
                }
            });

            Ok(HandlerAction::Done)
        }

        "m_sb_routing" => {
            let rules = SingBoxRoutingManager::get_all_with_status()
                .await
                .map_err(|e| anyhow::anyhow!("获取路由规则失败: {}", e))?;
            let active_count = rules.iter().filter(|(_, enabled)| *enabled).count();
            let mut text = t!("menu.singbox_routing_title").to_string();
            text.push_str(&format!(
                "\n\n{}",
                t!("menu.singbox_routing_active_count", "count" => active_count.to_string())
            ));

            let mut rows: Vec<Vec<InlineButton>> = rules
                .iter()
                .map(|(def, enabled)| {
                    let i18n_key = format!("xray.routing_rule_{}", def.id);
                    let name = t!(i18n_key.as_str());
                    let icon = if *enabled { "✅" } else { "⬜" };
                    vec![InlineButton {
                        text: format!("{} {}", icon, name),
                        data: format!("sb_routing_toggle:{}", def.id),
                    }]
                })
                .collect();

            rows.push(vec![InlineButton {
                text: t!("menu.back").into(),
                data: "m_singbox_mgmt".into(),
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

        d if d.starts_with("sb_routing_toggle:") => {
            let rule_id = d.strip_prefix("sb_routing_toggle:").unwrap_or("");
            if rule_id.is_empty() {
                return Ok(HandlerAction::Redirect("m_sb_routing".to_string()));
            }
            match SingBoxRoutingManager::toggle(rule_id).await {
                Ok(enabled) => {
                    let i18n_key = format!("xray.routing_rule_{}", rule_id);
                    let name = t!(i18n_key.as_str());
                    let msg = if enabled {
                        t!("menu.singbox_routing_toggled_on", "name" => name)
                    } else {
                        t!("menu.singbox_routing_toggled_off", "name" => name)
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
                            Some(format!(
                                "{}: {}",
                                t!("menu.singbox_routing_reload_failed"),
                                e
                            )),
                        )
                        .await?;
                }
            }
            Ok(HandlerAction::Redirect("m_sb_routing".to_string()))
        }

        "sb_del_cfg" => {
            let rows = vec![
                vec![InlineButton {
                    text: t!("menu.singbox_del_all").into(),
                    data: "sb_del_all_confirm".into(),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_del_count").into(),
                    data: "sb_del_count".into(),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_del_select").into(),
                    data: "sb_del_select".into(),
                }],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "m_singbox_mgmt".into(),
                }],
            ];
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!("menu.singbox_del_title").into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        "sb_del_all_confirm" => {
            let rows = vec![
                vec![InlineButton {
                    text: t!("menu.singbox_confirm_clear").into(),
                    data: "sb_del_all_exec".into(),
                }],
                vec![InlineButton {
                    text: t!("menu.singbox_cancel").into(),
                    data: "sb_del_cfg".into(),
                }],
            ];
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!("menu.singbox_confirm_del_all").into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        "sb_del_all_exec" => {
            match SingBoxConfigManager::delete_all_configurations().await {
                Ok(count) => {
                    if count > 0 {
                        // 删除与重载分离：状态变更在 delete_* 内完成，服务重载由调用方负责
                        if let Err(e) = SingBoxConfigManager::reload_service().await {
                            log::warn!("删除全部配置后重载 wwps-box 失败: {}", e);
                        }
                    }
                    event
                        .adapter
                        .answer_callback(
                            &event.target,
                            &event.callback_id,
                            Some(
                                t!(
                                    "menu.singbox_del_success_all",
                                    "0" => count.to_string()
                                )
                                .into_owned(),
                            ),
                        )
                        .await?;
                }
                Err(e) => {
                    event
                        .adapter
                        .answer_callback(
                            &event.target,
                            &event.callback_id,
                            Some(t!("menu.singbox_del_fail", "0" => e.to_string()).into_owned()),
                        )
                        .await?;
                }
            }
            Ok(HandlerAction::Redirect("sb_del_cfg".to_string()))
        }

        "sb_del_count" => {
            let rows = vec![
                vec![
                    InlineButton {
                        text: t!("menu.singbox_count_10").into(),
                        data: "sb_del_exec_count:10".into(),
                    },
                    InlineButton {
                        text: t!("menu.singbox_count_50").into(),
                        data: "sb_del_exec_count:50".into(),
                    },
                ],
                vec![
                    InlineButton {
                        text: t!("menu.singbox_count_100").into(),
                        data: "sb_del_exec_count:100".into(),
                    },
                    InlineButton {
                        text: t!("menu.singbox_count_500").into(),
                        data: "sb_del_exec_count:500".into(),
                    },
                ],
                vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "sb_del_cfg".into(),
                }],
            ];
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!("menu.singbox_del_count_title").into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with("sb_del_exec_count:") => {
            let n: usize = d
                .strip_prefix("sb_del_exec_count:")
                .unwrap_or("0")
                .parse()
                .unwrap_or(0);

            match SingBoxConfigManager::delete_by_count(n).await {
                Ok(deleted) => {
                    if deleted > 0 {
                        // 删除与重载分离：状态变更在 delete_* 内完成，服务重载由调用方负责
                        if let Err(e) = SingBoxConfigManager::reload_service().await {
                            log::warn!("按数量删除配置后重载 wwps-box 失败: {}", e);
                        }
                    }
                    event
                        .adapter
                        .answer_callback(
                            &event.target,
                            &event.callback_id,
                            Some(
                                t!(
                                    "menu.singbox_del_success_count",
                                    "0" => deleted.to_string()
                                )
                                .into_owned(),
                            ),
                        )
                        .await?;
                }
                Err(e) => {
                    event
                        .adapter
                        .answer_callback(
                            &event.target,
                            &event.callback_id,
                            Some(t!("menu.singbox_del_fail", "0" => e.to_string()).into_owned()),
                        )
                        .await?;
                }
            }
            Ok(HandlerAction::Redirect("sb_del_cfg".to_string()))
        }

        "sb_del_select" => {
            let paths = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();

            if paths.is_empty() {
                // 可能是 redirect 目标（callback 已被回答过），重复 answer 失败不能中断。
                let _ = event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_no_files").into_owned()),
                    )
                    .await;
            } else {
                let mut rows = group_rows(&group_entries(build_entries(&paths).await));
                rows.push(vec![InlineButton {
                    text: t!("menu.back_user").into(),
                    data: "sb_del_cfg".into(),
                }]);
                event
                    .adapter
                    .edit_message(
                        &event.target,
                        &event.msg_id,
                        MessageContent {
                            text: t!("menu.singbox_group_title").into_owned(),
                            markup: Some(Markup { buttons: rows }),
                        },
                    )
                    .await?;
            }

            Ok(HandlerAction::Done)
        }

        d if d.starts_with(GROUP_SELECT_PREFIX) => match parse_group(d, GROUP_SELECT_PREFIX) {
            Some(group) => Ok(HandlerAction::Redirect(format!(
                "{GROUP_PAGE_PREFIX}{}:1",
                group.key()
            ))),
            None => Ok(HandlerAction::Done),
        },

        d if d.starts_with(GROUP_PAGE_PREFIX) => {
            let Some((group, page)) = parse_group_page(d) else {
                return Ok(HandlerAction::Done);
            };
            let paths = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();
            let grouped = group_entries(build_entries(&paths).await);
            let Some((_, group_list)) = grouped.iter().find(|(key, _)| *key == group) else {
                // 组已被删空：回分组屏，不渲染空列表
                return Ok(HandlerAction::Redirect("sb_del_select".to_string()));
            };
            let page = paginate(group_list, page);
            let mut rows = entry_rows(&page);
            let nav = page_nav_row(group, &page);
            if !nav.is_empty() {
                rows.push(nav);
            }
            let mut bulk = Vec::new();
            // 组本身就不比 N 大时，「删最旧 N 个」等价于「删全部」，隐掉以免误导。
            if group_list.len() > GROUP_OLDEST_BATCH {
                bulk.push(InlineButton {
                    text: t!("menu.singbox_del_group_n", "0" => GROUP_OLDEST_BATCH.to_string())
                        .into_owned(),
                    data: format!(
                        "{GROUP_OLDEST_CONFIRM_PREFIX}{}:{GROUP_OLDEST_BATCH}",
                        group.key()
                    ),
                });
            }
            bulk.push(InlineButton {
                text: t!("menu.singbox_del_group_all", "0" => group_list.len().to_string())
                    .into_owned(),
                data: format!("{GROUP_ALL_CONFIRM_PREFIX}{}", group.key()),
            });
            rows.push(bulk);
            rows.push(vec![InlineButton {
                text: t!("menu.back_user").into(),
                data: "sb_del_select".into(),
            }]);
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!(
                            "menu.singbox_page_title",
                            "0" => group_name(group),
                            "1" => page.page.to_string(),
                            "2" => page.total_pages.to_string(),
                            "3" => group_list.len().to_string()
                        )
                        .into_owned(),
                        markup: Some(Markup { buttons: rows }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with(FILE_SELECT_PREFIX) => {
            let Some(name) = parse_file_name(d, FILE_SELECT_PREFIX) else {
                return Ok(HandlerAction::Done);
            };
            let paths = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();
            let entries = build_entries(&paths).await;
            let (Some(entry), Some(path)) =
                (resolve_entry(&entries, name), resolve_path(&paths, name))
            else {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_del_fail", "0" => name).into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            };
            let ports = SingBoxConfigManager::extract_hysteria2_ports_from_config(&path)
                .await
                .unwrap_or_default();
            event
                .adapter
                .edit_message(
                    &event.target,
                    &event.msg_id,
                    MessageContent {
                        text: t!(
                            "menu.singbox_confirm_detail",
                            // label 含 SNI，name 是文件名：都来自磁盘内容，进 HTML 前必须转义。
                            "0" => crate::utils::escape_html(&entry.label),
                            "1" => crate::utils::escape_html(name),
                            "2" => ports_text(&ports),
                            "3" => hop_text(&ports)
                        )
                        .into_owned(),
                        markup: Some(Markup {
                            buttons: confirm_rows(
                                format!("{FILE_CONFIRM_PREFIX}{name}"),
                                format!(
                                    "{GROUP_PAGE_PREFIX}{}:{}",
                                    entry.group.key(),
                                    page_of(&entries, name)
                                ),
                            ),
                        }),
                    },
                )
                .await?;

            Ok(HandlerAction::Done)
        }

        d if d.starts_with(FILE_CONFIRM_PREFIX) => {
            let Some(name) = parse_file_name(d, FILE_CONFIRM_PREFIX) else {
                return Ok(HandlerAction::Done);
            };
            let paths = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();
            // 名字必须仍在当前列表里：匹配不到就一个文件都不删（Spec §0 R3）
            let deleted = match resolve_path(&paths, name) {
                Some(path) => {
                    SingBoxConfigManager::delete_files_at(&[std::path::PathBuf::from(path)]).await
                }
                None => 0,
            };
            if deleted == 0 {
                event
                    .adapter
                    .answer_callback(
                        &event.target,
                        &event.callback_id,
                        Some(t!("menu.singbox_del_fail", "0" => name).into_owned()),
                    )
                    .await?;
                return Ok(HandlerAction::Done);
            }
            // 删除与重载分离：状态变更在 delete_files_at 内完成，服务重载由调用方负责
            if let Err(e) = SingBoxConfigManager::reload_service().await {
                log::warn!("删除指定配置后重载 wwps-box 失败: {}", e);
            }
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(t!("menu.singbox_del_success_specific", "0" => name).into_owned()),
                )
                .await?;

            Ok(HandlerAction::Redirect(format!(
                "{GROUP_PAGE_PREFIX}{}:1",
                parse_entry(name).0.key()
            )))
        }

        d if d.starts_with(GROUP_OLDEST_CONFIRM_PREFIX) => {
            match parse_group_count(d, GROUP_OLDEST_CONFIRM_PREFIX) {
                Some((group, count)) => {
                    confirm_group_delete(
                        event,
                        group,
                        count,
                        format!("{GROUP_OLDEST_EXEC_PREFIX}{}:{count}", group.key()),
                    )
                    .await
                }
                None => Ok(HandlerAction::Done),
            }
        }

        d if d.starts_with(GROUP_ALL_CONFIRM_PREFIX) => {
            match parse_group(d, GROUP_ALL_CONFIRM_PREFIX) {
                Some(group) => {
                    let paths = SingBoxConfigManager::list_all_inbound_files()
                        .await
                        .unwrap_or_default();
                    let count = build_entries(&paths)
                        .await
                        .iter()
                        .filter(|entry| entry.group == group)
                        .count();
                    confirm_group_delete(
                        event,
                        group,
                        count,
                        format!("{GROUP_ALL_EXEC_PREFIX}{}", group.key()),
                    )
                    .await
                }
                None => Ok(HandlerAction::Done),
            }
        }

        d if d.starts_with(GROUP_OLDEST_EXEC_PREFIX) || d.starts_with(GROUP_ALL_EXEC_PREFIX) => {
            let Some((group, limit)) = parse_group_delete(d) else {
                return Ok(HandlerAction::Done);
            };
            let paths = SingBoxConfigManager::list_all_inbound_files()
                .await
                .unwrap_or_default();
            let entries = build_entries(&paths).await;
            let targets = oldest_of_group(&entries, group, limit);
            let deleted =
                SingBoxConfigManager::delete_files_at(&collect_paths(&paths, &targets)).await;
            if deleted > 0 {
                // 删除与重载分离：状态变更在 delete_files_at 内完成，服务重载由调用方负责
                if let Err(e) = SingBoxConfigManager::reload_service().await {
                    log::warn!("删除 Sing-box 分组配置后重载 wwps-box 失败: {}", e);
                }
            }
            event
                .adapter
                .answer_callback(
                    &event.target,
                    &event.callback_id,
                    Some(
                        t!("menu.singbox_del_success_group", "0" => deleted.to_string())
                            .into_owned(),
                    ),
                )
                .await?;

            Ok(HandlerAction::Redirect(format!(
                "{GROUP_PAGE_PREFIX}{}:1",
                group.key()
            )))
        }

        _ => Ok(HandlerAction::Done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec §5.3 的最坏文件名：前缀 21 + ts 10 + '_' 1 + uuid_short 8 + "_inbounds.json" 14 = 54。
    const WORST_NAME: &str = "batch_xray_hysteria2_1758970000_a1b2c3d4_inbounds.json";

    fn entry(name: &str, ts: Option<i64>) -> Entry {
        let (group, _) = parse_entry(name);
        Entry {
            name: name.to_string(),
            group,
            ts,
            label: name.to_string(),
        }
    }

    fn names<'a>(entries: &[&'a Entry]) -> Vec<&'a str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    /// `sf:` / `sc:` 只接受非空的完整文件名；空名若被放行就会退化成「选中全部」。
    #[test]
    fn test_file_callbacks_carry_full_name_or_none() {
        assert_eq!(
            parse_file_name("sf:batch_hy2_1.json", FILE_SELECT_PREFIX),
            Some("batch_hy2_1.json")
        );
        assert_eq!(
            parse_file_name("sc:batch_hy2_1.json", FILE_CONFIRM_PREFIX),
            Some("batch_hy2_1.json")
        );
        assert_eq!(parse_file_name("sf:", FILE_SELECT_PREFIX), None, "空名非法");
        assert_eq!(
            parse_file_name("sc:", FILE_CONFIRM_PREFIX),
            None,
            "空名非法"
        );
        assert_eq!(
            parse_file_name("sb_del_select", FILE_SELECT_PREFIX),
            None,
            "非文件回调"
        );
        assert_eq!(
            parse_file_name("sc:batch_hy2_1.json", FILE_SELECT_PREFIX),
            None,
            "前缀必须完整匹配，sc 不能被当成 sf"
        );
    }

    /// 组级回调：未知组、页码 0、缺字段、确认前缀与执行前缀混用，一律 None。
    #[test]
    fn test_group_callbacks_parse_or_reject() {
        assert_eq!(
            parse_group("sd:hy2", GROUP_SELECT_PREFIX),
            Some(ConfigGroup::Hy2)
        );
        assert_eq!(
            parse_group("sd:nope", GROUP_SELECT_PREFIX),
            None,
            "未知组是过期回调"
        );

        assert_eq!(parse_group_page("sp:tuic:3"), Some((ConfigGroup::Tuic, 3)));
        assert_eq!(parse_group_page("sp:tuic:0"), None, "页码从 1 起算");
        assert_eq!(parse_group_page("sp:tuic:x"), None, "非数字页码");
        assert_eq!(parse_group_page("sp:tuic"), None, "缺页码");
        assert_eq!(parse_group_page("sp:nope:1"), None, "未知组");

        assert_eq!(
            parse_group_count("sn:hy2:10", GROUP_OLDEST_CONFIRM_PREFIX),
            Some((ConfigGroup::Hy2, 10))
        );
        assert_eq!(
            parse_group_count("sny:hy2:10", GROUP_OLDEST_EXEC_PREFIX),
            Some((ConfigGroup::Hy2, 10))
        );
        assert_eq!(
            parse_group_count("sny:hy2:0", GROUP_OLDEST_EXEC_PREFIX),
            None,
            "0 条不是删除请求"
        );
        assert_eq!(
            parse_group_count("sn:hy2:10", GROUP_OLDEST_EXEC_PREFIX),
            None,
            "确认前缀不能当执行前缀"
        );
        assert_eq!(
            parse_group_count("sny:hy2:10", GROUP_OLDEST_CONFIRM_PREFIX),
            None,
            "执行前缀不能当确认前缀"
        );

        assert_eq!(
            parse_group_delete("sny:hy2:10"),
            Some((ConfigGroup::Hy2, 10))
        );
        assert_eq!(
            parse_group_delete("sgy:tuic"),
            Some((ConfigGroup::Tuic, usize::MAX)),
            "整组删除不限条数"
        );
        assert_eq!(
            parse_group_delete("sf:batch_hy2_1.json"),
            None,
            "文件回调不是组级删除"
        );
    }

    /// Spec §8 T1：所有新 callback id 在最坏文件名下都必须塞进 Telegram 的 64 字节上限。
    #[test]
    fn test_new_callback_ids_fit_telegram_budget() {
        for group in ConfigGroup::ORDER {
            let callbacks = [
                format!("{GROUP_SELECT_PREFIX}{}", group.key()),
                format!("{GROUP_PAGE_PREFIX}{}:99", group.key()),
                format!("{FILE_SELECT_PREFIX}{WORST_NAME}"),
                format!("{FILE_CONFIRM_PREFIX}{WORST_NAME}"),
                format!("{GROUP_OLDEST_CONFIRM_PREFIX}{}:999", group.key()),
                format!("{GROUP_OLDEST_EXEC_PREFIX}{}:999", group.key()),
                format!("{GROUP_ALL_CONFIRM_PREFIX}{}", group.key()),
                format!("{GROUP_ALL_EXEC_PREFIX}{}", group.key()),
            ];
            for data in callbacks {
                assert!(
                    data.len() <= 64,
                    "callback {data} = {} 字节，超出 64 字节上限",
                    data.len()
                );
            }
        }
    }

    /// Spec §8 T10：点哪条删哪条——命中必须就是那一条，名字不存在时绝不回退到别的条目。
    #[test]
    fn test_resolve_entry_matches_same_file_or_nothing() {
        let entries = vec![
            entry("batch_hy2_1758970000_aaaaaaaa.json", Some(1758970000)),
            entry("batch_tuic_1758970001_bbbbbbbb.json", Some(1758970001)),
        ];
        let found =
            resolve_entry(&entries, "batch_tuic_1758970001_bbbbbbbb.json").expect("存在即命中");
        assert_eq!(found.name, "batch_tuic_1758970001_bbbbbbbb.json");
        assert_eq!(found.ts, Some(1758970001), "命中的必须就是那一条");
        assert!(
            resolve_entry(&entries, "batch_hy2_1758970000_cccccccc.json").is_none(),
            "名字不存在必须 None，不能退到第 1 条"
        );
    }

    /// Spec §0 R3 的回归点：name → 真实路径只按 basename 精确匹配当前列表。
    #[test]
    fn test_resolve_path_matches_basename_only() {
        let paths = vec![
            "/opt/sing-box/conf/batch_hy2_1.json".to_string(),
            "/opt/sing-box/conf/batch_tuic_2.json".to_string(),
        ];
        assert_eq!(
            resolve_path(&paths, "batch_tuic_2.json").as_deref(),
            Some("/opt/sing-box/conf/batch_tuic_2.json")
        );
        assert_eq!(
            resolve_path(&paths, "batch_hy2_9.json"),
            None,
            "列表里没有就不删任何东西"
        );
        assert_eq!(
            resolve_path(&paths, "/opt/sing-box/conf/batch_hy2_1.json"),
            None,
            "只按 basename 匹配，整路径不算命中"
        );
        assert_eq!(
            resolve_path(&paths, "../batch_hy2_1.json"),
            None,
            "路径穿越不能命中"
        );
    }

    /// 组行必须带条数与组内最新时间；空组不出现。
    #[test]
    fn test_group_rows_show_count_and_latest_time() {
        let mut entries = vec![
            entry("batch_hy2_1758970000_aaaaaaaa.json", Some(1758970000)),
            entry("batch_hy2_1758960000_bbbbbbbb.json", Some(1758960000)),
            entry("batch_tuic_1758950000_cccccccc.json", Some(1758950000)),
        ];
        sort_entries(&mut entries);
        let grouped = group_entries(entries);

        let (name, count, latest) = group_row_parts(grouped[0].0, &grouped[0].1);
        assert_eq!(name, "HY2");
        assert_eq!(count, "2");
        assert_eq!(
            latest,
            format_ts(Some(1758970000)),
            "组行最新时间取组内最大值"
        );

        let rows = group_rows(&grouped);
        assert_eq!(rows.len(), 2, "空组不出现");
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].data, "sd:hy2");
        assert_eq!(rows[1][0].data, "sd:tuic");

        assert_eq!(
            group_row_parts(ConfigGroup::Other, &[entry("00_base.json", None)]),
            ("Other".to_string(), "1".to_string(), "—".to_string()),
            "无时间戳的组显示 —"
        );
    }

    /// 条目行 data 带完整文件名（无下标），每页最多 8 条，翻页回调指向相邻页。
    #[test]
    fn test_entry_rows_use_full_name_and_page_at_most_eight() {
        let mut entries: Vec<Entry> = (0..9)
            .map(|i| {
                entry(
                    &format!("batch_hy2_17589700{i:02}_aaaaaaaa.json"),
                    Some(1758970000 + i),
                )
            })
            .collect();
        sort_entries(&mut entries);

        let first = paginate(&entries, 1);
        assert_eq!(first.total_pages, 2);
        assert_eq!(first.items.len(), 8, "每页最多 8 条");
        assert!(first.items[0].name.contains("_1758970008_"), "新的排在最前");

        let rows = entry_rows(&first);
        assert_eq!(rows.len(), 8);
        assert_eq!(
            rows[0][0].data,
            format!("sf:{}", first.items[0].name),
            "data 带完整文件名"
        );
        assert!(
            rows.iter()
                .flatten()
                .all(|button| !button.data.starts_with("sb_del_file")
                    && !button.data["sf:".len()..]
                        .bytes()
                        .all(|b| b.is_ascii_digit())),
            "不得保留下标式回调"
        );

        let nav = page_nav_row(ConfigGroup::Hy2, &first);
        assert_eq!(nav.len(), 1, "第 1 页只有下一页");
        assert_eq!(nav[0].data, "sp:hy2:2");

        let second = paginate(&entries, 2);
        assert_eq!(entry_rows(&second).len(), 1);
        let nav = page_nav_row(ConfigGroup::Hy2, &second);
        assert_eq!(nav.len(), 1, "末页只有上一页");
        assert_eq!(nav[0].data, "sp:hy2:1");
    }

    /// Spec §8 T11：组内「删最旧 N」选出的必须是 ts 最小的 N 个，且不越组。
    #[test]
    fn test_oldest_of_group_takes_smallest_timestamps() {
        let mut entries = vec![
            entry("batch_hy2_1758970000_aaaaaaaa.json", Some(1758970000)),
            entry("batch_hy2_1758960000_bbbbbbbb.json", Some(1758960000)),
            entry("batch_hy2_1758950000_cccccccc.json", Some(1758950000)),
            entry("batch_tuic_1758940000_dddddddd.json", Some(1758940000)),
        ];
        sort_entries(&mut entries);

        let oldest = oldest_of_group(&entries, ConfigGroup::Hy2, 2);
        assert_eq!(
            names(&oldest),
            vec![
                "batch_hy2_1758950000_cccccccc.json",
                "batch_hy2_1758960000_bbbbbbbb.json"
            ],
            "ts 最小的 2 个"
        );
        assert_eq!(
            oldest_of_group(&entries, ConfigGroup::Hy2, 99).len(),
            3,
            "N 超过组大小只取整组"
        );
        assert!(
            oldest_of_group(&entries, ConfigGroup::Other, 1).is_empty(),
            "别的组一条都不能带进来"
        );

        let mut with_legacy = vec![
            entry("batch_hy2_1758970000_aaaaaaaa.json", Some(1758970000)),
            entry("batch_hy2_legacy.json", None),
        ];
        sort_entries(&mut with_legacy);
        assert_eq!(
            names(&oldest_of_group(&with_legacy, ConfigGroup::Hy2, 1)),
            vec!["batch_hy2_legacy.json"],
            "无时间戳的旧文件算最旧，不能被漏掉"
        );
    }

    /// 组级删除只删列表里真实存在的路径，其余条目一律丢弃。
    #[test]
    fn test_collect_paths_skips_entries_missing_from_listing() {
        let entries = [
            entry("batch_hy2_1758970000_aaaaaaaa.json", Some(1758970000)),
            entry("batch_hy2_1758960000_bbbbbbbb.json", Some(1758960000)),
        ];
        let paths = vec!["/opt/sing-box/conf/batch_hy2_1758970000_aaaaaaaa.json".to_string()];
        let targets: Vec<&Entry> = entries.iter().collect();

        assert_eq!(
            collect_paths(&paths, &targets),
            vec![std::path::PathBuf::from(
                "/opt/sing-box/conf/batch_hy2_1758970000_aaaaaaaa.json"
            )],
            "列表里没有的条目直接丢弃"
        );
    }

    /// 确认页的端口 / hop 段列，以及「返回」按钮要回到来源页。
    #[test]
    fn test_confirm_page_ports_hops_and_back_page() {
        assert_eq!(ports_text(&[]), "—", "没有端口不能显示空白");
        assert_eq!(hop_text(&[]), "—");
        assert_eq!(ports_text(&[20000, 30000]), "20000, 30000");
        assert_eq!(
            hop_text(&[20000]),
            "20001-20099",
            "hop 段与 cleanup_hysteria2_ports 的 (p+1, p+99) 一致"
        );

        let mut entries: Vec<Entry> = (0..10)
            .map(|i| {
                entry(
                    &format!("batch_hy2_17589700{i:02}_aaaaaaaa.json"),
                    Some(1758970000 + i),
                )
            })
            .collect();
        sort_entries(&mut entries);
        assert_eq!(page_of(&entries, entries[0].name.as_str()), 1);
        assert_eq!(
            page_of(&entries, entries[8].name.as_str()),
            2,
            "第 9 条在 2 页"
        );
        assert_eq!(
            page_of(&entries, "batch_hy2_9999.json"),
            1,
            "不在列表退回 1 页"
        );

        let rows = confirm_rows("sc:a.json".to_string(), "sp:hy2:2".to_string());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].data, "sc:a.json");
        assert_eq!(rows[1][0].data, "sp:hy2:2", "返回来源页");
    }

    /// 读不到文件 / JSON 坏时必须退化成 `{proto} · {name}`，条目不能消失。
    #[test]
    fn test_label_for_degrades_without_hiding_the_file() {
        let name = "batch_hy2_1758970000_aaaaaaaa.json";
        let json = serde_json::json!({
            "inbounds": [{ "listen_port": 20000, "tls": { "server_name": "a.example.com" } }]
        });
        assert_eq!(
            label_for(name, Some(&json.to_string())),
            ":20000 Hysteria2 · a.example.com"
        );
        assert_eq!(
            label_for(name, Some("{not json")),
            "Hysteria2 · batch_hy2_1758970000_aaaaaaaa.json"
        );
        assert_eq!(
            label_for(name, None),
            "Hysteria2 · batch_hy2_1758970000_aaaaaaaa.json"
        );
    }
}
