//! Validation rules for user-authored declarative shell layouts (`layout.json`).
//!
//! Security boundary: `plugin:<plugin_id>:<command_id>` action references are permitted
//! ONLY here for user-authored layouts and presets. Untrusted plugin `chrome.layout`
//! manifests remain strictly restricted to core action identifiers in
//! `crates/iris-plugin-host/src/validation/ui.rs`.

use iris_api::{LayoutItem, ShellLayoutSpec};
use iris_core::locale::UiLocale;

const MAX_GROUP_DEPTH: usize = 4;
const MAX_ROW_ITEMS: usize = 48;
const MAX_TOTAL_ITEMS: usize = 128;
const MAX_JSON_BYTES: usize = 256 * 1024;

pub(super) fn parse_layout_json(raw: &str, locale: UiLocale) -> Result<ShellLayoutSpec, String> {
    if raw.len() > MAX_JSON_BYTES {
        return Err(locale
            .pick("布局 JSON 体积过大", "Layout JSON exceeds size limit")
            .into());
    }
    let invalid_json = locale.pick("布局 JSON 格式无效", "Invalid layout JSON");
    let parsed: ShellLayoutSpec =
        serde_json::from_str(raw).map_err(|e| format!("{invalid_json}: {e}"))?;
    validate_shell_layout_for(&parsed, locale)?;
    Ok(parsed)
}

/// Validates an `ActionButton` target identifier for user `layout.json`.
///
/// Accepts either a core action identifier (`iris_api::is_valid_id`) or a
/// two-part plugin command reference (`plugin:<valid_id>:<valid_id>`).
pub fn is_valid_action_ref(s: &str) -> bool {
    if iris_api::is_valid_id(s) {
        return true;
    }
    if let Some(rest) = s.strip_prefix("plugin:")
        && let Some((pid, cid)) = rest.split_once(':')
    {
        return iris_api::is_valid_id(pid) && iris_api::is_valid_id(cid);
    }
    false
}

pub(super) fn validate_single_item(item: &LayoutItem, locale: UiLocale) -> Result<(), String> {
    let mut total = 0usize;
    validate_items(std::slice::from_ref(item), 0, &mut total, locale)
}

fn validate_items(
    items: &[LayoutItem],
    depth: usize,
    total: &mut usize,
    locale: UiLocale,
) -> Result<(), String> {
    if depth > MAX_GROUP_DEPTH {
        return Err(locale
            .pick(
                "布局分组嵌套过深（最多 4 层）",
                "Layout group nesting too deep (max 4 levels)",
            )
            .into());
    }
    if items.len() > MAX_ROW_ITEMS {
        return Err(locale
            .pick(
                "单行槽位数量超出上限（最多 48 项）",
                "Too many items in a single row (max 48)",
            )
            .into());
    }
    for item in items {
        *total += 1;
        if *total > MAX_TOTAL_ITEMS {
            return Err(locale
                .pick(
                    "布局总槽位数量超出上限（最多 128 项）",
                    "Too many total layout items (max 128)",
                )
                .into());
        }
        match item {
            LayoutItem::ActionButton {
                action,
                alt_action,
                icon,
                label,
                ..
            } => {
                if !is_valid_action_ref(action) {
                    let prefix = locale.pick("无效的动作 ID", "Invalid action ID");
                    return Err(format!("{prefix}: {action}"));
                }
                if let Some(alt) = alt_action
                    && !is_valid_action_ref(alt)
                {
                    let prefix = locale.pick("无效的右键动作 ID", "Invalid secondary action ID");
                    return Err(format!("{prefix}: {alt}"));
                }
                if let Some(ic) = icon
                    && !iris_api::is_valid_id(ic)
                {
                    let prefix = locale.pick("无效的图标名", "Invalid icon name");
                    return Err(format!("{prefix}: {ic}"));
                }
                if let Some(lbl) = label
                    && (lbl.len() > 64 || lbl.chars().any(char::is_control))
                {
                    return Err(locale
                        .pick(
                            "按钮文字过长或包含非法控制字符",
                            "Button label is too long or contains control characters",
                        )
                        .into());
                }
            }
            LayoutItem::Group { items, .. } => validate_items(items, depth + 1, total, locale)?,
            LayoutItem::Control { .. }
            | LayoutItem::Spacer
            | LayoutItem::Separator
            | LayoutItem::PluginStatusSlot
            | LayoutItem::PluginToolbarSlot => {}
        }
    }
    Ok(())
}

pub fn validate_shell_layout(spec: &ShellLayoutSpec) -> Result<(), String> {
    validate_shell_layout_for(spec, UiLocale::ZhHans)
}

pub fn validate_shell_layout_for(spec: &ShellLayoutSpec, locale: UiLocale) -> Result<(), String> {
    let mut total = 0usize;
    for bar in [
        &spec.titlebar,
        &spec.dock_video,
        &spec.dock_audio,
        &spec.dock_photo,
        &spec.dock_fullscreen,
    ]
    .into_iter()
    .flatten()
    {
        if bar.rows.len() > 2 {
            return Err(locale
                .pick(
                    "单个工具栏最多支持 2 行",
                    "A toolbar supports at most 2 rows",
                )
                .into());
        }
        if let Some(w) = bar.floating_max_width
            && (!w.is_finite() || !(320.0..=2400.0).contains(&w))
        {
            return Err(locale
                .pick(
                    "悬浮最大宽度必须在 320–2400 px 之间",
                    "Floating max width must be between 320 and 2400 px",
                )
                .into());
        }
        for row in &bar.rows {
            validate_items(row, 0, &mut total, locale)?;
        }
    }
    if let Some(tabs) = &spec.sidebar_tabs {
        if tabs.len() > 4 {
            return Err(locale
                .pick("侧栏标签页数量超出上限", "Too many sidebar tabs")
                .into());
        }
        let mut seen = Vec::new();
        for tab in tabs {
            if seen.contains(tab) {
                return Err(locale
                    .pick("侧栏标签页存在重复项", "Duplicate sidebar tab")
                    .into());
            }
            seen.push(*tab);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use iris_api::{BarSpec, LayoutItem, ShellLayoutSpec, SidebarTabId};
    use iris_core::locale::UiLocale;

    use super::{
        is_valid_action_ref, validate_shell_layout, validate_shell_layout_for, validate_single_item,
    };

    #[test]
    fn action_ref_accepts_core_and_plugin_commands_and_rejects_malformed() {
        for ok in [
            "toggle_pause",
            "open_url",
            "take_screenshot",
            "plugin:iris.guides:thirds",
            "plugin:org.example-1:cmd_run",
            "plugin:a:b",
        ] {
            assert!(is_valid_action_ref(ok), "expected valid action ref: {ok}");
        }

        for bad in [
            "",
            " ",
            "plugin:",
            "plugin::cmd",
            "plugin:pid:",
            "plugin:a:b:c",
            "plugin:../evil:cmd",
            "plugin:pid:../cmd",
            "plugin:con:cmd",
            "plugin:pid:aux",
            "plugin:-bad:cmd",
            "plugin:pid:cmd\n",
            "toggle pause",
            "unknown:scope:cmd",
        ] {
            assert!(
                !is_valid_action_ref(bad),
                "expected malformed action ref to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn shell_layout_validation_accepts_plugin_action_buttons_and_enforces_limits() {
        let valid_btn = LayoutItem::ActionButton {
            action: "plugin:iris.guides:thirds".into(),
            alt_action: Some("plugin:iris.guides:golden".into()),
            icon: Some("layers".into()),
            label: Some("三分线".into()),
            priority: 1,
        };
        assert!(validate_single_item(&valid_btn, UiLocale::ZhHans).is_ok());

        let spec = ShellLayoutSpec {
            dock_video: Some(BarSpec {
                rows: vec![vec![valid_btn]],
                ..BarSpec::default()
            }),
            ..ShellLayoutSpec::default()
        };
        assert!(validate_shell_layout(&spec).is_ok());

        let bad_action = LayoutItem::ActionButton {
            action: "plugin:iris.guides:bad:extra".into(),
            alt_action: None,
            icon: None,
            label: None,
            priority: 0,
        };
        assert!(validate_single_item(&bad_action, UiLocale::ZhHans).is_err());
        assert!(
            validate_single_item(&bad_action, UiLocale::En)
                .unwrap_err()
                .contains("Invalid action ID")
        );

        let bad_alt = LayoutItem::ActionButton {
            action: "toggle_pause".into(),
            alt_action: Some("plugin::missing".into()),
            icon: None,
            label: None,
            priority: 0,
        };
        assert!(validate_single_item(&bad_alt, UiLocale::ZhHans).is_err());

        // Icon names must never allow `plugin:` syntax.
        let bad_icon = LayoutItem::ActionButton {
            action: "toggle_pause".into(),
            alt_action: None,
            icon: Some("plugin:a:b".into()),
            label: None,
            priority: 0,
        };
        assert!(validate_single_item(&bad_icon, UiLocale::ZhHans).is_err());

        // Control characters in labels are rejected.
        let bad_label = LayoutItem::ActionButton {
            action: "toggle_pause".into(),
            alt_action: None,
            icon: None,
            label: Some("bad\nlabel".into()),
            priority: 0,
        };
        assert!(validate_single_item(&bad_label, UiLocale::ZhHans).is_err());

        // Nesting depth > 4 is rejected.
        let mut nested = LayoutItem::Spacer;
        for _ in 0..5 {
            nested = LayoutItem::Group {
                items: vec![nested],
                pill: true,
            };
        }
        assert!(validate_single_item(&nested, UiLocale::ZhHans).is_err());

        // Duplicate sidebar tabs are rejected.
        let dup_tabs = ShellLayoutSpec {
            sidebar_tabs: Some(vec![SidebarTabId::Files, SidebarTabId::Files]),
            ..ShellLayoutSpec::default()
        };
        assert!(validate_shell_layout(&dup_tabs).is_err());
        assert!(
            validate_shell_layout_for(&dup_tabs, UiLocale::En)
                .unwrap_err()
                .contains("Duplicate sidebar tab")
        );
    }
}
