//! Consent is bound to a Keymap preview, including displaced shortcuts.
use crate::ui::kit::{self, Appearance};
use gpui::{Div, div, prelude::*, px, relative};
use iris_app::shortcuts::{Blocker, Command, Content, GestureAction, Keymap, Preview, Scheme};

pub(in crate::ui) fn content_label(content: Content, a: Appearance) -> &'static str {
    match content {
        Content::Video => a.label("视频", "Video"),
        Content::Audio => a.label("音频", "Audio"),
        Content::Image => a.label("图片", "Photo"),
        Content::Document => a.label("文档", "Document"),
        Content::Idle => a.label("空窗", "Idle"),
    }
}

pub(in crate::ui) fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Iris => "Iris",
        Scheme::Mpv => "mpv",
        Scheme::PotPlayer => "PotPlayer",
        Scheme::Iina => "IINA",
    }
}

/// What a proposed keymap changes. The prompt draws it, and assistive
/// technology reads the same facts as text.
pub(in crate::ui) struct Review {
    note: Option<String>,
    schemes: [Scheme; 2],
    conflicts: usize,
    lines: Vec<Line>,
}

struct Line {
    subject: String,
    before: Option<String>,
    after: String,
    alert: Option<Alert>,
}

enum Alert {
    Replaces,
    Blocked(String),
}

impl Review {
    pub fn new(current: &Keymap, preview: &Preview, note: Option<String>, a: Appearance) -> Self {
        let candidate = preview.candidate();
        let mut lines = Vec::new();
        let gesture_action = |choice: Option<GestureAction>| {
            choice
                .map_or_else(
                    || a.label("未设置", "Unassigned"),
                    |action| a.label(action.zh(), action.en()),
                )
                .to_owned()
        };
        for change in preview.gesture_changes() {
            lines.push(Line {
                subject: format!(
                    "{} · {}",
                    content_label(change.content, a),
                    a.label(change.gesture.zh(), change.gesture.en())
                ),
                before: Some(gesture_action(change.before)),
                after: gesture_action(change.after),
                alert: change.conflict.then_some(Alert::Replaces),
            });
        }
        let subject = |scope: Content, cmd: Command| {
            format!(
                "{} · {}",
                content_label(scope, a),
                a.label(cmd.zh(), cmd.en())
            )
        };
        for conflict in preview.conflicts() {
            let reason = match conflict.with {
                Blocker::Host(_) => a
                    .label("系统或界面保留", "Reserved by the system or interface")
                    .to_owned(),
                Blocker::Command(other) if a.english() => format!("Used by {}", other.en()),
                Blocker::Command(other) => format!("由「{}」使用", other.zh()),
                Blocker::Ambiguous => a
                    .label(
                        "重复绑定，暂不执行",
                        "Duplicate shortcut, currently inactive",
                    )
                    .to_owned(),
            };
            lines.push(Line {
                subject: subject(conflict.content, conflict.command),
                before: None,
                after: conflict.key.to_string(),
                alert: Some(Alert::Blocked(reason)),
            });
        }
        let describe = |keys: Vec<String>| {
            if keys.is_empty() {
                a.label("无", "None").to_owned()
            } else {
                keys.join(a.label("、", ", "))
            }
        };
        for scope in Content::ALL {
            for &cmd in Command::ALL.iter().filter(|cmd| cmd.applies(scope)) {
                let old = current.keys(cmd, scope);
                let new = candidate.keys(cmd, scope);
                let (before, after) = if old != new {
                    (Some(describe(old)), describe(new))
                } else if current.recorded(cmd, scope) != candidate.recorded(cmd, scope) {
                    let kept = a.label(
                        "已记录的按键有变，生效键位不变",
                        "Stored keys changed. Active shortcuts stay the same.",
                    );
                    (None, kept.to_owned())
                } else {
                    continue;
                };
                lines.push(Line {
                    subject: subject(scope, cmd),
                    before,
                    after,
                    alert: None,
                });
            }
        }
        Self {
            note,
            schemes: [current.scheme(), candidate.scheme()],
            conflicts: preview.conflicts().len()
                + preview
                    .gesture_changes()
                    .iter()
                    .filter(|change| change.conflict)
                    .count(),
            lines,
        }
    }

    fn conflicts(&self, a: Appearance) -> String {
        match (self.conflicts, a.english()) {
            (count, false) => format!("{count} 项冲突"),
            (1, true) => "1 conflict".into(),
            (count, true) => format!("{count} conflicts"),
        }
    }

    pub fn text(&self, a: Appearance) -> String {
        let scheme = format!(
            "{}  {} → {}   ·   {}",
            a.label("方案", "Scheme"),
            scheme_name(self.schemes[0]),
            scheme_name(self.schemes[1]),
            self.conflicts(a)
        );
        let lines = self.lines.iter().map(|line| {
            let before = line
                .before
                .as_ref()
                .map_or_else(String::new, |before| format!("{before} → "));
            let alert = match &line.alert {
                Some(Alert::Replaces) => a
                    .label("（替换原手势）", " (replaces the current gesture)")
                    .to_owned(),
                Some(Alert::Blocked(reason)) => format!("    {reason}"),
                None => String::new(),
            };
            format!("{}    {before}{}{alert}", line.subject, line.after)
        });
        self.note
            .iter()
            .cloned()
            .chain([scheme])
            .chain(lines)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// One line for each change, what it replaces dimmed and trouble in red.
    pub fn view(&self, a: Appearance) -> Div {
        let t = a.tokens();
        let line =
            |subject: String, before: Option<String>, after: String, alert: Option<String>| {
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(16.))
                    .child(
                        div()
                            .flex_none()
                            .max_w(relative(0.5))
                            .text_color(t.text_dim)
                            .child(subject),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap_x(px(8.))
                            .children(before.map(|before| {
                                div().text_color(t.text_dim).child(format!("{before}  →"))
                            }))
                            .child(after)
                            .children(alert.map(|alert| div().text_color(t.danger).child(alert))),
                    )
            };
        let [old, new] = self.schemes.map(scheme_name);
        kit::vstack(8.)
            .w_full()
            .text_size(t.text_sm)
            .line_height(relative(1.5))
            .children(self.note.clone())
            .when(self.conflicts > 0, |v| {
                v.child(div().text_color(t.danger).child(self.conflicts(a)))
            })
            .when(old != new, |v| {
                v.child(line(
                    a.label("方案", "Scheme").into(),
                    Some(old.into()),
                    new.into(),
                    None,
                ))
            })
            .children(self.lines.iter().map(|change| {
                line(
                    change.subject.clone(),
                    change.before.clone(),
                    change.after.clone(),
                    change.alert.as_ref().map(|alert| match alert {
                        Alert::Replaces => a
                            .label("替换原手势", "Replaces the current gesture")
                            .to_owned(),
                        Alert::Blocked(reason) => reason.clone(),
                    }),
                )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::{Command::*, Content::*, Edit, Scheme};

    #[test]
    fn gesture_review_names_the_old_and_new_action_before_any_change() {
        use iris_app::shortcuts::{Gesture, GestureAction};
        let mut map = Keymap::default();
        map.confirm(
            map.edit_gesture(Video, Gesture::Middle, Some(GestureAction::Mute))
                .unwrap(),
        )
        .unwrap();
        let change = map
            .edit_gesture(Video, Gesture::Middle, Some(GestureAction::Fullscreen))
            .unwrap();
        let a = Appearance::default();
        let summary = Review::new(&map, &change, None, a).text(a);
        assert!(summary.contains("1 项冲突"));
        assert!(summary.contains("视频 · 鼠标中键") && summary.contains("切换静音 → 切换全屏"));
        let a = a.with_english(true);
        let summary = Review::new(&map, &change, None, a).text(a);
        assert!(
            summary.contains("1 conflict") && summary.contains("Toggle mute → Toggle fullscreen")
        );
        assert_eq!(
            map.gesture(Video, Gesture::Middle),
            Some(GestureAction::Mute)
        );
    }

    #[test]
    fn proposal_reports_navigation_conflicts_without_installing_anything() {
        let current = Keymap::default();
        let candidate = current.switch(Scheme::PotPlayer);
        let zh = Appearance::default();
        let summary = Review::new(&current, &candidate, None, zh).text(zh);
        assert!(summary.contains("PotPlayer"));
        assert!(summary.contains("媒体信息") && summary.contains("tab"));
        assert!(summary.contains("切换画面比例") && summary.contains("f6"));
        let a = Appearance::default().with_english(true);
        let localized = Review::new(&current, &candidate, None, a).text(a);
        assert!(localized.contains(ToggleInfo.en()) && localized.contains("tab"));
        assert!(localized.contains(CycleAspect.en()) && localized.contains("f6"));
        assert!(localized.contains("Reserved by the system or interface"));
        assert!(!localized.contains("冲突"));
        assert_eq!(current.scheme(), Scheme::Iris);
    }

    #[test]
    fn a_review_resets_only_the_chosen_media_and_cannot_replace_later_edits() {
        let mut current = Keymap::default();
        for scope in [Video, Audio] {
            let change = current
                .edit(TogglePause, scope, Edit::Replace("ctrl-shift-y"))
                .unwrap();
            current.confirm(change).unwrap();
        }
        let reset = current.edit(TogglePause, Video, Edit::Reset).unwrap();
        let obsolete = current.switch(Scheme::Iina);
        let a = Appearance::default();
        let summary = Review::new(&current, &reset, None, a).text(a);
        assert!(summary.contains("视频") && summary.contains(TogglePause.zh()));
        current.confirm(reset).unwrap();
        assert_eq!(current.recorded(TogglePause, Video), ["space"]);
        assert_eq!(current.recorded(TogglePause, Audio), ["ctrl-shift-y"]);
        assert!(current.confirm(obsolete).is_err());
    }
}
