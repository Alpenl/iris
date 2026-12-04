//! GitHub provenance badge, release link, auto-update toggle, pin release control,
//! and escalated-permission review button for plugin cards in Settings -> Plugins.

use gpui::{
    AnyElement, App, Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div,
    px,
};
use iris_app::PluginGithubCardState;
use iris_core::locale::UiLocale;
use iris_plugin_host::GithubSourceRecord;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{badge_pill, hbetween, hstack};
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_plugin_github_row(
    model: &Entity<WindowShell>,
    card_ix: usize,
    plugin_id: &str,
    gh: &GithubSourceRecord,
    card_state: Option<PluginGithubCardState>,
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
                    ("pl-gh-review", card_ix),
                    s_ws::plugin_gh_review_btn(loc, &version),
                    true,
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.open_plugin_github_review(&pid_review, cx);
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
                        ("pl-gh-chk", card_ix),
                        s_ws::check_updates_btn(loc, false),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.trigger_github_plugin_update_check(Some(&pid_check), cx);
                    })),
                );
            }
        }
    }

    if is_pinned {
        right_actions = right_actions.child(
            chip_button(
                ("pl-gh-unpin", card_ix),
                s_ws::plugin_gh_unpin_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.set_plugin_github_policy(&pid_policy, true, true, cx);
            })),
        );
    } else {
        right_actions = right_actions.child(
            chip_button(
                ("pl-gh-auto", card_ix),
                s_ws::plugin_gh_auto_update_btn(loc, auto_update),
                auto_update,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.set_plugin_github_policy(&pid_policy, !auto_update, false, cx);
            })),
        );
    }

    let mut left = hstack(6.).flex_1().min_w(px(140.)).flex_wrap().child(
        chip_button(("pl-gh-repo", card_ix), spec_label, false, t)
            .on_click(move |_, _, cx| cx.open_url(&repo_url)),
    );
    if let Some(tag) = release_tag {
        left = left.child(
            div()
                .min_w(px(0.))
                .font_family(ThemeFonts::of(cx).mono)
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .line_clamp(1)
                .text_ellipsis()
                .child(s_ws::plugin_gh_tag_label(loc, is_pinned, &tag)),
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
