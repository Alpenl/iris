//! Consent is bound to a Keymap preview, including displaced shortcuts.
use super::catalog::{content_label, scheme_name};
use crate::ui::kit::Appearance;
use iris_app::shortcuts::{Blocker, Command, Content, Keymap, Preview};

pub(super) fn review(current: &Keymap, preview: &Preview, a: Appearance) -> String {
    let candidate = preview.candidate();
    let old_scheme = scheme_name(current.scheme());
    let new_scheme = scheme_name(candidate.scheme());
    let count = preview.conflicts().len()
        + preview
            .gesture_changes()
            .iter()
            .filter(|change| change.conflict)
            .count();
    let mut lines = vec![if a.english() {
        let noun = if count == 1 { "conflict" } else { "conflicts" };
        format!("Scheme  {old_scheme} → {new_scheme}   ·   {count} {noun}")
    } else {
        format!("方案  {old_scheme} → {new_scheme}   ·   {count} 项冲突")
    }];
    let gesture_action = |choice: Option<iris_app::shortcuts::GestureAction>| {
        choice.map_or_else(
            || a.label("未设置", "Unassigned"),
            |action| a.label(action.zh(), action.en()),
        )
    };
    for change in preview.gesture_changes() {
        let warning = if change.conflict {
            a.label("（替换原手势）", " (replaces the current gesture)")
        } else {
            ""
        };
        lines.push(format!(
            "{} · {}    {} → {}{}",
            content_label(change.content, a),
            a.label(change.gesture.zh(), change.gesture.en()),
            gesture_action(change.before),
            gesture_action(change.after),
            warning
        ));
    }
    let command = |cmd: Command| a.label(cmd.zh(), cmd.en());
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
        lines.push(format!(
            "{} · {}    {}    {reason}",
            content_label(conflict.content, a),
            command(conflict.command),
            conflict.key
        ));
    }
    for scope in Content::ALL {
        for &cmd in Command::ALL.iter().filter(|cmd| cmd.applies(scope)) {
            let old = current.keys(cmd, scope);
            let new = candidate.keys(cmd, scope);
            if old != new {
                let describe = |keys: Vec<String>| {
                    if keys.is_empty() {
                        a.label("无", "None").into()
                    } else {
                        keys.join(a.label("、", ", "))
                    }
                };
                lines.push(format!(
                    "{} · {}    {} → {}",
                    content_label(scope, a),
                    command(cmd),
                    describe(old),
                    describe(new)
                ));
            } else if current.recorded(cmd, scope) != candidate.recorded(cmd, scope) {
                lines.push(format!(
                    "{} · {}    {}",
                    content_label(scope, a),
                    command(cmd),
                    a.label(
                        "已记录的按键有变，生效键位不变",
                        "Stored keys changed. Active shortcuts stay the same."
                    )
                ));
            }
        }
    }
    lines.join("\n")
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
        let mut a = Appearance::default();
        let summary = review(&map, &change, a);
        assert!(summary.contains("1 项冲突"));
        assert!(summary.contains("视频 · 鼠标中键") && summary.contains("切换静音 → 切换全屏"));
        a.apply(crate::ui::kit::Change::Language);
        let summary = review(&map, &change, a);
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
        let summary = review(&current, &candidate, Appearance::default());
        assert!(summary.contains("PotPlayer"));
        assert!(summary.contains("媒体信息") && summary.contains("tab"));
        assert!(summary.contains("切换画面比例") && summary.contains("f6"));
        let mut a = Appearance::default();
        a.apply(crate::ui::kit::Change::Language);
        let localized = review(&current, &candidate, a);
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
        let summary = review(&current, &reset, Appearance::default());
        assert!(summary.contains("视频") && summary.contains(TogglePause.zh()));
        current.confirm(reset).unwrap();
        assert_eq!(current.recorded(TogglePause, Video), ["space"]);
        assert_eq!(current.recorded(TogglePause, Audio), ["ctrl-shift-y"]);
        assert!(current.confirm(obsolete).is_err());
    }
}
