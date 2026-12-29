//! Consent is bound to a Keymap preview, including displaced shortcuts.
use super::catalog::{content_name, scheme_name};
use iris_app::shortcuts::{Blocker, Command, Content, Keymap, Preview};

pub(super) fn review(current: &Keymap, preview: &Preview) -> String {
    let candidate = preview.candidate();
    let mut lines = vec![format!(
        "方案  {} → {}   ·   {} 项冲突",
        scheme_name(current.scheme()),
        scheme_name(candidate.scheme()),
        preview.conflicts().len()
    )];
    for conflict in preview.conflicts() {
        let reason = match conflict.with {
            Blocker::Host(_) => "系统或界面保留".to_owned(),
            Blocker::Command(other) => format!("由「{}」使用", other.zh()),
            Blocker::Ambiguous => "重复绑定，暂不执行".to_owned(),
        };
        lines.push(format!(
            "{} · {}    {}    {reason}",
            content_name(conflict.content),
            conflict.command.zh(),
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
                        "无".into()
                    } else {
                        keys.join("、")
                    }
                };
                lines.push(format!(
                    "{} · {}    {} → {}",
                    content_name(scope),
                    cmd.zh(),
                    describe(old),
                    describe(new)
                ));
            } else if current.recorded(cmd, scope) != candidate.recorded(cmd, scope) {
                lines.push(format!(
                    "{} · {}    已记录的按键有变，生效键位不变",
                    content_name(scope),
                    cmd.zh()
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
    fn proposal_reports_navigation_conflicts_without_installing_anything() {
        let current = Keymap::default();
        let candidate = current.switch(Scheme::PotPlayer);
        let summary = review(&current, &candidate);
        assert!(summary.contains("PotPlayer"));
        assert!(summary.contains("媒体详情") && summary.contains("tab"));
        assert!(summary.contains("切换画面比例") && summary.contains("f6"));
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
        let summary = review(&current, &reset);
        assert!(summary.contains("视频") && summary.contains(TogglePause.zh()));
        current.confirm(reset).unwrap();
        assert_eq!(current.recorded(TogglePause, Video), ["space"]);
        assert_eq!(current.recorded(TogglePause, Audio), ["ctrl-shift-y"]);
        assert!(current.confirm(obsolete).is_err());
    }
}
