//! Settings -> Plugins sub-pages backed by read-only registry and audit state: the
//! community directory on `Discover` and the capability audit on `Permissions`.
//!
//! All user-facing copy lives in `ui/strings/settings/workspace.rs` (zero CJK literals here).

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use iris_app::{RegistryEntry, RegistryKind};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, vstack};
use super::super::state::settings_keys;
use super::super::strings::chrome::capability_label;
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use super::plugins::danger_pill;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

const DIR_SEARCH_KEY: &str = settings_keys::PLUGIN_DIR_SEARCH;

#[inline]
fn directory_action_element_id(kind: &str, entry_id: &str) -> SharedString {
    SharedString::from(format!("{kind}:{entry_id}"))
}

/// `Permissions`: installed plugins grouped by high-signal capability; each plugin chip
/// opens that plugin's detail page.
pub(super) fn render_capability_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let rows: Vec<AnyElement> = m
        .plugins()
        .capability_audit_summary()
        .into_iter()
        .enumerate()
        .map(|(gi, bucket)| {
            let count = bucket.entries.len();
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
                    .enumerate()
                    .map(|(ei, entry)| {
                        let label =
                            s_ws::audit_plugin_pill_label(loc, &entry.plugin_name, entry.enabled);
                        let pid = entry.plugin_id;
                        chip_button(
                            ("audit-plugin", gi * 1000 + ei),
                            label,
                            entry.enabled && !entry.official,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.open_plugin_detail(&pid, w, cx);
                            },
                        ))
                    })
                    .collect()
            };
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .px(px(10.))
                .py(px(8.))
                .when(gi > 0, |d| d.border_t_1().border_color(t.line))
                .child(
                    hstack(6.)
                        .flex_none()
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(s_ws::audit_group_label(loc, bucket.group)),
                        )
                        .child(badge_pill(count.to_string(), count > 0, t, cx)),
                )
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
        .collect();

    vstack(10.)
        .w_full()
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(s_ws::capability_audit_hint(loc)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .rounded(t.radius_md)
                .bg(t.card_bg)
                .border_1()
                .border_color(t.line)
                .children(rows),
        )
        .into_any_element()
}

/// `Discover`: the community registry with category chips, search and per-entry install;
/// installed entries link to their detail page.
pub(super) fn render_plugin_directory(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let dir = m.plugins().plugin_directory();
    let loading = dir.loading;
    let last_error = dir.last_error.clone();
    let active_cat = dir.category_filter;
    let updated_at = dir.registry.as_ref().and_then(|r| r.updated_at.clone());
    let has_registry = dir.registry.is_some();
    let query = m.form_value(DIR_SEARCH_KEY).trim().to_string();
    let installed_owners: BTreeMap<String, Option<String>> = m
        .plugins()
        .list()
        .iter()
        .map(|info| {
            let owner = info
                .installed
                .as_ref()
                .or_else(|| info.binding.as_ref().map(|b| &b.installed))
                .and_then(|ins| ins.github.as_deref())
                .map(|gh| gh.owner.clone());
            (info.id.clone(), owner)
        })
        .collect();
    let gh_installing = m.plugins().is_github_installing().is_some();
    let entries: Vec<RegistryEntry> = m
        .plugins()
        .filtered_directory_entries(&query)
        .into_iter()
        .cloned()
        .collect();

    let header = hbetween(8.)
        .w_full()
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(0.))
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
            chip_button(
                "refresh-plugin-directory",
                s_ws::plugin_dir_refresh_btn(loc, loading),
                false,
                t,
            )
            .flex_none()
            .busy_with_tip(loading, s_ws::plugin_dir_refresh_btn(loc, true))
            .on_click(model_listener(model, |this, _, _, cx| {
                if this.plugins().plugin_directory().loading {
                    return;
                }
                let wid = this.window_id;
                super::super::window_manager::WindowManager::set_plugin_updater_target(wid, cx);
                let _ = this.app.refresh_plugin_directory();
                cx.defer(move |cx| {
                    super::super::window_manager::WindowManager::broadcast_github_mirror(wid, cx);
                });
                this.notify_ui(cx);
            })),
        );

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
            height: px((34. * t.ui_scale).round()),
            leading_icon: Some(Icon::Search),
            borderless: false,
        },
        Some(window),
        cx,
    );

    let mut page = vstack(8.)
        .w_full()
        .child(header)
        .child(filter_row)
        .child(search_input);

    if let Some(err) = last_error {
        page = page.child(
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

    let empty_hint = if loading && !has_registry {
        Some(s_ws::plugin_dir_loading_hint(loc))
    } else if !has_registry {
        Some(s_ws::plugin_dir_not_loaded_hint(loc))
    } else if entries.is_empty() {
        Some(s_ws::plugin_dir_no_matches_hint(loc))
    } else {
        None
    };
    if let Some(hint) = empty_hint {
        return page
            .child(
                div()
                    .py(px(10.))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(hint),
            )
            .into_any_element();
    }

    let host_ver = env!("CARGO_PKG_VERSION");
    let prefer_en = loc == UiLocale::En;
    let mono_font = ThemeFonts::of(cx).mono;
    let entry_cards = entries.into_iter().map(|entry| {
        let installed_entry = installed_owners.get(&entry.id);
        let installed = installed_entry.is_some();
        let entry_owner = entry.github_owner();
        let source_migration = matches!(
            (installed_entry, entry_owner.as_deref()),
            (Some(Some(cur_owner)), Some(target_owner))
                if !cur_owner.eq_ignore_ascii_case(target_owner)
        );
        let compatible = entry.is_compatible_with_host(host_ver);
        let api_compat = entry.api_compatibility();
        let api_incompat_badge = s_ws::plugin_dir_api_incompat_badge(loc, &api_compat);
        let entry_installing = m.plugins().is_github_spec_installing(&entry.github_spec);
        let entry_id = entry.id.clone();
        let title = entry.display_name(prefer_en).to_owned();
        let summary = entry.display_summary(prefer_en).to_owned();
        let min_ver = entry.min_iris_version.clone();
        let perm_pills: Vec<AnyElement> = entry
            .permissions_hint
            .iter()
            .map(|cap| badge_pill(capability_label(loc, *cap), false, t, cx).into_any_element())
            .collect();

        let action_el: AnyElement = if installed && !source_migration {
            chip_button(
                directory_action_element_id("plugin-dir-open", &entry.id),
                s_ws::plugin_dir_installed_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.open_plugin_detail(&entry_id, w, cx);
            }))
        } else if !compatible {
            let req = min_ver.as_deref().unwrap_or("?");
            badge_pill(s_ws::plugin_dir_requires_version(loc, req), false, t, cx).into_any_element()
        } else if let Some(api_badge) = api_incompat_badge {
            danger_pill(api_badge, t, cx).into_any_element()
        } else {
            let btn_label = if entry_installing {
                s_ws::plugin_dir_fetching_btn(loc)
            } else if source_migration {
                s_ws::plugin_dir_switch_source_btn(loc)
            } else {
                s_ws::plugin_dir_install_btn(loc)
            };
            // Different packages can queue. Only the matching package is busy.
            let spec = entry.github_spec.clone();
            chip_button(
                directory_action_element_id("plugin-dir-install", &entry.id),
                btn_label,
                !gh_installing && !entry_installing,
                t,
            )
            .busy_with_tip(entry_installing, s_ws::plugin_dir_fetching_btn(loc))
            .on_click(model_listener(model, move |this, _, w, cx| {
                if this.plugins().is_github_spec_installing(&spec) {
                    return;
                }
                let wid = this.window_id;
                super::super::window_manager::WindowManager::set_plugin_updater_target(wid, cx);
                match this
                    .app
                    .install_registry_entry(&entry_id, env!("CARGO_PKG_VERSION"))
                {
                    Ok(out) => {
                        this.apply_plugin_outcome(out, Some(w), cx);
                        cx.defer(move |cx| {
                            super::super::window_manager::WindowManager::broadcast_github_mirror(
                                wid, cx,
                            );
                        });
                    }
                    Err(err) => this.show_error_toast(err, cx),
                }
            }))
        };

        vstack(6.)
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(t.radius_md)
            .bg(t.card_bg)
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
                hstack(0.).w_full().child(
                    ellipsis_text(entry.github_spec)
                        .flex_1()
                        .font_family(mono_font.clone())
                        .text_size(t.text_xs)
                        .text_color(t.text_faint),
                ),
            )
            .when(!perm_pills.is_empty(), |d| {
                d.child(div().flex().flex_wrap().gap(px(4.)).children(perm_pills))
            })
            .into_any_element()
    });

    page.child(vstack(6.).w_full().children(entry_cards))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::directory_action_element_id;

    #[test]
    fn directory_action_ids_follow_entry_identity_instead_of_visible_index() {
        let first = directory_action_element_id("plugin-dir-install", "demo.one");
        let second = directory_action_element_id("plugin-dir-install", "demo.two");
        assert_ne!(first, second);
        assert_eq!(first.as_ref(), "plugin-dir-install:demo.one");
    }
}
