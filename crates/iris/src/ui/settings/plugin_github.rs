//! GitHub provenance badge, release link, auto-update toggle, pin release control,
//! and escalated-permission review button on a plugin's detail page in Settings -> Plugins.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use iris_app::PluginGithubCardState;
use iris_core::locale::UiLocale;
use iris_plugin_host::GithubSourceRecord;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, vstack};
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::theme::{SPACE_SM, ThemeFonts, ThemeTokens};

const REPO_MIN_W: f32 = 140.;
const ROW_GAP_Y: f32 = 6.;
const ROW_PAD_Y: f32 = 5.;

pub(super) struct PluginGithubRow<'a> {
    pub(super) plugin_id: &'a str,
    pub(super) gh: &'a GithubSourceRecord,
    pub(super) card_state: Option<PluginGithubCardState>,
    pub(super) checking: bool,
    pub(super) loc: UiLocale,
}

pub(super) fn render_plugin_github_row(
    model: &Entity<WindowShell>,
    row: PluginGithubRow<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let PluginGithubRow {
        plugin_id,
        gh,
        card_state,
        checking,
        loc,
    } = row;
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
                    .busy_with_tip(checking, s_ws::check_updates_btn(loc, true))
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if !this.plugins().is_checking_github_updates() {
                            this.trigger_github_plugin_update_check(Some(&pid_check), cx);
                        }
                    })),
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
        .px(px(SPACE_SM))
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
            ellipsis_text(spec_label)
                .flex_1()
                .font_family(mono_font.clone()),
        );

    let mut left = vstack(3.).flex_1().min_w(px(REPO_MIN_W)).child(repo_link);
    if !is_pinned && let Some(tag) = release_tag {
        left = left.child(
            hstack(0.).w_full().child(
                ellipsis_text(s_ws::plugin_gh_release_label(&tag))
                    .flex_1()
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            ),
        );
    }

    hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(ROW_GAP_Y))
        .px(px(SPACE_SM))
        .py(px(ROW_PAD_Y))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(left)
        .child(right_actions)
        .into_any_element()
}
