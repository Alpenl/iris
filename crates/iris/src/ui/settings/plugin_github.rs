//! GitHub provenance badge, release link, auto-update toggle, pin release control,
//! and escalated-permission review button on a plugin's detail page in Settings -> Plugins.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_app::PluginGithubCardState;
use iris_core::locale::UiLocale;
use iris_plugin_host::GithubSourceRecord;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{badge_pill, hbetween, hstack, vstack};
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_plugin_github_row(
    model: &Entity<WindowShell>,
    plugin_id: &str,
    gh: &GithubSourceRecord,
    card_state: Option<PluginGithubCardState>,
    checking: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let repo_url = gh.repo_html_url();
    let spec_label = gh.spec_label();
    let release_tag = gh.release_tag.clone();
    let is_pinned = gh.is_pinned();
    let auto_update = gh.auto_update;
    let pid_policy = plugin_id.to_owned();
    let pid_check = plugin_id.to_owned();
    let pid_review = plugin_id.to_owned();

    let mut right_actions = hstack(5.).flex_shrink_0().max_w_full().flex_wrap();

    match card_state {
        Some(PluginGithubCardState::PendingPermissionReview { version, .. }) => {
            right_actions = right_actions.child(
                chip_button(
                    "pl-gh-review",
                    s_ws::plugin_gh_review_btn(loc, &version),
                    true,
                    t,
                )
                .on_click(model_listener(model, move |this, _, window, cx| {
                    this.open_plugin_github_review(&pid_review, window, cx);
                })),
            );
        }
        Some(PluginGithubCardState::PendingPlaybackIdle { version }) => {
            right_actions = right_actions.child(badge_pill(
                s_ws::plugin_gh_pending_idle_badge(loc, &version),
                true,
                t,
                cx,
            ));
        }
        None => {
            if !is_pinned {
                right_actions = right_actions.child(
                    chip_button(
                        "pl-gh-chk",
                        s_ws::check_updates_btn(loc, checking),
                        false,
                        t,
                    )
                    .when(checking, |d| d.opacity(0.6).cursor_default())
                    .when(!checking, |d| {
                        d.on_click(model_listener(model, move |this, _, _, cx| {
                            this.trigger_github_plugin_update_check(Some(&pid_check), cx);
                        }))
                    }),
                );
            }
        }
    }

    if is_pinned {
        right_actions = right_actions.child(
            chip_button("pl-gh-unpin", s_ws::plugin_gh_unpin_btn(loc), false, t).on_click(
                model_listener(model, move |this, _, _, cx| {
                    this.set_plugin_github_policy(&pid_policy, true, true, cx);
                }),
            ),
        );
    } else {
        right_actions = right_actions.child(
            chip_button(
                "pl-gh-auto",
                s_ws::plugin_gh_auto_update_btn(loc, auto_update),
                auto_update,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.set_plugin_github_policy(&pid_policy, !auto_update, false, cx);
            })),
        );
    }

    let mono_font = ThemeFonts::of(cx).mono;
    let repo_link = div()
        .id("pl-gh-repo")
        .h(t.control_h_sm)
        .w_full()
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line_strong)
        .text_size(t.text_sm)
        .text_color(t.text_muted)
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .active(|s| s.bg(t.selected))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| cx.open_url(&repo_url))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .font_family(mono_font.clone())
                .line_clamp(1)
                .text_ellipsis()
                .child(spec_label),
        );

    let mut left = vstack(3.).flex_1().min_w(px(140.)).child(repo_link);
    if !is_pinned && let Some(tag) = release_tag {
        left = left.child(
            hstack(0.).w_full().child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .line_clamp(1)
                    .text_ellipsis()
                    .child(s_ws::plugin_gh_release_label(&tag)),
            ),
        );
    }

    hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .px(px(8.))
        .py(px(5.))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(left)
        .child(right_actions)
        .into_any_element()
}
