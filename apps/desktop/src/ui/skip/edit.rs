//! A review captures the actual player time once. A moving clock cannot
//! change the requested cut between reviewing and applying it.
use super::{Desktop, FolderSkip, Published, Snapshot};
use crate::ui::kit::Appearance;
use gpui::Context;
use iris_app::{LoadId, Phase, State};
use iris_data::db::DbError;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Intro,
    Outro,
    NoIntro,
    NoOutro,
    Clear,
    Undo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Edit {
    cut: Cut,
    revision: Option<u64>,
    rule: FolderSkip,
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct Choices(Published);

impl Choices {
    pub(in crate::ui) fn edits(self) -> impl Iterator<Item = Edit> {
        let rule = self.0.snapshot.rule;
        let intro = rule.intro_seconds != 0;
        let outro = rule.outro_seconds != 0;
        [
            Some(Cut::Intro),
            Some(Cut::Outro),
            intro.then_some(Cut::NoIntro),
            outro.then_some(Cut::NoOutro),
            (intro && outro).then_some(Cut::Clear),
            self.0.undo.map(|_| Cut::Undo),
        ]
        .into_iter()
        .flatten()
        .map(move |cut| Edit {
            revision: self.0.snapshot.revision,
            rule,
            cut,
        })
    }

    fn selected(self, edit: Edit, state: State) -> Option<FolderSkip> {
        if !self.edits().any(|active| active == edit) {
            return None;
        }
        let duration = state.duration?;
        let mut next = edit.rule;
        let seconds = |d: Duration| u16::try_from(d.as_secs()).ok().filter(|&s| s > 0);
        match edit.cut {
            Cut::Intro => next.intro_seconds = seconds(state.position)?,
            Cut::Outro => next.outro_seconds = seconds(duration.checked_sub(state.position)?)?,
            Cut::NoIntro => next.intro_seconds = 0,
            Cut::NoOutro => next.outro_seconds = 0,
            Cut::Clear => next = FolderSkip::default(),
            Cut::Undo => next = self.0.undo?,
        }
        // Clearing an existing cut is always possible, even if this episode
        // is too short for a previously valid rule from the same directory.
        if matches!(edit.cut, Cut::Intro | Cut::Outro)
            && Duration::from_secs(
                u64::from(next.intro_seconds) + u64::from(next.outro_seconds) + 1,
            ) > duration
        {
            return None;
        }
        (next != edit.rule).then_some(next)
    }
}

impl Edit {
    pub(in crate::ui) fn id(self) -> &'static str {
        match self.cut {
            Cut::Intro => "folder-skip-intro",
            Cut::Outro => "folder-skip-outro",
            Cut::NoIntro => "folder-skip-clear-intro",
            Cut::NoOutro => "folder-skip-clear-outro",
            Cut::Clear => "folder-skip-clear",
            Cut::Undo => "folder-skip-undo",
        }
    }

    pub(in crate::ui) fn label(self, english: bool) -> String {
        let intro = self.rule.intro_seconds;
        let outro = self.rule.outro_seconds;
        match (self.cut, english) {
            (Cut::Intro, false) => format!("本目录 · 跳过片头至当前位置（现为 {intro} 秒）"),
            (Cut::Intro, true) => {
                format!("Folder · Skip intro to current position (now {intro} s)")
            }
            (Cut::Outro, false) => format!("本目录 · 从当前位置跳过片尾（现为 {outro} 秒）"),
            (Cut::Outro, true) => format!("Folder · Skip credits from here (now {outro} s)"),
            (Cut::NoIntro, false) => "本目录 · 取消跳过片头".into(),
            (Cut::NoIntro, true) => "Folder · Stop skipping intros".into(),
            (Cut::NoOutro, false) => "本目录 · 取消跳过片尾".into(),
            (Cut::NoOutro, true) => "Folder · Stop skipping credits".into(),
            (Cut::Clear, false) => "本目录 · 清除片头片尾规则".into(),
            (Cut::Clear, true) => "Folder · Clear intro and credits skips".into(),
            (Cut::Undo, false) => "本目录 · 撤销上一次跳过规则更改".into(),
            (Cut::Undo, true) => "Folder · Undo last skip change".into(),
        }
    }
}

pub(in crate::ui) struct Review {
    load: LoadId,
    duration: Duration,
    base: Snapshot,
    next: FolderSkip,
    undo: bool,
}

impl Review {
    fn body(&self, a: Appearance, folder: &str) -> String {
        let old = self.base.rule;
        let new = self.next;
        let (from, to) = (old.intro_seconds, new.intro_seconds);
        let (before, after) = (old.outro_seconds, new.outro_seconds);
        if a.english() {
            format!(
                "Current folder “{folder}” only, excluding subfolders.\nIntro  {from} s → {to} s\nCredits from end  {before} s → {after} s\n\nWhole seconds, rounded down. Zero disables a cut. Intro applies on next open. Credits require uninterrupted playback. Videos with less than one second left between cuts are unaffected. Temporary profiles forget changes on exit."
            )
        } else {
            format!(
                "只应用于当前目录「{folder}」中的视频，不含子目录。\n片头　{from} 秒 → {to} 秒\n片尾倒数　{before} 秒 → {after} 秒\n\n按整秒向下取整，0 秒表示关闭。片头从下次打开起生效，片尾仅在连续播放经过切点时跳过。两段之间不足一秒的视频不跳过。临时资料退出后不保留设置。"
            )
        }
    }
}

fn changed(a: Appearance) -> &'static str {
    a.label(
        "视频或目录规则已更改，请重新打开设置核对。",
        "Video or folder skips changed. Reopen Settings to review.",
    )
}

fn failed(a: Appearance) -> &'static str {
    a.label(
        "未能保存跳过规则，请检查资料目录后重试。",
        "Could not save folder skips. Check your profile and retry.",
    )
}

impl Desktop {
    pub(in crate::ui) fn folder_choices(&self) -> Option<Choices> {
        let state = self.player.state();
        if !matches!(self.player.phase(), Phase::Playing | Phase::Paused)
            || !state.can_step_frames
            || state.still_image
            || state.duration.is_none_or(|d| d.is_zero())
        {
            return None;
        }
        Some(Choices(self.current_folder()?.shared.get()))
    }

    pub(in crate::ui) fn preview_folder(
        &self,
        edit: Edit,
    ) -> Result<(Review, String), &'static str> {
        let a = self.appearance;
        let binding = self.current_folder().ok_or_else(|| changed(a))?;
        let choices = self.folder_choices().ok_or_else(|| changed(a))?;
        if edit.revision != choices.0.snapshot.revision {
            return Err(changed(a));
        }
        let state = self.player.state();
        let next = choices.selected(edit, state).ok_or_else(|| {
            a.label(
            "请移动到新的切点，取整后须至少跳过一秒，片头与片尾间至少保留一秒。",
            "Pick a different cut. Skip at least one whole second and leave a second between cuts.",
        )
        })?;
        let review = Review {
            load: binding.load,
            base: choices.0.snapshot,
            next,
            duration: state.duration.ok_or_else(|| changed(a))?,
            undo: edit.cut == Cut::Undo,
        };
        let body = review.body(a, &binding.label);
        Ok((review, body))
    }

    pub(in crate::ui) fn apply_folder(&mut self, review: Review, cx: &mut Context<Self>) {
        let a = self.appearance;
        let Some((binding, client)) =
            self.current_folder()
                .zip(self.profile.as_ref())
                .filter(|(binding, _)| {
                    binding.load == review.load
                        && self.player.state().duration == Some(review.duration)
                        && self
                            .folder_choices()
                            .is_some_and(|choices| choices.0.snapshot == review.base)
                })
        else {
            self.message = Some(changed(a));
            cx.notify();
            return;
        };
        let shared = binding.shared.clone();
        let Ok(pending) = review.base.write(client, review.next) else {
            self.message = Some(failed(a));
            cx.notify();
            return;
        };
        self.message = Some(a.label("正在保存目录规则…", "Saving folder skips…"));
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = pending.recv().await;
            let notice = match result {
                Ok(Ok(snapshot)) => {
                    if shared.get().snapshot.revision <= snapshot.revision {
                        shared.set(Published {
                            snapshot,
                            undo: (!review.undo).then_some(review.base.rule),
                        });
                    }
                    a.label("本目录的跳过规则已保存", "Folder skips saved")
                }
                Ok(Err(DbError::Conflict | DbError::Stale)) => changed(a),
                _ => failed(a),
            };
            let _ = view.update(cx, |view, cx| {
                if view.current_folder().is_some_and(|binding| {
                    binding.load == review.load
                        && binding.shared.get().snapshot.folder == review.base.folder
                }) {
                    view.message = Some(notice);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileWorker;
    use crate::progress::folders::Folder;
    use futures::executor::block_on;
    use iris_app::Player;
    use iris_data::ProfileMode;
    use tempfile::TempDir;

    #[test]
    fn cuts_use_playback_seconds_keep_a_gap_and_can_be_removed_from_a_short_episode() {
        let root = TempDir::new().unwrap();
        block_on(async {
            let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let request = Player::default().open(root.path().join("one.mkv")).unwrap();
            let folder = Folder::capture(&client, ProfileMode::Normal, &request).unwrap();
            let empty = folder.read(&client).await.unwrap();
            let initial = Choices(Published {
                snapshot: empty,
                undo: None,
            });
            let at = |ms, seconds| State {
                position: Duration::from_millis(ms),
                duration: Some(Duration::from_secs(seconds)),
                can_step_frames: true,
                ..State::default()
            };
            let choose =
                |choices: Choices, cut| choices.edits().find(|entry| entry.cut == cut).unwrap();
            let intro = choose(initial, Cut::Intro);
            let outro = choose(initial, Cut::Outro);
            assert_eq!(initial.edits().count(), 2);
            assert!(initial.selected(intro, at(999, 100)).is_none());
            assert!(initial.selected(outro, at(100_001, 100)).is_none());
            assert!(initial.selected(intro, at(65_536_000, 80_000)).is_none());
            let first = initial.selected(intro, at(10_999, 100)).unwrap();
            assert_eq!(first.intro_seconds, 10);
            let second = initial.selected(outro, at(84_500, 100)).unwrap();
            assert_eq!(second.outro_seconds, 15);
            assert_eq!(
                empty,
                folder.read(&client).await.unwrap(),
                "review alone never writes"
            );
            let both = FolderSkip {
                intro_seconds: 10,
                outro_seconds: 15,
            };
            let snapshot = empty
                .write(&client, both)
                .unwrap()
                .recv()
                .await
                .unwrap()
                .unwrap();
            let active = Choices(Published {
                snapshot,
                undo: Some(first),
            });
            assert!(active.selected(intro, at(20_000, 100)).is_none(), "old row");
            assert!(
                active
                    .selected(choose(active, Cut::Intro), at(85_000, 100))
                    .is_none()
            );
            assert_eq!(
                active
                    .selected(choose(active, Cut::Intro), at(84_000, 100))
                    .unwrap()
                    .intro_seconds,
                84
            );
            for (cut, expected) in [
                (Cut::NoIntro, second),
                (Cut::NoOutro, first),
                (Cut::Clear, FolderSkip::default()),
                (Cut::Undo, first),
            ] {
                assert_eq!(
                    active.selected(choose(active, cut), at(1_000, 4)),
                    Some(expected)
                );
            }
            assert_eq!(folder.read(&client).await.unwrap(), snapshot);
            worker.shutdown().unwrap();
        });
    }
}
