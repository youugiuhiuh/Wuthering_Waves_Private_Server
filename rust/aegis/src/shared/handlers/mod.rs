pub mod approval;
pub(crate) mod callback;
pub mod log;
pub mod menu;
pub mod message;
pub mod ops;
pub mod schedule;
pub mod singbox;
pub mod warp;
pub mod xray;

use crate::app::state::AppState;
use crate::shared::types::{CallbackEvent, DispatchResult};

/// Handler a callback data string is routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallbackRoute {
    Approval,
    Log,
    Singbox,
    Warp,
    Schedule,
    Ops,
    Xray,
    Menu,
}

/// Routes an inline-button callback `data` string to its handler.
///
/// # Contract (防止“加按钮忘注册回调”)
///
/// 任何菜单渲染出的按钮回调 ID 必须在此解析为 `Some(_)`，或由 `shared/dispatch.rs`
/// 中更早的拦截层处理（`lang:` / `set_timeout:` / `a_warp_add_input` 由
/// `state_ops::intercept` 拦截，`a_destroy_*` 由 `destruct::intercept_callback` 拦截）。
/// 否则回调会被静默丢弃（按钮点击无任何响应）。
///
/// 1.2.7（commit `adb28ef`）曾因漏注册 `a_wwps_core_restart` / `a_wwps_core_status`
/// 导致“重启 wwps-core / 状态”按钮完全失效。回归测试
/// [`test_every_menu_button_data_is_routed`](self::tests::test_every_menu_button_data_is_routed)
/// 扫描 `menu.rs` 的所有按钮 data 字面量，新增按钮未注册时会直接失败。
///
/// # 已知限制
///
/// 服务重启/状态检查（`WwpsCoreUpgradeManager::restart_service`、
/// `SystemMonitor::check_service_status`）目前假定 systemd；安装器
/// （`xray/installer.rs::install_wwps_core_service`）同时支持 OpenRC，若部署到
/// OpenRC 主机需同步扩展这两处。
pub(crate) fn route_callback(data: &str) -> Option<CallbackRoute> {
    if data.starts_with("sx_approve:") || data.starts_with("sx_reject:") {
        return Some(CallbackRoute::Approval);
    }
    if data == "m_log" || data.starts_with("l_") {
        return Some(CallbackRoute::Log);
    }
    if data == "m_singbox_mgmt"
        || data == "m_sb_routing"
        || data == "sb_install"
        || data.starts_with("sb_")
        || singbox::DEL_BROWSER_PREFIXES
            .iter()
            .any(|p| data.starts_with(p))
    {
        return Some(CallbackRoute::Singbox);
    }
    if data == "m_warp"
        || data == "m_warp_wg"
        || data == "m_warp_usque"
        || data == "a_inst_warp"
        || data.starts_with("a_warp_")
    {
        return Some(CallbackRoute::Warp);
    }
    if data == "m_sched"
        || data == "a_geo_sched_menu"
        || data == "geo_sched_off"
        || data == "s_add_menu"
        || data == "s_del_menu"
        || data.starts_with("s_add:")
        || data.starts_with("s_del:")
    {
        return Some(CallbackRoute::Schedule);
    }
    if data.starts_with("a_bbr3")
        || data == "a_fw"
        || data == "a_one_click"
        || data == "a_reload"
        || data == "a_sys_reboot"
        || data == "a_upgrade"
        || data == "a_geo"
        || data == "a_tune"
        || data == "a_sys_update"
    {
        return Some(CallbackRoute::Ops);
    }
    if data == "m_xray_mgmt"
        || data == "m_batch_menu"
        || data == "m_routing"
        // 自定义放行子菜单：入口 + 列表 + 删除共用 `routing_custom_` 前缀，
        // 后续新增项（add/check）不必再逐个登记。
        || data == "m_routing_custom"
        || data.starts_with("routing_custom_")
        || data.starts_with("routing_toggle:")
        || data == "m_del_cfg"
        || data == "m_pq_mgmt"
        || data == "a_inst_base"
        || data == "noop"
        || data.starts_with("u_")
        || data.starts_with("cfg_")
        || data.starts_with("m_pq_")
        || data.starts_with("xhttp_domain_")
        || xray::DEL_BROWSER_PREFIXES
            .iter()
            .any(|p| data.starts_with(p))
    {
        return Some(CallbackRoute::Xray);
    }
    if matches!(
        data,
        "m_main"
            | "m_ops_center"
            | "m_settings"
            | "m_net_opt"
            | "m_security"
            | "m_sys_cmd"
            | "m_mon"
            | "m_usr"
            | "m_danger"
            | "m_session_timeout"
            | "a_wwps_core_menu"
            | "a_wwps_box_menu"
            | "a_wwps_box_restart"
            | "a_wwps_box_status"
            | "a_wwps_core_latest"
            | "a_wwps_core_tags"
            | "a_wwps_core_restart"
            | "a_wwps_core_status"
            | "a_geo_menu"
    ) || data.starts_with("set_timeout:")
        || data.starts_with("wwps_core_tag:")
    {
        return Some(CallbackRoute::Menu);
    }
    None
}

pub(crate) async fn dispatch(event: &CallbackEvent, state: &AppState) -> DispatchResult {
    let data = event.data.as_str();

    match route_callback(data) {
        Some(CallbackRoute::Approval) => Ok(Some(approval::handle(event, state).await?)),
        Some(CallbackRoute::Log) => Ok(Some(self::log::handle(event).await?)),
        Some(CallbackRoute::Singbox) => Ok(Some(singbox::handle(event).await?)),
        Some(CallbackRoute::Warp) => Ok(Some(warp::handle(event).await?)),
        Some(CallbackRoute::Schedule) => Ok(Some(schedule::handle(event).await?)),
        Some(CallbackRoute::Ops) => Ok(Some(ops::handle(event).await?)),
        Some(CallbackRoute::Xray) => Ok(Some(xray::handle(event, state).await?)),
        Some(CallbackRoute::Menu) => Ok(Some(menu::handle(event).await?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Callback ids rendered by menu.rs but handled *before* `dispatch` reaches
    /// `route_callback` — see `shared/dispatch.rs` pipeline order:
    /// `destruct::intercept_callback` (`a_destroy_*`) runs first, then
    /// `state_ops::intercept` (`lang:`, `set_timeout:`, `a_warp_add_input`).
    fn handled_before_dispatch(data: &str) -> bool {
        data.starts_with("lang:")
            || data.starts_with("set_timeout:")
            || data.starts_with("a_destroy_")
            || data == "a_warp_add_input"
    }

    /// Zero-dependency extractor for `data: "..."` literals (inline button ids)
    /// from the menu.rs source text.
    fn extract_data_literals(source: &str) -> Vec<&str> {
        let mut ids = Vec::new();
        let mut rest = source;
        while let Some(pos) = rest.find("data:") {
            rest = &rest[pos + "data:".len()..];
            let after = rest.trim_start();
            if let Some(after_quote) = after.strip_prefix('"') {
                if let Some(end) = after_quote.find('"') {
                    ids.push(&after_quote[..end]);
                    rest = &after_quote[end + 1..];
                } else {
                    break;
                }
            }
        }
        ids
    }

    /// Regression for 1.2.7 (commit adb28ef): the two wwps-core buttons were
    /// added to menu.rs but never registered in the dispatch whitelist, so
    /// clicks were silently dropped (`Ok(None)`) and the message never updated.
    #[test]
    fn test_wwps_core_restart_and_status_route_to_menu() {
        assert_eq!(
            route_callback("a_wwps_core_restart"),
            Some(CallbackRoute::Menu)
        );
        assert_eq!(
            route_callback("a_wwps_core_status"),
            Some(CallbackRoute::Menu)
        );
    }

    /// Regression for sing-box routing menu: `m_sb_routing` (and the
    /// `sb_routing_toggle:` callbacks it renders) must route to Singbox,
    /// otherwise the buttons are silently dropped and the menu is dead code.
    #[test]
    fn test_singbox_routing_buttons_route_to_singbox() {
        assert_eq!(route_callback("m_sb_routing"), Some(CallbackRoute::Singbox));
        assert_eq!(
            route_callback("sb_routing_toggle:cn_ip"),
            Some(CallbackRoute::Singbox)
        );
    }

    /// 回归（批量创建管理与 XDRIVE 菜单）：入口按钮必须路由到 Xray。
    /// 漏注册会导致点击「🚀 批量创建管理」被静默丢弃。
    #[test]
    fn test_batch_menu_callbacks_route_to_xray() {
        assert_eq!(route_callback("m_batch_menu"), Some(CallbackRoute::Xray));
        assert_eq!(route_callback("u_xdrive_menu"), Some(CallbackRoute::Xray));
        assert_eq!(route_callback("u_xdrive_r:ru"), Some(CallbackRoute::Xray));
        assert_eq!(route_callback("u_xdrive_p:r2"), Some(CallbackRoute::Xray));
        assert_eq!(
            route_callback("u_xdrive_p:gdrive"),
            Some(CallbackRoute::Xray)
        );
        assert_eq!(
            route_callback("u_xdrive_p:yandex"),
            Some(CallbackRoute::Xray)
        );
        assert_eq!(
            route_callback("u_xdrive_p:arvan"),
            Some(CallbackRoute::Xray)
        );
        assert_eq!(route_callback("u_xdrive_p:s3"), Some(CallbackRoute::Xray));
    }

    /// Every inline-button id rendered by menu.rs must be routable: either by
    /// `route_callback` or by an earlier interceptor. Prevents the
    /// “button added but callback never registered” class of bug.
    #[test]
    fn test_every_menu_button_data_is_routed() {
        let source = include_str!("menu.rs");
        let unregistered: Vec<&str> = extract_data_literals(source)
            .into_iter()
            .filter(|id| route_callback(id).is_none() && !handled_before_dispatch(id))
            .collect();
        assert!(
            unregistered.is_empty(),
            "menu.rs 中以下按钮回调 ID 未注册路由（请在 route_callback 或前置拦截层处理）: {:?}",
            unregistered
        );
    }

    /// Every inline-button id rendered by xray.rs must be routable.
    #[test]
    fn test_every_xray_button_data_is_routed() {
        let source = include_str!("xray.rs");
        let unregistered: Vec<&str> = extract_data_literals(source)
            .into_iter()
            .filter(|id| {
                *id != "a_one_click_reality"
                    && route_callback(id).is_none()
                    && !handled_before_dispatch(id)
            })
            .collect();
        assert!(
            unregistered.is_empty(),
            "xray.rs 中以下按钮回调 ID 未注册路由（请在 route_callback 或前置拦截层处理）: {:?}",
            unregistered
        );
    }

    /// 回归（T4 自定义放行菜单）：入口按钮与列表/删除回调必须路由到 Xray。
    /// 与 1.2.7 的 wwps-core 按钮同类问题——漏注册会让按钮点击被静默丢弃。
    #[test]
    fn test_routing_custom_callbacks_route_to_xray() {
        assert_eq!(
            route_callback("m_routing_custom"),
            Some(CallbackRoute::Xray)
        );
        assert_eq!(
            route_callback("routing_custom_list"),
            Some(CallbackRoute::Xray)
        );
        assert_eq!(
            route_callback("routing_custom_del:0"),
            Some(CallbackRoute::Xray)
        );
        // 前缀路由：同一子菜单后续新增的回调（如 :12）无需再逐个登记。
        assert_eq!(
            route_callback("routing_custom_del:12"),
            Some(CallbackRoute::Xray)
        );
    }

    #[test]
    fn test_contact_approval_callbacks_route() {
        assert_eq!(
            route_callback("sx_approve:5"),
            Some(CallbackRoute::Approval)
        );
        assert_eq!(route_callback("sx_reject:5"), Some(CallbackRoute::Approval));
        // 缺 id 不应被误路由（handler 只认 `:<id>` 形式）。
        assert_eq!(route_callback("sx_approve"), None);
    }

    #[test]
    fn test_unknown_callback_is_none() {
        assert_eq!(route_callback("no_such_callback_xyz"), None);
        assert_eq!(route_callback(""), None);
    }

    /// 回归：删除浏览器的短前缀（`xray`/`singbox` 各自 8 个）曾经漏登记。
    /// `route_callback` 返回 `None` 时没有任何报错，事件直接结束，
    /// 表现就是「点分组行没反应」——分组屏能显示，但进去的每一步都是死的。
    #[test]
    fn test_delete_browser_callbacks_route() {
        for prefix in xray::DEL_BROWSER_PREFIXES {
            assert_eq!(
                route_callback(&format!("{prefix}xhttp:1")),
                Some(CallbackRoute::Xray),
                "xray 删除浏览器前缀未路由: {prefix}"
            );
        }
        for prefix in singbox::DEL_BROWSER_PREFIXES {
            assert_eq!(
                route_callback(&format!("{prefix}batch_hy2_1_ab.json")),
                Some(CallbackRoute::Singbox),
                "singbox 删除浏览器前缀未路由: {prefix}"
            );
        }
    }

    /// 扫两个 handler 源码里的 `"<prefix>:"` 字面量，每一个都必须能被路由。
    /// 新增回调前缀但忘了登记时，这条测试直接失败，不用等到线上点了没反应。
    #[test]
    fn test_every_handler_callback_prefix_is_routed() {
        let cases = [
            (include_str!("xray.rs"), CallbackRoute::Xray),
            (include_str!("singbox.rs"), CallbackRoute::Singbox),
        ];
        for (src, expected) in cases {
            for prefix in callback_prefix_literals(src) {
                assert_eq!(
                    route_callback(&format!("{prefix}payload")),
                    Some(expected),
                    "回调前缀未在 route_callback 登记: {prefix}"
                );
            }
        }
    }

    /// 提取源码里的引号字符串中形如 `xd:` / `sny:` 的短前缀。
    ///
    /// 自己扫引号而不是 `split('"')`：后者一旦遇到 `\"` 转义，奇偶就整体错位，
    /// 后续会以一种看不懂的方式误报。
    fn callback_prefix_literals(src: &str) -> Vec<String> {
        let bytes = src.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'"' || (i > 0 && bytes[i - 1] == b'\\') {
                i += 1;
                continue;
            }
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && !(bytes[end] == b'"' && bytes[end - 1] != b'\\') {
                end += 1;
            }
            let candidate = &src[start..end.min(bytes.len())];
            let is_prefix = (3..=7).contains(&candidate.len())
                && candidate.ends_with(':')
                && candidate[..candidate.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if is_prefix {
                out.push(candidate.to_string());
            }
            i = end + 1;
        }
        out
    }
}
