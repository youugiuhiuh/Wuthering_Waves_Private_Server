//! The config-delete browser keys (group screen, paging, group delete, confirm
//! page) must exist and be translated in every locale, with identical
//! `%{n}` placeholder sets.
//!
//! Asserting on the raw YAML (not `t!()`) is deliberate: `t!()` falls back to
//! the key name and then to English, so a missing Japanese key renders "fine"
//! and cannot be caught through the lookup API. A placeholder mismatch is
//! worse — it is not a visible gap but a mis-formatted message at runtime
//! (`rust-i18n` fills by position), so the sets are compared by key.

use std::collections::{BTreeSet, HashMap};
use std::fs;

/// Parse the flat `key: "value"` subset of the locale files into dotted keys.
///
/// Two levels only (`xray:` / `  group_row:`), which is all these files use.
fn parse_locale(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut section = String::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if indent == 0 {
            section = key.to_string();
        } else if indent == 2 && !section.is_empty() && !value.is_empty() {
            // Only indent-2 lines are real keys. A `key: |` block scalar puts
            // its prose at indent 4+, and treating those lines as keys would
            // fabricate phantom entries that could mask a missing key.
            out.insert(format!("{section}.{key}"), value.to_string());
        }
    }
    out
}

fn locale(name: &str) -> HashMap<String, String> {
    let path = format!(
        "{}/src/resources/i18n/{name}.yml",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    parse_locale(&text)
}

/// Every key added by the config-delete browser spec (§7), xray plus sing-box.
const CONFIG_DELETE_KEYS: &[&str] = &[
    "xray.group_title",
    "xray.group_row",
    "xray.group_row_no_time",
    "xray.page_title",
    "xray.page_prev",
    "xray.page_next",
    "xray.del_group_n",
    "xray.del_group_all",
    "xray.del_group_confirm",
    "xray.del_success_group",
    "xray.confirm_delete",
    "xray.confirm_detail",
    "xray.back_to_group",
    "xray.page_overflow",
    "menu.singbox_group_title",
    "menu.singbox_group_row",
    "menu.singbox_group_row_no_time",
    "menu.singbox_page_title",
    "menu.singbox_page_prev",
    "menu.singbox_page_next",
    "menu.singbox_del_group_n",
    "menu.singbox_del_group_all",
    "menu.singbox_del_group_confirm",
    "menu.singbox_del_success_group",
    "menu.singbox_confirm_detail",
    "menu.singbox_back_to_group",
];

/// `%{0}`, `%{1}`, ... → the set of indices used by the value.
fn placeholders(value: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = value;
    while let Some(start) = rest.find("%{") {
        rest = &rest[start + 2..];
        let Some(end) = rest.find('}') else { break };
        out.insert(rest[..end].to_string());
        rest = &rest[end + 1..];
    }
    out
}

#[test]
fn config_delete_i18n_parity_keys_exist_in_all_locales() {
    let en = locale("en");
    let zh = locale("zh");
    let ja = locale("ja");

    let mut missing = Vec::new();
    for key in CONFIG_DELETE_KEYS {
        for (name, map) in [("en", &en), ("zh", &zh), ("ja", &ja)] {
            match map.get(*key) {
                None => missing.push(format!("{key} missing in {name}.yml")),
                Some(v) if v.trim().is_empty() => {
                    missing.push(format!("{key} is empty in {name}.yml"))
                }
                Some(_) => {}
            }
        }
    }
    assert!(
        missing.is_empty(),
        "missing/empty config-delete i18n keys:\n{}",
        missing.join("\n")
    );
}

#[test]
fn config_delete_i18n_parity_placeholders_match() {
    let en = locale("en");
    let zh = locale("zh");
    let ja = locale("ja");

    let mut mismatched = Vec::new();
    for key in CONFIG_DELETE_KEYS {
        let Some(en_val) = en.get(*key) else { continue };
        let expected = placeholders(en_val);
        for (name, map) in [("zh", &zh), ("ja", &ja)] {
            let Some(value) = map.get(*key) else { continue };
            let actual = placeholders(value);
            if actual != expected {
                mismatched.push(format!(
                    "{key} in {name}.yml uses {actual:?}, en.yml uses {expected:?}"
                ));
            }
        }
    }
    assert!(
        mismatched.is_empty(),
        "placeholder mismatch (positional %{{n}} args would shift):\n{}",
        mismatched.join("\n")
    );
}
