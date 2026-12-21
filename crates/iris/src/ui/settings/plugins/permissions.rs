//! Settings -> Plugins -> `Permissions` audit view (core + extended capabilities).

use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder, px,
};
use iris_api::v2::Capability;
use iris_core::locale::UiLocale;
use iris_plugin_host::PluginInfo;

use super::super::super::WindowShell;
use super::super::super::kit::{ButtonVariant, badge_pill, hbetween, hstack, vstack};
use super::super::super::strings::settings::workspace as s_ws;
use super::super::super::views::model_listener;
use super::super::plugin_directory::render_capability_audit;
use super::{MIN_COL_SM, PAD_CARD, PAD_COMPACT, a11y_action_button, detail_section};
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};

struct ExtendedAuditGroup {
    index: usize,
    capability: Capability,
    label: &'static str,
    loc: UiLocale,
}

pub(super) fn render_permissions_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    vstack(12.)
        .w_full()
        .child(render_capability_audit(model, m, loc, t, cx))
        .child(render_extended_capability_audit(model, m, loc, t, cx))
        .into_any_element()
}

fn render_extended_capability_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let groups = [
        (
            Capability::ReadChapters,
            s_ws::audit_read_chapters_label(loc),
        ),
        (
            Capability::SubtitleTranslate,
            s_ws::audit_subtitle_translate_label(loc),
        ),
    ];
    let plugins = m.plugins().list();

    let rows: Vec<AnyElement> = groups
        .into_iter()
        .enumerate()
        .map(|(index, (capability, label))| {
            render_extended_audit_row(
                model,
                plugins,
                ExtendedAuditGroup {
                    index,
                    capability,
                    label,
                    loc,
                },
                t,
                cx,
            )
        })
        .collect();

    detail_section(
        s_ws::audit_extended_heading(loc),
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
        t,
    )
}

fn render_extended_audit_row(
    model: &Entity<WindowShell>,
    plugins: &[PluginInfo],
    group: ExtendedAuditGroup,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let ExtendedAuditGroup {
        index: gi,
        capability: cap,
        label: group_label,
        loc,
    } = group;
    let matching: Vec<(String, String, bool, bool)> = plugins
        .iter()
        .filter(|info| plugin_has_audit_capability(info, cap))
        .map(|info| {
            let manifest = info
                .binding
                .as_ref()
                .map(|b| b.manifest.as_ref())
                .or(info.manifest.as_deref());
            let name = manifest.map_or_else(|| info.id.clone(), |mf| mf.name.clone());
            let official = info.id.to_ascii_lowercase().starts_with("iris.");
            (info.id.clone(), name, info.enabled, official)
        })
        .collect();
    let count = matching.len();
    let items: Vec<AnyElement> = if matching.is_empty() {
        vec![
            div()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(s_ws::audit_none_label(loc))
                .into_any_element(),
        ]
    } else {
        matching
            .into_iter()
            .enumerate()
            .map(|(ei, (pid, name, enabled, official))| {
                let label = s_ws::audit_plugin_pill_label(loc, &name, enabled);
                let aria = format!("{group_label} · {label}");
                a11y_action_button(
                    ("audit-ext-plugin", gi * 1000 + ei),
                    label,
                    aria,
                    ButtonVariant::Chip,
                    t,
                )
                .when(enabled && !official, |d| {
                    d.bg(t.selected).border_color(t.accent).text_color(t.text)
                })
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.open_plugin_detail(&pid, w, cx);
                }))
                .into_any_element()
            })
            .collect()
    };

    hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(PAD_COMPACT))
        .px(px(PAD_CARD))
        .py(px(SPACE_SM))
        .when(gi > 0, |d| d.border_t_1().border_color(t.line))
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
                .children(items),
        )
        .into_any_element()
}

fn plugin_has_audit_capability(info: &PluginInfo, cap: Capability) -> bool {
    if let Some(ins) = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed))
    {
        return ins.grants.contains(&cap);
    }
    info.binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref())
        .is_some_and(|mf| mf.permissions.contains(&cap))
}
