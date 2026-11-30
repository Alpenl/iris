//! GitHub provenance badge, release link, auto-update toggle, pin release control,
//! and escalated-permission review button for plugin cards in Settings -> Plugins.

use gpui::{
    AnyElement, Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div, px,
};
use iris_app::PluginGithubCardState;
use iris_plugin_host::GithubSourceRecord;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{badge_pill, hbetween, hstack};
use super::super::views::model_listener;
use crate::theme::{FONT_MONO, ThemeTokens};

pub(super) fn render_plugin_github_row(
    model: &Entity<WindowShell>,
    card_ix: usize,
    plugin_id: &str,
    gh: &GithubSourceRecord,
    card_state: Option<PluginGithubCardState>,
    t: ThemeTokens,
) -> AnyElement {
    let repo_url = gh.repo_html_url();
    let spec_label = gh.spec_label();
    let release_tag = gh.release_tag.clone();
    let is_pinned = gh.is_pinned();
    let auto_update = gh.auto_update;
    let pid_policy = plugin_id.to_owned();
    let pid_check = plugin_id.to_owned();
    let pid_review = plugin_id.to_owned();

    let mut right_actions = hstack(5.).flex_none();

    match card_state {
        Some(PluginGithubCardState::PendingPermissionReview { version, .. }) => {
            right_actions = right_actions.child(
                chip_button(
                    ("pl-gh-review", card_ix),
                    format!("审核新权限 v{version}"),
                    true,
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.open_plugin_github_review(&pid_review, cx);
                })),
            );
        }
        Some(PluginGithubCardState::PendingPlaybackIdle { version }) => {
            right_actions =
                right_actions.child(badge_pill(format!("v{version} 播完生效"), true, t));
        }
        None => {
            if !is_pinned {
                right_actions = right_actions.child(
                    chip_button(("pl-gh-chk", card_ix), "检查更新", false, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            this.trigger_github_plugin_update_check(Some(&pid_check), cx);
                        }),
                    ),
                );
            }
        }
    }

    if is_pinned {
        right_actions = right_actions.child(
            chip_button(("pl-gh-unpin", card_ix), "解除版本锁定", false, t).on_click(
                model_listener(model, move |this, _, _, cx| {
                    this.set_plugin_github_policy(&pid_policy, true, true, cx);
                }),
            ),
        );
    } else {
        right_actions = right_actions.child(
            chip_button(
                ("pl-gh-auto", card_ix),
                if auto_update {
                    "自动更新：开"
                } else {
                    "自动更新：关"
                },
                auto_update,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.set_plugin_github_policy(&pid_policy, !auto_update, false, cx);
            })),
        );
    }

    let mut left = hstack(6.).min_w(px(0.)).child(
        chip_button(("pl-gh-repo", card_ix), spec_label, false, t)
            .on_click(move |_, _, cx| cx.open_url(&repo_url)),
    );
    if let Some(tag) = release_tag {
        left = left.child(
            div()
                .font_family(FONT_MONO)
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .truncate()
                .child(if is_pinned {
                    format!("锁定 {tag}")
                } else {
                    format!("Release {tag}")
                }),
        );
    }

    hbetween(8.)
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
