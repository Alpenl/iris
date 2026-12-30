//! Framed Direction C card for the devtools offline account exercise.
//!
//! Preserves the exact single non-focusable `Role::Label` (`palette-tip`)
//! carrying `Client::summary(...)`'s 3-line text with zero sibling text nodes
//! starting with `仅在本机模拟，离开演练即清空。`, and performs zero OS vault probes.
use super::{Client, Instant, Methods, Provider, repository, source};
use crate::ui::kit::{Appearance, BadgeTone, Glyph, IconSize, badge, hbetween, hstack, icons};
use gpui::{Div, Role, Stateful, div, prelude::*, px};

pub(in crate::ui) fn summary_card(
    client: &Client,
    a: Appearance,
    now: Instant,
    compact: bool,
) -> Stateful<Div> {
    let t = a.tokens();
    let text = client.summary(a.english(), now);
    let (identity_label, identity_tone) = match client.account.identity(now).map(|id| id.methods) {
        Some(Methods::Only(Provider::Google)) => ("A · Google", BadgeTone::Accent),
        Some(Methods::Only(Provider::GitHub)) => ("B · GitHub", BadgeTone::Accent),
        _ => (a.label("访客", "Guest"), BadgeTone::Neutral),
    };
    let repo_dot = if client.granted(repository(), now) {
        t.accent
    } else {
        t.text_faint
    };
    let source_dot = if client.granted(source(), now) {
        t.accent
    } else {
        t.text_faint
    };
    let calls = format!("#{}", client.service.calls);

    div()
        .id("account-trial-card")
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .rounded(t.r_md)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .when(!compact, |card| {
            card.child(
                hbetween(8.)
                    .w_full()
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        hstack(6.)
                            .child(icons::render(Glyph::Sliders, IconSize::Sm, t.accent, t))
                            .child(badge(
                                a.label("离线演练", "Offline sandbox"),
                                BadgeTone::Accent,
                                t,
                            ))
                            .child(badge(identity_label, identity_tone, t)),
                    )
                    .child(
                        hstack(5.)
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(6.))
                                    .rounded(t.r_pill)
                                    .bg(repo_dot),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(6.))
                                    .rounded(t.r_pill)
                                    .bg(source_dot),
                            )
                            .child(badge(calls, BadgeTone::Neutral, t)),
                    ),
            )
        })
        .child(
            div()
                .id("palette-tip")
                .role(Role::Label)
                .aria_value(text.clone())
                .flex_none()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .when(compact, |v| v.truncate())
                .child(text),
        )
}
