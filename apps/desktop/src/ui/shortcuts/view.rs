//! Presentational Direction C UI helpers for shortcut schemes, monospace
//! keycap pills, gesture status badges, and conflict-review diffs.
//!
//! Pure view builders only: zero focus handles, zero `Role::Button` children,
//! and zero mutation of the live keymap or accessibility contracts.
use crate::ui::kit::{
    BadgeTone, Glyph, IconSize, ThemeTokens, badge, hbetween, hstack, icons, keycap,
    segmented_visual, vstack,
};
use gpui::{Div, FontWeight, div, prelude::*, px};
use iris_app::shortcuts::Scheme;

/// Non-focusable Direction C scheme indicator strip (`Iris | mpv | PotPlayer | IINA`)
/// for the `Page::Schemes` header without adding focus stops.
pub(in crate::ui) fn scheme_strip(active: Scheme, t: ThemeTokens) -> Div {
    let options = [
        ("Iris", active == Scheme::Iris),
        ("mpv", active == Scheme::Mpv),
        ("PotPlayer", active == Scheme::PotPlayer),
        ("IINA", active == Scheme::Iina),
    ];
    div()
        .w_full()
        .flex_none()
        .child(segmented_visual(&options, t))
}

/// Right-aligned monospace keycap pills (`IBM Plex Mono`, `1px t.line_strong`)
/// paired with an optional danger-tinted conflict badge (e.g. `原 TAB 用于导航`).
pub(in crate::ui) fn keycap_pills(
    keys: &[String],
    conflict_note: Option<&str>,
    t: ThemeTokens,
) -> Div {
    let conflict = conflict_note.map(str::trim).filter(|note| !note.is_empty());
    hstack(4.)
        .flex_none()
        .children(
            keys.iter()
                .map(|raw| raw.trim())
                .filter(|raw| !raw.is_empty())
                .map(|raw| keycap(raw.to_owned(), t)),
        )
        .when_some(conflict, |row, note| {
            row.child(badge(note.to_owned(), BadgeTone::Danger, t))
        })
}

/// Compact Direction C gesture slot pill (`Current` in accent with checkmark,
/// assigned in neutral, unassigned in muted).
pub(in crate::ui) fn gesture_badge(
    label: &str,
    assigned: bool,
    current: bool,
    t: ThemeTokens,
) -> Div {
    if current {
        return hstack(4.)
            .flex_none()
            .px(px(6.))
            .py(px(1.))
            .rounded(t.r_sm)
            .border_1()
            .border_color(t.accent)
            .bg(t.accent_tint)
            .child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
            .child(
                div()
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.accent)
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            );
    }
    let tone = if assigned {
        BadgeTone::Neutral
    } else {
        BadgeTone::Muted
    };
    badge(label.to_owned(), tone, t)
}

fn split_gesture_warning(detail: &str) -> (&str, Option<&str>) {
    for suffix in ["（替换原手势）", " (replaces the current gesture)"] {
        if let Some(prefix) = detail.strip_suffix(suffix) {
            return (prefix.trim_end(), Some(suffix.trim()));
        }
    }
    (detail, None)
}

fn header_has_conflicts(summary: &str) -> bool {
    let trimmed = summary.trim();
    trimmed
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse::<usize>()
        .is_ok_and(|count| count > 0)
}

/// Structured Direction C view for `palette::bindings::review` output.
///
/// Embed inside `#palette-review` (`Role::Document`, whose `aria_value` keeps
/// the raw review text verbatim).
pub(in crate::ui) fn review_document_view(body: &str, t: ThemeTokens) -> Div {
    let mut lines = body.lines().filter(|line| !line.trim().is_empty());
    let mut root = vstack(6.).w_full();

    if let Some(header) = lines.next() {
        if let Some((scheme_part, conflicts_part)) = header.split_once("   ·   ") {
            let tone = if header_has_conflicts(conflicts_part) {
                BadgeTone::Danger
            } else {
                BadgeTone::Neutral
            };
            root = root.child(
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .gap_y(px(4.))
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        hstack(6.)
                            .flex_1()
                            .min_w(px(0.))
                            .child(icons::render(Glyph::Sliders, IconSize::Sm, t.accent, t))
                            .child(
                                div()
                                    .text_size(t.text_sm)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(scheme_part.trim().to_owned()),
                            ),
                    )
                    .child(badge(conflicts_part.trim().to_owned(), tone, t)),
            );
        } else {
            root = root.child(
                div()
                    .w_full()
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(header.to_owned()),
            );
        }
    }

    for line in lines {
        let parts: Vec<&str> = line.split("    ").collect();
        let row = match parts.as_slice() {
            [subject, key, reason] => hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(4.))
                .px(px(8.))
                .py(px(5.))
                .rounded(t.r_sm)
                .bg(t.danger_tint)
                .border_1()
                .border_color(t.danger)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child((*subject).to_owned()),
                )
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .child(keycap((*key).to_owned(), t))
                        .child(badge((*reason).to_owned(), BadgeTone::Danger, t)),
                ),
            [subject, detail] => {
                let (core, warning) = split_gesture_warning(detail);
                let is_conflict = warning.is_some();
                let rhs = if let Some((before, after)) = core.split_once(" → ") {
                    hstack(5.)
                        .flex_wrap()
                        .child(
                            div()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(before.to_owned()),
                        )
                        .child(div().text_size(t.text_xs).text_color(t.accent).child("→"))
                        .child(keycap(after.to_owned(), t))
                        .when_some(warning, |el, warn| {
                            el.child(badge(warn.to_owned(), BadgeTone::Danger, t))
                        })
                } else {
                    hstack(5.)
                        .flex_wrap()
                        .child(badge(core.to_owned(), BadgeTone::Muted, t))
                        .when_some(warning, |el, warn| {
                            el.child(badge(warn.to_owned(), BadgeTone::Danger, t))
                        })
                };
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .gap_y(px(4.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(t.r_sm)
                    .bg(if is_conflict {
                        t.danger_tint
                    } else {
                        t.surface
                    })
                    .border_1()
                    .border_color(if is_conflict { t.danger } else { t.line })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .text_size(t.text_sm)
                            .text_color(t.text_muted)
                            .child((*subject).to_owned()),
                    )
                    .child(rhs)
            }
            _ => div()
                .w_full()
                .px(px(8.))
                .py(px(4.))
                .rounded(t.r_sm)
                .bg(t.surface)
                .border_1()
                .border_color(t.line)
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(line.to_owned()),
        };
        root = root.child(row);
    }

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_helpers_classify_conflicts_and_gesture_warnings() {
        assert!(header_has_conflicts("2 项冲突"));
        assert!(header_has_conflicts("1 conflict"));
        assert!(!header_has_conflicts("0 项冲突"));
        assert!(!header_has_conflicts("0 conflicts"));

        assert_eq!(
            split_gesture_warning("切换静音 → 切换全屏（替换原手势）"),
            ("切换静音 → 切换全屏", Some("（替换原手势）"))
        );
        assert_eq!(
            split_gesture_warning("Toggle mute → Toggle fullscreen (replaces the current gesture)"),
            (
                "Toggle mute → Toggle fullscreen",
                Some("(replaces the current gesture)")
            )
        );
        assert_eq!(split_gesture_warning("Space → F8"), ("Space → F8", None));
    }

    #[test]
    fn view_builders_render_across_all_six_builtin_themes() {
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let _ = scheme_strip(Scheme::PotPlayer, t);
            let _ = keycap_pills(&["Space".into(), "F8".into()], Some("原 TAB 用于导航"), t);
            let _ = gesture_badge("切换全屏", true, true, t);
            let _ = gesture_badge("未设置", false, false, t);
            let _ = review_document_view(
                "方案  Iris → PotPlayer   ·   1 项冲突\n视频 · 媒体详情    tab    系统或界面保留\n视频 · 鼠标中键    切换静音 → 切换全屏（替换原手势）\n视频 · 播放 / 暂停    Space → F8",
                t,
            );
        }
    }
}
