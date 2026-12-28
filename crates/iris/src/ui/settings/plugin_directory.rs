//! Settings -> Plugins -> Discover. Community directory and registry controls.
//!
//! All user-facing copy lives in `ui/strings/settings/workspace.rs` (zero CJK literals here).

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled,
    Window, div, prelude::FluentBuilder, px,
};
use iris_app::{RegistryEntry, RegistryKind};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, text_label, vstack};
use super::super::state::settings_keys;
use super::super::strings::chrome::capability_label;
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use super::plugins::{MIN_COL_MD, PAD_CARD, PAD_COMPACT, danger_pill};
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

const DIR_SEARCH_KEY: &str = settings_keys::PLUGIN_DIR_SEARCH;

#[inline]
fn directory_action_element_id(kind: &str, entry_id: &str) -> SharedString {
    SharedString::from(format!("{kind}:{entry_id}"))
}

fn render_directory_header(
    model: &Entity<WindowShell>,
    loading: bool,
    updated_at: Option<&str>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    hbetween(8.)
        .w_full()
        .child(
            vstack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .child(text_label(
                            s_ws::plugin_directory_title(loc),
                            t.text_md,
                            t.text,
                        ))
                        .when_some(updated_at, |d, date| {
                            d.child(badge_pill(
                                s_ws::plugin_dir_updated_label(loc, date),
                                false,
                                t,
                                cx,
                            ))
                        }),
                )
                .child(text_label(
                    s_ws::plugin_directory_hint(loc),
                    t.text_xs,
                    t.text_faint,
                )),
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
        )
}

fn render_directory_filter_row(
    model: &Entity<WindowShell>,
    active_cat: Option<RegistryKind>,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    hstack(6.)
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
                this.app.plugins_mut().set_plugin_directory_category(None);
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
                this.app
                    .plugins_mut()
                    .set_plugin_directory_category(Some(kind));
                this.notify_ui(cx);
            }))
        }))
}

struct DirectoryCardCtx<'a> {
    m: &'a WindowShell,
    installed_owners: BTreeMap<&'a str, Option<&'a str>>,
    gh_installing: bool,
    loc: UiLocale,
    mono_font: SharedString,
    t: ThemeTokens,
}

fn render_directory_entry_action(
    model: &Entity<WindowShell>,
    entry: &RegistryEntry,
    ctx: &DirectoryCardCtx<'_>,
    cx: &App,
) -> AnyElement {
    let loc = ctx.loc;
    let t = ctx.t;
    let installed = ctx.installed_owners.get(entry.id.as_str());
    let source_migration = installed.copied().flatten().is_some_and(|owner| {
        entry
            .github_owner()
            .is_some_and(|target| !owner.eq_ignore_ascii_case(&target))
    });
    let entry_id = entry.id.clone();

    if installed.is_some() && !source_migration {
        return chip_button(
            directory_action_element_id("plugin-dir-open", &entry.id),
            s_ws::plugin_dir_installed_btn(loc),
            false,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.open_plugin_detail(&entry_id, w, cx);
        }));
    }

    if !entry.is_compatible_with_host(env!("CARGO_PKG_VERSION")) {
        let req = entry.min_iris_version.as_deref().unwrap_or("?");
        return badge_pill(s_ws::plugin_dir_requires_version(loc, req), false, t, cx)
            .into_any_element();
    }

    let api_compat = entry.api_compatibility();
    if let Some(api_badge) = s_ws::plugin_dir_api_incompat_badge(loc, &api_compat) {
        return danger_pill(api_badge, t, cx).into_any_element();
    }

    let entry_installing = ctx
        .m
        .plugins()
        .is_github_spec_installing(&entry.github_spec);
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
        !ctx.gh_installing && !entry_installing,
        t,
    )
    .busy_with_tip(entry_installing, s_ws::plugin_dir_fetching_btn(loc))
    .on_click(model_listener(model, move |this, _, w, cx| {
        if this.plugins().is_github_spec_installing(&spec) {
            return;
        }
        let wid = this.window_id;
        match this
            .app
            .install_registry_entry(&entry_id, env!("CARGO_PKG_VERSION"))
        {
            Ok(out) => {
                this.apply_plugin_outcome(out, Some(w), cx);
                cx.defer(move |cx| {
                    super::super::window_manager::WindowManager::broadcast_github_mirror(wid, cx);
                });
            }
            Err(err) => this.show_error_toast(err, cx),
        }
    }))
}

fn render_directory_entry_card(
    model: &Entity<WindowShell>,
    entry: &RegistryEntry,
    ctx: &DirectoryCardCtx<'_>,
    cx: &App,
) -> AnyElement {
    let loc = ctx.loc;
    let t = ctx.t;
    let prefer_en = loc == UiLocale::En;
    let title = entry.display_name(prefer_en).to_owned();
    let summary = entry.display_summary(prefer_en).to_owned();
    let action_el = render_directory_entry_action(model, entry, ctx, cx);

    vstack(6.)
        .w_full()
        .px(px(PAD_CARD))
        .py(px(SPACE_SM))
        .rounded(t.radius_md)
        .bg(t.card_bg)
        .border_1()
        .border_color(t.line)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(PAD_COMPACT))
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .flex_1()
                        .min_w(px(MIN_COL_MD))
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
                        .when_some(entry.author.clone(), |d, author| {
                            d.child(text_label(author, t.text_xs, t.text_faint))
                        }),
                )
                .child(action_el),
        )
        .child(text_label(summary, t.text_sm, t.text_dim))
        .children(entry.dependencies.iter().map(|dep| {
            text_label(
                s_ws::plugin_dependency_label(loc, dep),
                t.text_sm,
                t.text_dim,
            )
        }))
        .child(
            hstack(0.).w_full().child(
                ellipsis_text(entry.github_spec.clone())
                    .flex_1()
                    .font_family(ctx.mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            ),
        )
        .when(!entry.permissions_hint.is_empty(), |d| {
            d.child(
                div().flex().flex_wrap().gap(px(SPACE_XS)).children(
                    entry
                        .permissions_hint
                        .iter()
                        .map(|cap| badge_pill(capability_label(loc, *cap), false, t, cx)),
                ),
            )
        })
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
    let updated_at = dir.registry.as_ref().and_then(|r| r.updated_at.as_deref());
    let has_registry = dir.registry.is_some();
    let entries = m
        .plugins()
        .filtered_directory_entries(m.form_value(DIR_SEARCH_KEY));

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
        .child(render_directory_header(
            model, loading, updated_at, loc, t, cx,
        ))
        .child(render_directory_filter_row(model, active_cat, loc, t))
        .child(search_input);

    if let Some(err) = last_error {
        page = page.child(
            div()
                .px(px(SPACE_SM))
                .py(px(PAD_COMPACT))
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
                    .py(px(PAD_CARD))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(hint),
            )
            .into_any_element();
    }

    let card_ctx = DirectoryCardCtx {
        m,
        installed_owners: m
            .plugins()
            .list()
            .iter()
            .map(|info| {
                let owner = info
                    .installed
                    .as_ref()
                    .or_else(|| info.binding.as_ref().map(|b| &b.installed))
                    .and_then(|ins| ins.github.as_deref())
                    .map(|gh| gh.owner.as_str());
                (info.id.as_str(), owner)
            })
            .collect(),
        gh_installing: m.plugins().is_github_installing().is_some(),
        loc,
        mono_font: ThemeFonts::of(cx).mono,
        t,
    };
    let entry_cards = entries
        .into_iter()
        .map(|entry| render_directory_entry_card(model, entry, &card_ctx, cx));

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
