//! Settings -> Plugins -> `Permissions` audit view (core + extended capabilities).

use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_api::v2::Capability;
use iris_app::CapabilityAuditEntry;
use iris_core::locale::UiLocale;
use iris_plugin_host::PluginInfo;

use super::super::super::WindowShell;
use super::super::super::kit::{
    ButtonVariant, badge_pill, hbetween, hstack, stable_element_id, text_label, vstack,
};
use super::super::super::strings::settings::workspace as s_ws;
use super::super::super::views::model_listener;
use super::{MIN_COL_SM, PAD_CARD, PAD_COMPACT, a11y_action_button, detail_section, rows_card};
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};

pub(super) fn render_permissions_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let row = |index: usize,
               group_label: &'static str,
               prefix: &'static str,
               entries: Vec<CapabilityAuditEntry>| {
        let count = entries.len();
        let items = entries.into_iter().map(|entry| {
            let label = s_ws::audit_plugin_pill_label(loc, &entry.plugin_name, entry.enabled);
            let aria = format!("{group_label} · {label}");
            let pid = entry.plugin_id;
            a11y_action_button(
                stable_element_id(prefix, (index, &pid)),
                label,
                aria,
                ButtonVariant::Chip,
                t,
            )
            .selected(entry.enabled && !entry.official)
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.open_plugin_detail(&pid, w, cx);
            }))
        });
        hbetween(8.)
            .w_full()
            .flex_wrap()
            .gap_y(px(PAD_COMPACT))
            .px(px(PAD_CARD))
            .py(px(SPACE_SM))
            .when(index > 0, |d| d.border_t_1().border_color(t.line))
            .child(
                hstack(6.)
                    .flex_none()
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(group_label),
                    )
                    .child(badge_pill(count.to_string(), count > 0, t, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(MIN_COL_SM))
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(SPACE_XS))
                    .when(count == 0, |d| {
                        d.child(text_label(
                            s_ws::audit_none_label(loc),
                            t.text_xs,
                            t.text_faint,
                        ))
                    })
                    .children(items),
            )
    };
    let core = m
        .plugins()
        .capability_audit_summary()
        .into_iter()
        .enumerate()
        .map(|(index, bucket)| {
            row(
                index,
                s_ws::audit_group_label(loc, bucket.group),
                "audit-plugin",
                bucket.entries,
            )
        });
    let plugins = m.plugins().list();
    let extended = [
        (
            Capability::ReadChapters,
            s_ws::audit_read_chapters_label(loc),
        ),
        (
            Capability::SubtitleTranslate,
            s_ws::audit_subtitle_translate_label(loc),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (cap, label))| {
        let entries = plugins
            .iter()
            .filter_map(|info| extended_entry(info, cap))
            .collect();
        row(index, label, "audit-ext-plugin", entries)
    });
    vstack(12.)
        .w_full()
        .child(
            vstack(10.)
                .w_full()
                .child(text_label(
                    s_ws::capability_audit_hint(loc),
                    t.text_xs,
                    t.text_faint,
                ))
                .child(rows_card(core, t)),
        )
        .child(detail_section(
            s_ws::audit_extended_heading(loc),
            rows_card(extended, t),
            t,
        ))
        .into_any_element()
}

fn extended_entry(info: &PluginInfo, cap: Capability) -> Option<CapabilityAuditEntry> {
    let manifest = info
        .binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref());
    let installed = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed));
    let granted = match installed {
        Some(package) => package.grants.contains(&cap),
        None => manifest.is_some_and(|m| m.permissions.contains(&cap)),
    };
    granted.then(|| CapabilityAuditEntry {
        plugin_id: info.id.clone(),
        plugin_name: manifest.map_or_else(|| info.id.clone(), |m| m.name.clone()),
        enabled: info.enabled,
        official: info.id.to_ascii_lowercase().starts_with("iris."),
    })
}
