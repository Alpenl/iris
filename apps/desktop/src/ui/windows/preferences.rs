//! Apply the field shown in a mounted row against that row's original
//! revision. Only the profile writer may decide whether rebasing is safe.
use super::{Desktop, Playback, ProfileClient, Windows};
use crate::{
    profile::{Pending, PreferenceEdit, SubmitError},
    startup::Mode,
};
use gpui::{App, Context, Window, WindowId};
use iris_app::Phase;
use iris_data::config::{Change, Preferences, Revision};
use std::{collections::HashMap, io::ErrorKind, time::Duration};

pub(super) struct Writes {
    revision: Revision,
    submitted: u64,
    applied: u64,
    notices: HashMap<WindowId, u64>,
}

impl Writes {
    pub(super) fn new(revision: Revision) -> Self {
        Self {
            revision,
            submitted: 0,
            applied: 0,
            notices: HashMap::new(),
        }
    }

    fn take_notice(&mut self, id: WindowId, order: u64) -> bool {
        if self.notices.get(&id) != Some(&order) {
            return false;
        }
        self.notices.remove(&id);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Seek(Duration),
    Simultaneous(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Edit {
    session: u64,
    base: Revision,
    field: Field,
}

fn next_step(current: Duration) -> u64 {
    [1, 2, 5, 10, 15, 30, 60]
        .into_iter()
        .find(|n| Duration::from_secs(*n) > current)
        .unwrap_or(1)
}

impl Edit {
    pub(in crate::ui) fn id(self) -> &'static str {
        match self.field {
            Field::Seek(_) => "profile-seek-step",
            Field::Simultaneous(_) => "profile-simultaneous-playback",
        }
    }

    pub(in crate::ui) fn keywords(self) -> &'static str {
        match self.field {
            Field::Seek(_) => "seek step skip seconds 定位 快进 快退 秒数",
            Field::Simultaneous(_) => "simultaneous playback windows 并行 多窗口 互斥",
        }
    }

    pub(in crate::ui) fn label(self, english: bool) -> String {
        match (self.field, english) {
            (Field::Seek(current), false) => format!(
                "短跳步长从 {} 秒改为 {} 秒",
                current.as_secs_f64(),
                next_step(current)
            ),
            (Field::Seek(current), true) => format!(
                "Change seek step from {} s to {} s",
                current.as_secs_f64(),
                next_step(current)
            ),
            (Field::Simultaneous(true), false) => "仅允许一个普通窗口播放".into(),
            (Field::Simultaneous(true), true) => "Play in one regular window at a time".into(),
            (Field::Simultaneous(false), false) => "允许多个普通窗口同时播放".into(),
            (Field::Simultaneous(false), true) => {
                "Allow simultaneous playback in regular windows".into()
            }
        }
    }

    fn change(self) -> Change {
        match self.field {
            Field::Seek(current) => Change::SeekStep(next_step(current) as f64),
            Field::Simultaneous(current) => Change::SimultaneousPlayback(!current),
        }
    }
}

impl Windows {
    fn edit_session(&self, mode: Mode, client: Option<&ProfileClient>) -> Option<u64> {
        let active = self.normal(mode)?.profile.as_ref()?;
        let source = client?;
        (source.session_id() == active.session_id() && source.profile_id() == active.profile_id())
            .then_some(active.session_id())
    }

    fn choices(&self, mode: Mode, client: Option<&ProfileClient>) -> Option<[Edit; 2]> {
        let session = self.edit_session(mode, client)?;
        let base = self.edits.as_ref()?.revision;
        Some(
            [
                Field::Seek(self.playback.step),
                Field::Simultaneous(self.playback.simultaneous),
            ]
            .map(|field| Edit {
                session,
                base,
                field,
            }),
        )
    }

    fn submit_edit(
        &mut self,
        mode: Mode,
        client: Option<&ProfileClient>,
        edit: Edit,
    ) -> Result<(u64, Pending<PreferenceEdit>), SubmitError> {
        if self.edit_session(mode, client) != Some(edit.session) {
            return Err(SubmitError::Disabled);
        }
        let writes = self.edits.as_mut().ok_or(SubmitError::Disabled)?;
        let order = writes.submitted.checked_add(1).ok_or(SubmitError::Closed)?;
        let pending = client
            .ok_or(SubmitError::Disabled)?
            .edit_preferences(edit.base, vec![edit.change()])?;
        writes.submitted = order;
        Ok((order, pending))
    }

    // Config is serialized on the writer, but foreground tasks may wake in
    // reverse order. A later successful snapshot includes every prior commit.
    fn publish_edit(&mut self, session: u64, order: u64, result: (Revision, Preferences)) -> bool {
        if self.quitting
            || self
                .profile
                .as_ref()
                .is_none_or(|p| p.session_id() != session)
        {
            return false;
        }
        let Some(writes) = &mut self.edits else {
            return false;
        };
        if order <= writes.applied || order > writes.submitted {
            return false;
        }
        writes.applied = order;
        writes.revision = result.0;
        if self.playback.simultaneous != result.1.simultaneous_playback {
            self.latest_playing = None;
        }
        self.playback = Playback::from(&result.1);
        true
    }
}

impl Desktop {
    pub(in crate::ui) fn playback_choices(&self, cx: &App) -> Option<[Edit; 2]> {
        if self.player.phase() == Phase::Closed || self.choosing {
            return None;
        }
        cx.try_global::<Windows>()?
            .choices(self.mode, self.profile.as_ref())
    }

    pub(in crate::ui) fn save_playback_choice(
        &mut self,
        edit: Edit,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let id = window.window_handle().window_id();
        let owner = self.command_owner();
        let entity = cx.entity_id();
        let windows = cx.global_mut::<Windows>();
        if windows
            .owners
            .get(&id)
            .is_none_or(|view| view.entity_id() != entity)
        {
            return;
        }
        let Ok((order, pending)) = windows.submit_edit(self.mode, self.profile.as_ref(), edit)
        else {
            if let Some(writes) = &mut windows.edits {
                writes.notices.remove(&id);
            }
            self.message = Some(self.appearance.label(
                "资料暂时不可写，请重新打开设置后重试",
                "Profile unavailable. Reopen settings and try again.",
            ));
            cx.notify();
            return;
        };
        if let Some(writes) = &mut windows.edits {
            writes.notices.insert(id, order);
        }
        self.message = Some(
            self.appearance
                .label("正在保存播放设置", "Saving playback settings"),
        );
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let result = pending.recv().await;
            cx.update(|cx| {
                let windows = cx.global_mut::<Windows>();
                let message = match result {
                    Ok(Ok(snapshot)) => {
                        // An earlier successful edit may already be included
                        // in a peer's result. Its own window still needs a reply.
                        windows.publish_edit(edit.session, order, snapshot);
                        (
                            "普通窗口的播放设置已保存",
                            "Playback settings saved for regular windows",
                        )
                    }
                    Ok(Err(error)) if error.kind() == ErrorKind::AlreadyExists => (
                        "设置已更改，请重新打开设置后再选择",
                        "Settings changed. Reopen settings and choose again.",
                    ),
                    _ => (
                        "播放设置未保存，请检查资料目录",
                        "Could not save playback settings. Check the profile folder.",
                    ),
                };
                // An accepted profile edit outlives the source window, but
                // only that live window and media may receive its notice.
                if windows.quitting
                    || windows
                        .profile
                        .as_ref()
                        .is_none_or(|p| p.session_id() != edit.session)
                    || !windows
                        .edits
                        .as_mut()
                        .is_some_and(|w| w.take_notice(id, order))
                    || windows
                        .owners
                        .get(&id)
                        .is_none_or(|view| view.entity_id() != entity)
                {
                    return;
                }
                let _ = weak.update(cx, |view, cx| {
                    if view.mode == Mode::Normal
                        && view.player.phase() != Phase::Closed
                        && view.command_owner() == owner
                        && view
                            .profile
                            .as_ref()
                            .is_some_and(|p| p.session_id() == edit.session)
                    {
                        view.message = Some(view.appearance.label(message.0, message.1));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Location, ProfileWorker};
    use futures::executor::block_on;
    use iris_data::ProfileMode;
    use std::{fs, path::Path};

    fn open(parent: &Path, existing: Option<u64>) -> (ProfileWorker, Windows) {
        let location = match existing {
            None => Location::Create {
                parent: parent.to_owned(),
                portable: false,
            },
            Some(id) => Location::Reopen {
                parent: parent.to_owned(),
                expected: Some(id),
                portable: false,
                inspect: false,
            },
        };
        let (worker, (revision, playback)) = block_on(ProfileWorker::start_with(
            location,
            ProfileMode::Normal,
            |_, config| {
                let c = config.unwrap();
                ((c.revision(), Playback::from(c.preferences())), None)
            },
        ))
        .unwrap();
        let windows = Windows {
            profile: Some(worker.client()),
            playback,
            edits: Some(Writes::new(revision)),
            ..Windows::default()
        };
        (worker, windows)
    }

    #[test]
    fn private_actions_cannot_borrow_a_live_writers_settings_or_history() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let first = writer.client();
        let second = writer.client();
        let id = first.profile_id();
        let session = first.session_id();
        let settings = parent.join("iris-next/settings.toml");
        windows.history = Some(std::rc::Rc::new(std::cell::RefCell::new(
            crate::progress::History::new(first.clone()),
        )));
        let [seek, simultaneous] = windows.choices(Mode::Normal, Some(&first)).unwrap();
        assert!(windows.normal(Mode::Normal).unwrap().history.is_some());
        assert!(windows.choices(Mode::Normal, None).is_none());
        assert_eq!(seek.id(), "profile-seek-step");
        assert!(seek.label(false).contains("5 秒改为 10 秒"));
        assert!(simultaneous.label(true).contains("one regular window"));
        for (mode, edit) in [
            (Mode::Private, seek),
            (Mode::Private, simultaneous),
            (Mode::Safe, seek),
            #[cfg(feature = "devtools")]
            (Mode::Probe, simultaneous),
        ] {
            assert!(windows.normal(mode).is_none());
            // Even a retained ordinary row and a real client are insufficient.
            assert!(windows.choices(mode, Some(&first)).is_none());
            assert!(matches!(
                windows.submit_edit(mode, Some(&first), edit),
                Err(SubmitError::Disabled)
            ));
        }
        assert!(!settings.exists());
        let (a, one) = windows
            .submit_edit(Mode::Normal, Some(&first), seek)
            .unwrap();
        let (b, both) = windows
            .submit_edit(Mode::Normal, Some(&second), simultaneous)
            .unwrap();
        let (_, stale) = windows
            .submit_edit(Mode::Normal, Some(&second), seek)
            .unwrap();
        let both = block_on(both.recv()).unwrap().unwrap();
        let first_only = block_on(one.recv()).unwrap().unwrap();
        let one_window = WindowId::from(1u64);
        let peer = WindowId::from(2u64);
        let writes = windows.edits.as_mut().unwrap();
        writes.notices.insert(one_window, a);
        writes.notices.insert(peer, b);
        assert_eq!(
            block_on(stale.recv()).unwrap().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(windows.publish_edit(session, b, both.clone()));
        assert!(windows.edits.as_mut().unwrap().take_notice(peer, b));
        assert!(!windows.publish_edit(session, a, first_only));
        let writes = windows.edits.as_mut().unwrap();
        assert!(writes.take_notice(one_window, a));
        writes.notices.insert(one_window, b);
        assert!(!writes.take_notice(one_window, a));
        assert!(writes.take_notice(one_window, b));
        assert!(!writes.take_notice(one_window, b));
        assert!(!windows.publish_edit(session, b, both.clone()));
        assert_eq!(windows.playback.step, Duration::from_secs(10));
        assert!(!windows.playback.simultaneous);
        let saved = fs::read(&settings).unwrap();
        assert!(windows.choices(Mode::Private, None).is_none());
        assert!(matches!(
            windows.submit_edit(Mode::Private, Some(&second), simultaneous),
            Err(SubmitError::Disabled)
        ));
        windows.quitting = true;
        assert!(windows.choices(Mode::Normal, Some(&second)).is_none());
        writer.shutdown().unwrap();

        let (reopened, mut current) = open(&parent, Some(id));
        let client = reopened.client();
        assert_ne!(client.session_id(), session);
        assert_eq!(current.playback.step, Duration::from_secs(10));
        assert!(!current.playback.simultaneous);
        assert!(current.choices(Mode::Normal, Some(&first)).is_none());
        assert!(matches!(
            current.submit_edit(Mode::Normal, Some(&client), seek),
            Err(SubmitError::Disabled)
        ));
        assert!(!current.publish_edit(session, b, both));
        reopened.shutdown().unwrap();
        assert_eq!(fs::read(settings).unwrap(), saved);
    }

    #[test]
    fn matching_labels_after_two_peer_edits_do_not_restore_the_old_revision() {
        use crate::ui::kit::{Appearance, Change as Display};
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let first = writer.client();
        let peer = writer.client();
        let [seek, stale] = windows.choices(Mode::Normal, Some(&first)).unwrap();
        let original = Appearance::default();
        let mut appearance = original;
        for change in [Display::Theme, Display::Size, Display::Language] {
            assert!(appearance.apply(change));
        }
        assert_ne!(appearance.colors(), original.colors());
        assert_ne!(appearance.metrics(), original.metrics());
        assert_eq!(stale.label(original.english()), "仅允许一个普通窗口播放");
        assert_eq!(
            stale.label(appearance.english()),
            "Play in one regular window at a time"
        );
        for expected in [false, true] {
            let [_, choice] = windows.choices(Mode::Normal, Some(&peer)).unwrap();
            let (order, reply) = windows
                .submit_edit(Mode::Normal, Some(&peer), choice)
                .unwrap();
            let snapshot = block_on(reply.recv()).unwrap().unwrap();
            assert!(windows.publish_edit(peer.session_id(), order, snapshot));
            assert_eq!(windows.playback.simultaneous, expected);
        }
        let [_, current] = windows.choices(Mode::Normal, Some(&first)).unwrap();
        assert_eq!(current.label(false), stale.label(false));
        assert_ne!(current.base, stale.base);
        let settings = parent.join("iris-next/settings.toml");
        let saved = fs::read(&settings).unwrap();
        let (_, rejected) = windows
            .submit_edit(Mode::Normal, Some(&first), stale)
            .unwrap();
        assert_eq!(
            block_on(rejected.recv()).unwrap().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&settings).unwrap(), saved);
        // The unchanged field from that same page can still be rebased.
        let (order, reply) = windows
            .submit_edit(Mode::Normal, Some(&first), seek)
            .unwrap();
        let snapshot = block_on(reply.recv()).unwrap().unwrap();
        assert!(windows.publish_edit(first.session_id(), order, snapshot));
        assert!(appearance.apply(Display::Reset));
        assert_eq!(appearance, original);
        writer.shutdown().unwrap();
        let (reopened, current) = open(&parent, Some(first.profile_id()));
        assert!(current.playback.simultaneous);
        assert_eq!(current.playback.step, Duration::from_secs(10));
        reopened.shutdown().unwrap();
    }

    #[test]
    fn a_replaced_configuration_is_never_overwritten_by_a_mounted_choice() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let client = writer.client();
        let [seek, _] = windows.choices(Mode::Normal, Some(&client)).unwrap();
        let path = parent.join("iris-next/settings.toml");
        fs::write(&path, b"unknown = 7\nseek_step = 2.5\n").unwrap();
        let (_, pending) = windows
            .submit_edit(Mode::Normal, Some(&client), seek)
            .unwrap();
        assert!(block_on(pending.recv()).unwrap().is_err());
        assert_eq!(windows.playback.step, Duration::from_secs(5));
        writer.shutdown().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"unknown = 7\nseek_step = 2.5\n");
        assert_eq!(next_step(Duration::from_millis(2500)), 5);
        assert_eq!(next_step(Duration::from_secs(60)), 1);
    }
}
