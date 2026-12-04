//! Read-only Community Plugin & Theme Directory browser and Capability Audit Summary card
//! rendered inside Settings -> Plugins.
//!
//! All user-facing copy lives in `ui/strings/settings/workspace.rs` (zero CJK literals here).

use std::collections::BTreeSet;

use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::{RegistryEntry, RegistryKind};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{badge_pill, hbetween, hstack, surface_card, vstack};
use super::super::strings::chrome::capability_label;
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

const DIR_SEARCH_KEY: &str = "settings:plugin-dir-search";

pub(super) fn render_capability_audit_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let groups = m.plugins().capability_audit_summary();
    let expanded = m.plugins().plugin_directory().audit_expanded;
    let summary_pills: Vec<AnyElement> = groups
        .iter()
        .filter(|g| !g.entries.is_empty())
        .map(|g| {
            badge_pill(
                s_ws::audit_group_badge(loc, g.group, g.entries.len()),
                false,
                t,
                cx,
            )
            .into_any_element()
        })
        .collect();

    let rows: Vec<AnyElement> = if expanded {
        groups
            .into_iter()
            .map(|bucket| {
                let count = bucket.entries.len();
                let header = hstack(6.)
                    .flex_none()
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(s_ws::audit_group_label(loc, bucket.group)),
                    )
                    .child(badge_pill(count.to_string(), count > 0, t, cx));
                let items: Vec<AnyElement> = if bucket.entries.is_empty() {
                    vec![
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_ws::audit_none_label(loc))
                            .into_any_element(),
                    ]
                } else {
                    bucket
                        .entries
                        .into_iter()
                        .map(|entry| {
                            let label = s_ws::audit_plugin_pill_label(
                                loc,
                                &entry.plugin_name,
                                entry.enabled,
                            );
                            badge_pill(label, entry.enabled && !entry.official, t, cx)
                                .into_any_element()
                        })
                        .collect()
                };
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .gap_y(px(4.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(t.radius_sm)
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.line)
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap(px(4.))
                            .children(items),
                    )
                    .into_any_element()
            })
            .collect()
    } else {
        Vec::new()
    };

    surface_card(8., t)
        .p(px(10.))
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(160.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_ws::capability_audit_title(loc)),
                        )
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(s_ws::capability_audit_hint(loc)),
                        ),
                )
                .child(
                    chip_button(
                        "toggle-capability-audit",
                        if expanded {
                            s_ws::collapse_btn(loc)
                        } else {
                            s_ws::expand_btn(loc)
                        },
                        expanded,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.app.set_plugin_audit_expanded(!expanded);
                        this.notify_ui(cx);
                    })),
                ),
        )
        .when(!expanded && !summary_pills.is_empty(), |d| {
            d.child(div().flex().flex_wrap().gap(px(4.)).children(summary_pills))
        })
        .when(expanded, |d| d.child(vstack(4.).w_full().children(rows)))
        .into_any_element()
}

pub(super) fn render_plugin_directory_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let dir = m.plugins().plugin_directory();
    let expanded = dir.directory_expanded;
    let loading = dir.loading;
    let last_error = dir.last_error.clone();
    let active_cat = dir.category_filter;
    let updated_at = dir.registry.as_ref().and_then(|r| r.updated_at.clone());
    let has_registry = dir.registry.is_some();
    let query = m.form_value(DIR_SEARCH_KEY).trim().to_string();
    let installed_ids: BTreeSet<String> = m
        .plugins()
        .list()
        .iter()
        .map(|info| info.id.clone())
        .collect();
    let gh_installing = m.plugins().is_github_installing().is_some();

    let entries: Vec<RegistryEntry> = if expanded {
        m.plugins()
            .filtered_directory_entries(&query)
            .into_iter()
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let header = hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(160.))
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_ws::plugin_directory_title(loc)),
                        )
                        .when_some(updated_at, |d, date| {
                            d.child(badge_pill(
                                s_ws::plugin_dir_updated_label(loc, &date),
                                false,
                                t,
                                cx,
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::plugin_directory_hint(loc)),
                ),
        )
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .child(
                    chip_button(
                        "refresh-plugin-directory",
                        s_ws::plugin_dir_refresh_btn(loc, loading),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.app.set_plugin_directory_expanded(true);
                        let _ = this.app.refresh_plugin_directory();
                        this.notify_ui(cx);
                    })),
                )
                .child(
                    chip_button(
                        "toggle-plugin-directory",
                        if expanded {
                            s_ws::collapse_btn(loc)
                        } else {
                            s_ws::plugin_dir_browse_btn(loc)
                        },
                        expanded,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        let next = !expanded;
                        this.app.set_plugin_directory_expanded(next);
                        if next
                            && this.plugins().plugin_directory().registry.is_none()
                            && !this.plugins().plugin_directory().loading
                        {
                            let _ = this.app.refresh_plugin_directory();
                        }
                        this.notify_ui(cx);
                    })),
                ),
        );

    let mut card = surface_card(8., t).p(px(10.)).child(header);
    if !expanded {
        return card.into_any_element();
    }

    let filter_row = hstack(6.)
        .w_full()
        .flex_wrap()
        .child(
            chip_button(
                "plugin-dir-cat-all",
                s_ws::plugin_dir_all_filter(loc),
                active_cat.is_none(),
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.app.set_plugin_directory_category(None);
                this.notify_ui(cx);
            })),
        )
        .children(RegistryKind::ALL.into_iter().enumerate().map(|(ix, kind)| {
            chip_button(
                ("plugin-dir-cat", ix),
                s_ws::plugin_dir_kind_label(loc, kind),
                active_cat == Some(kind),
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.app.set_plugin_directory_category(Some(kind));
                this.notify_ui(cx);
            }))
        }));

    let search_input = render_text_field(
        model,
        TextFieldSpec {
            id: "settings-plugin-dir-search".into(),
            kind: TextFieldKind::Form {
                key: DIR_SEARCH_KEY.into(),
                seed: None,
                secret: false,
                on_enter: None,
            },
            placeholder: s_ws::plugin_dir_search_placeholder(loc).into(),
            height: px(28.),
            leading_icon: Some(Icon::Search),
            borderless: false,
        },
        Some(window),
        cx,
    );

    card = card.child(filter_row).child(search_input);

    if let Some(err) = last_error {
        card = card.child(
            div()
                .px(px(8.))
                .py(px(6.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.danger)
                .text_size(t.text_xs)
                .text_color(t.danger)
                .child(err),
        );
    }

    if loading && !has_registry {
        card = card.child(
            div()
                .py(px(10.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_ws::plugin_dir_loading_hint(loc)),
        );
    } else if !has_registry {
        card = card.child(
            div()
                .py(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_ws::plugin_dir_not_loaded_hint(loc)),
        );
    } else if entries.is_empty() {
        card = card.child(
            div()
                .py(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_ws::plugin_dir_no_matches_hint(loc)),
        );
    } else {
        let host_ver = env!("CARGO_PKG_VERSION");
        let prefer_en = loc == UiLocale::En;
        let mono_font = ThemeFonts::of(cx).mono;
        let entry_cards = entries.into_iter().enumerate().map(|(ix, entry)| {
            let installed = installed_ids.contains(&entry.id);
            let compatible = entry.is_compatible_with_host(host_ver);
            let entry_id = entry.id.clone();
            let title = entry.display_name(prefer_en).to_owned();
            let summary = entry.display_summary(prefer_en).to_owned();
            let min_ver = entry.min_iris_version.clone();
            let perm_pills: Vec<AnyElement> = entry
                .permissions_hint
                .iter()
                .map(|cap| badge_pill(capability_label(loc, *cap), false, t, cx).into_any_element())
                .collect();

            let action_el: AnyElement = if installed {
                badge_pill(s_ws::plugin_dir_installed_badge(loc), true, t, cx).into_any_element()
            } else if !compatible {
                let req = min_ver.as_deref().unwrap_or("?");
                badge_pill(s_ws::plugin_dir_requires_version(loc, req), false, t, cx)
                    .into_any_element()
            } else {
                chip_button(
                    ("plugin-dir-install", ix),
                    s_ws::plugin_dir_install_btn(loc),
                    !gh_installing,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    match this
                        .app
                        .install_registry_entry(&entry_id, env!("CARGO_PKG_VERSION"))
                    {
                        Ok(out) => this.apply_plugin_outcome(out, Some(w), cx),
                        Err(err) => this.show_error_toast(err, cx),
                    }
                }))
                .into_any_element()
            };

            vstack(6.)
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(t.radius_md)
                .bg(t.panel)
                .border_1()
                .border_color(t.line)
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(6.))
                        .child(
                            hstack(6.)
                                .flex_wrap()
                                .flex_1()
                                .min_w(px(160.))
                                .child(
                                    div()
                                        .text_size(t.text_md)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(title),
                                )
                                .child(badge_pill(
                                    s_ws::plugin_dir_kind_label(loc, entry.kind),
                                    false,
                                    t,
                                    cx,
                                ))
                                .when_some(entry.author, |d, author| {
                                    d.child(
                                        div()
                                            .text_size(t.text_xs)
                                            .text_color(t.text_faint)
                                            .child(author),
                                    )
                                }),
                        )
                        .child(action_el),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(summary),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .font_family(mono_font.clone())
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(entry.github_spec),
                )
                .when(!perm_pills.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap(px(4.)).children(perm_pills))
                })
                .into_any_element()
        });
        card = card.child(vstack(6.).w_full().children(entry_cards));
    }

    card.into_any_element()
}
