//! Source selectors, error recovery and sign-in.
use super::super::menu::{self, Menu};
use crate::theme::{SPACE_SM, ThemeTokens};
use crate::ui::{
    WindowShell,
    kit::{
        Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, stable_element_id, text_label,
        vstack,
    },
    plugin_runtime::sources::render_source_filters,
    views::model_listener,
};
use gpui::{App, Div, Entity, ParentElement, Styled, div, prelude::FluentBuilder, px};
use iris_app::{PluginSourceView, SourceError, SourceErrorKind, UiLocale};

const ERROR_DOT_SIZE: f32 = 7.;
const BANNER_PAD_X: f32 = 10.;
const BANNER_GAP: f32 = 6.;
const LOGIN_CARD_PAD: f32 = 14.;

pub(super) fn source_banner(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let sources = m.plugins().browsable_media_sources();
    let tabs: Vec<_> = sources
        .iter()
        .filter(|s| s.plugin_id == ps.plugin_id && !s.standalone)
        .collect();
    let show_tabs = tabs.len() > 1 && tabs.iter().any(|s| s.id == ps.source_id);
    let filters = m.plugins().source_filters();
    if !show_tabs && filters.is_empty() {
        return None;
    }
    let mut row = hstack(4.).flex_none().w_full().px(px(8.)).pb(px(3.));
    let trigger = |id: &'static str, label: String| {
        Button::ghost(id, t)
            .w_full()
            .px(px(5.))
            .aria_label(label.clone())
            .child(
                ellipsis_text(label)
                    .min_w_0()
                    .text_size(t.text_sm)
                    .text_color(t.text_muted),
            )
            .child(text_label(" ▾", t.text_xs, t.text_dim))
    };
    if show_tabs {
        let name = iris_app::sidebar_pages::source_tab_label(&ps.source_name).to_owned();
        row = row.child(
            menu::popup(
                model,
                Menu::Sources,
                trigger("source-tabs", name),
                cx,
                || {
                    vstack(0.).children(tabs.into_iter().map(|source| {
                        let pid = ps.plugin_id.clone();
                        let sid = source.id.to_owned();
                        let name =
                            iris_app::sidebar_pages::source_tab_label(source.name).to_owned();
                        menu::item(stable_element_id("src-tab", (&pid, &sid)), name, t)
                            .when(sid == ps.source_id, |b| {
                                b.child(text_label("✓", t.text_sm, t.accent))
                            })
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.browse_plugin_source(&pid, &sid, None, cx)
                            }))
                    }))
                },
            )
            .min_w_0()
            .flex_1(),
        );
    }
    if !filters.is_empty() {
        let selected = filters
            .iter()
            .filter_map(|f| {
                f.options
                    .iter()
                    .find(|o| Some(&o.value) == f.selected.as_ref())
                    .map(|o| o.label.as_str())
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let label = if selected.is_empty() {
            loc.pick("筛选", "Filters").to_owned()
        } else {
            selected
        };
        row = row.child(
            menu::popup(
                model,
                Menu::Filters,
                trigger("source-filters", label),
                cx,
                || div().p(px(5.)).child(render_source_filters(model, cx)),
            )
            .min_w_0()
            .flex_1(),
        );
    }
    Some(row)
}

pub(super) fn source_error_recovery_card(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    err: &SourceError,
    configurable: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    let title = match loc {
        UiLocale::ZhHans => format!("连不上{}", ps.source_name),
        UiLocale::En => format!("Couldn't reach {}", ps.source_name),
    };
    let retry = |variant| {
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        Button::text(
            "src-err-retry",
            loc.pick("重试", "Retry"),
            variant,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.refresh_plugin_source(&pid, &sid, cx);
        }))
    };
    if ps.stale_listing && !matches!(err.kind, SourceErrorKind::Auth | SourceErrorKind::Config) {
        return hstack(BANNER_GAP)
            .w_full()
            .flex_none()
            .p(px(BANNER_PAD_X))
            .border_b_1()
            .border_color(t.line)
            .child(
                gpui::div()
                    .text_size(t.text_sm)
                    .text_color(t.danger)
                    .flex_1()
                    .child(loc.pick(
                        "连不上，这是上次的内容",
                        "Offline. Showing the last listing.",
                    )),
            )
            .child(retry(ButtonVariant::Secondary));
    }
    let edit = |id: &'static str, label: &'static str, variant| {
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        let name = ps.source_name.clone();
        let focus_field = err.focus_field.clone();
        Button::text(id, label, variant, ButtonSize::Sm, t).on_click(model_listener(
            model,
            move |this, _, w, cx| {
                this.open_inline_source_edit(&pid, &sid, &name, focus_field.as_deref(), w, cx);
            },
        ))
    };
    let actions = hstack(BANNER_GAP).w_full().flex_wrap();
    let actions = match (err.kind, configurable) {
        (SourceErrorKind::Auth, true) => actions
            .child(edit(
                "src-err-update-creds",
                loc.pick("更新凭据", "Update Credentials"),
                ButtonVariant::Primary,
            ))
            .child(retry(ButtonVariant::Secondary)),
        (SourceErrorKind::Config, true) => actions
            .child(edit(
                "src-err-edit",
                loc.pick("编辑设置", "Edit Settings"),
                ButtonVariant::Primary,
            ))
            .child(retry(ButtonVariant::Secondary)),
        (_, true) => actions.child(retry(ButtonVariant::Primary)).child(edit(
            "src-err-edit",
            loc.pick("编辑", "Edit"),
            ButtonVariant::Secondary,
        )),
        (_, false) => actions.child(retry(ButtonVariant::Primary)),
    };

    div()
        .w_full()
        .flex_none()
        .px(px(BANNER_PAD_X))
        .pt(px(SPACE_SM))
        .flex()
        .flex_col()
        .child(
            vstack(SPACE_SM)
                .w_full()
                .p(px(BANNER_PAD_X))
                .rounded(t.radius_md)
                .bg(t.card_bg)
                .border_1()
                .border_color(t.danger)
                .child(
                    hstack(BANNER_GAP)
                        .w_full()
                        .child(
                            div()
                                .flex_none()
                                .size(px(ERROR_DOT_SIZE))
                                .rounded_full()
                                .bg(t.danger),
                        )
                        .child(
                            ellipsis_text(title)
                                .flex_1()
                                .text_size(t.text_sm)
                                .text_color(t.text),
                        ),
                )
                .child(text_label(err.message.clone(), t.text_xs, t.text_muted))
                .child(actions),
        )
}

/// Stands in for the tab content of a source that needs signing in: plugin name and a
/// 「登录」 button running the source's auth command through the plugin dialog flow.
pub(super) fn login_card(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let loc = model.read(cx).ui_locale();
    let pid = ps.plugin_id.clone();
    let cmd = ps.auth_command_id.clone();
    let hint = ps.auth_hint.clone().unwrap_or_else(|| {
        loc.pick("登录后查看内容", "Sign in to see this content")
            .into()
    });
    div().size_full().p(px(BANNER_PAD_X)).child(
        vstack(BANNER_PAD_X)
            .w_full()
            .p(px(LOGIN_CARD_PAD))
            .items_center()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .child(text_label(ps.plugin_name.clone(), t.text_md, t.text))
            .child(
                div()
                    .text_center()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(hint),
            )
            .when_some(cmd, |d, cmd| {
                d.child(
                    Button::text(
                        "src-login-card",
                        loc.pick("登录", "Sign In"),
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.invoke_plugin_command(&pid, &cmd, w, cx);
                    })),
                )
            }),
    )
}
