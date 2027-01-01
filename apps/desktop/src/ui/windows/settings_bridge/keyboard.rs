//! Only a successful profile write publishes keyboard settings to ordinary
//! windows. A palette override and the receiving window's gestures are local.
use super::{Desktop, Windows, editor, english_pref, settings_target, shortcuts, tr};
use crate::startup::Mode;
use gpui::{App, SharedString, WeakEntity, WindowHandle, WindowId};
use iris_app::{
    Phase,
    shortcuts::{Keyboard, Keymap, Preview},
};
use iris_data::{
    Profile,
    config::{DeviceFile, SavedKeymap},
};
use std::{io, rc::Rc};

#[derive(Default)]
pub(super) enum Store {
    #[default]
    Unread,
    Reading(Rc<()>, Option<SavedKeymap>),
    Blocked,
    Ready(Option<SavedKeymap>),
    Writing(Rc<()>, Option<SavedKeymap>),
}

impl Store {
    pub(super) fn saved(&self) -> Option<&SavedKeymap> {
        match self {
            Self::Ready(value) | Self::Reading(_, value) | Self::Writing(_, value) => {
                value.as_ref()
            }
            _ => None,
        }
    }

    pub(super) fn begin_read(&mut self) -> Rc<()> {
        let ticket = Rc::new(());
        *self = Self::Reading(ticket.clone(), self.saved().cloned());
        ticket
    }

    pub(super) fn loaded(
        &mut self,
        ticket: &Rc<()>,
        result: io::Result<Option<SavedKeymap>>,
    ) -> bool {
        if !matches!(self, Self::Reading(active, _) if Rc::ptr_eq(active, ticket)) {
            return false;
        }
        *self = result.map_or(Self::Blocked, Self::Ready);
        true
    }

    fn complete(&mut self, ticket: &Rc<()>, next: Option<SavedKeymap>) -> bool {
        let Self::Writing(active, before) = self else {
            return false;
        };
        if !Rc::ptr_eq(active, ticket) {
            return false;
        }
        *self = Self::Ready(next.or_else(|| before.take()));
        true
    }
}

fn checked(file: &mut DeviceFile<'_>) -> io::Result<Option<SavedKeymap>> {
    let saved = file.read::<SavedKeymap>()?;
    if saved
        .as_ref()
        .is_some_and(|s| !shortcuts::validate_keyboard(s))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(saved)
}

pub(super) fn read(profile: &Profile) -> io::Result<Option<SavedKeymap>> {
    checked(&mut DeviceFile::keymap(profile)?)
}

fn write(profile: &Profile, expected: Option<&SavedKeymap>, next: &SavedKeymap) -> io::Result<()> {
    let mut file = DeviceFile::keymap(profile)?;
    if checked(&mut file)?.as_ref() != expected {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    if !shortcuts::validate_keyboard(next) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.commit(next)
}

pub(in crate::ui) fn apply_saved_keymap(keymap: &mut Keymap, cx: &App) {
    if let Some(saved) = cx
        .try_global::<Windows>()
        .and_then(|w| w.bridge.keyboard.saved())
        && let Ok(preview) = shortcuts::restore_keyboard(keymap, saved)
    {
        let _ = keymap.confirm(preview);
    }
}

fn receive(
    mode: Mode,
    current: &Keymap,
    previous: &Keyboard,
    saved: &SavedKeymap,
) -> Option<Preview> {
    if mode != Mode::Normal || *previous != current.keyboard() {
        return None;
    }
    shortcuts::restore_keyboard(current, saved).ok()
}

pub(super) fn broadcast(
    cx: &mut App,
    exclude: Option<WindowId>,
    previous: Option<&SavedKeymap>,
    saved: &SavedKeymap,
) {
    let default = Keymap::default();
    let old = previous
        .and_then(|prev| shortcuts::restore_keyboard(&default, prev).ok())
        .map_or_else(
            || default.keyboard(),
            |review| review.candidate().keyboard(),
        );
    for handle in cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
    {
        if Some(handle.window_id()) == exclude {
            continue;
        }
        let _ = handle.update(cx, |view, _, cx| {
            if view.player.phase() != Phase::Closed
                && let Some(preview) = receive(view.mode, &view.keymap, &old, saved)
                && view.confirm_keymap(preview)
            {
                cx.notify();
            }
        });
    }
}

fn apply(
    source: WindowHandle<Desktop>,
    preview: Preview,
    cx: &mut App,
) -> Result<(), &'static str> {
    let en = english_pref(cx);
    let stale = tr(
        en,
        "键位已更改，请重新检查。",
        "Shortcuts changed. Review the change again.",
    );
    source
        .update(cx, |view, _, cx| {
            if view.player.phase() == Phase::Closed || !preview.applies_to(&view.keymap) {
                return Err(stale);
            }
            let gestures = preview.gesture_changes();
            if !gestures.is_empty()
                && view.mode == Mode::Normal
                && let Some(controls) = &view.device_controls
                && !controls.gestures(gestures)
            {
                return Err(tr(
                    en,
                    "手势已在其他窗口修改，请重新检查。",
                    "Gestures changed in another window. Review them again.",
                ));
            }
            if !view.confirm_keymap(preview) {
                return Err(stale);
            }
            cx.notify();
            Ok(())
        })
        .unwrap_or(Err(stale))
}

pub(super) fn status(message: impl Into<SharedString>, cx: &mut App) {
    if let Some(editor) = editor(cx) {
        editor.begin();
        editor.status = Some(message.into());
    }
}

/// Reuse the palette's exact bilingual change list, including displaced
/// commands, reserved Tab/F6, dormant duplicates and gesture changes.
pub(super) fn propose(
    settings: WindowId,
    mode: Mode,
    owner: &WeakEntity<Desktop>,
    preview: Preview,
    note: Option<String>,
    cx: &mut App,
) {
    let Some(source) = settings_target(settings, mode, owner, cx) else {
        return;
    };
    let Ok(view) = source.read(cx) else { return };
    let a = view.appearance;
    let baseline = (mode == Mode::Normal)
        .then(|| &cx.global::<Windows>().bridge)
        .and_then(|bridge| match &bridge.keyboard {
            Store::Ready(Some(saved)) => shortcuts::restore_keyboard(&view.keymap, saved).ok(),
            Store::Ready(None) => view
                .keymap
                .restore_keyboard(Keymap::default().keyboard())
                .ok(),
            _ => None,
        });
    let local = baseline
        .as_ref()
        .map(Preview::candidate)
        .filter(|map| map.keyboard() != view.keymap.keyboard());
    if preview.conflicts().is_empty() && note.is_none() && local.is_none() {
        return commit(settings, mode, owner, preview, cx);
    }
    let note = if local.is_some() {
        let warning = a.label(
            "此窗口临时调整的键位也将写入资料。",
            "Temporary bindings from this window will also be saved to the profile.",
        );
        Some(note.map_or_else(|| warning.into(), |note| format!("{note}\n{warning}")))
    } else {
        note
    };
    let text =
        crate::ui::palette::bindings::Review::new(local.unwrap_or(&view.keymap), &preview, note, a)
            .text(a);
    if let Some(state) = editor(cx) {
        state.stage(text.into(), preview);
    }
}

pub(super) fn commit(
    settings: WindowId,
    mode: Mode,
    owner: &WeakEntity<Desktop>,
    preview: Preview,
    cx: &mut App,
) {
    let Some(source) = settings_target(settings, mode, owner, cx) else {
        return;
    };
    let Ok(view) = source.read(cx) else { return };
    let en = english_pref(cx);
    if !preview.applies_to(&view.keymap) {
        return status(
            tr(
                en,
                "快捷键预览已过期，请重新检查。",
                "Shortcut preview expired. Review the change again.",
            ),
            cx,
        );
    }
    let keyboard_changed = view.keymap.keyboard() != preview.candidate().keyboard();
    let client = (mode == Mode::Normal && keyboard_changed)
        .then(|| cx.global::<Windows>().profile.clone())
        .flatten()
        .filter(|client| client.persistent());
    let Some(client) = client else {
        let applied = tr(en, "已应用到当前窗口。", "Applied to this window.");
        let message = apply(source, preview, cx).err().unwrap_or(applied);
        return status(message, cx);
    };
    let storage = &cx.global::<Windows>().bridge.keyboard;
    let Store::Ready(before) = storage else {
        let message = match storage {
            Store::Blocked => tr(
                en,
                "无法读取快捷键，已保留原文件。",
                "Could not read shortcuts. The original file was kept.",
            ),
            _ => tr(
                en,
                "正在读写快捷键，请稍后再试。",
                "Shortcuts are being read or saved. Please retry.",
            ),
        };
        return status(message, cx);
    };
    let Ok(saved) = shortcuts::save_keyboard(preview.candidate()) else {
        return status(
            tr(
                en,
                "快捷键超出资料容量，未作更改。",
                "Shortcuts exceed the profile limit. No changes were made.",
            ),
            cx,
        );
    };
    let failed = tr(
        en,
        "无法保存快捷键，已保留原有键位。",
        "Could not save shortcuts. Existing bindings were kept.",
    );
    let (previous, expected, next) = (before.clone(), before.clone(), saved.clone());
    let Ok(reply) = client.submit(move |db| write(db.profile(), expected.as_ref(), &next)) else {
        return status(failed, cx);
    };
    let ticket = Rc::new(());
    cx.global_mut::<Windows>().bridge.keyboard = Store::Writing(ticket.clone(), before.clone());
    status(tr(en, "正在保存快捷键…", "Saving shortcuts…"), cx);
    let request = editor(cx).map(|state| state.generation);
    let owner = owner.clone();
    cx.spawn(async move |cx| {
        // Dropping the pending reply cancels queued work on the profile actor.
        let success = matches!(reply.recv().await, Ok(Ok(())));
        cx.update(|cx| {
            let windows = cx.global_mut::<Windows>();
            if windows.quitting
                || !windows.profile.as_ref().is_some_and(|live| {
                    live.profile_id() == client.profile_id()
                        && live.session_id() == client.session_id()
                })
            {
                return;
            }
            if !windows
                .bridge
                .keyboard
                .complete(&ticket, success.then(|| saved.clone()))
            {
                return;
            }
            let same_editor = settings_target(settings, mode, &owner, cx).is_some()
                && editor(cx).map(|state| state.generation) == request;
            let message = if success {
                broadcast(cx, Some(source.window_id()), previous.as_ref(), &saved);
                if apply(source, preview, cx).is_ok() {
                    tr(en, "已保存快捷键。", "Shortcuts saved.")
                } else {
                    tr(
                        en,
                        "键位已保存，保留此窗口较新的更改。",
                        "Shortcuts saved. This window kept its newer changes.",
                    )
                }
            } else {
                failed
            };
            if same_editor {
                status(message, cx);
            }
            Windows::sync_settings_for(mode, None, None, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileWorker;
    use iris_app::shortcuts::{
        Command::{TogglePause, VolumeDown, VolumeUp},
        Content::{Audio, Video},
        Edit, Gesture,
    };
    use iris_data::ProfileMode;

    fn video_keys() -> SavedKeymap {
        let mut map = Keymap::default();
        for (cmd, key) in [(TogglePause, "f12"), (VolumeUp, "f8"), (VolumeDown, "f8")] {
            map.confirm(map.edit(cmd, Video, Edit::Replace(key)).unwrap())
                .unwrap();
        }
        shortcuts::save_keyboard(&map).unwrap()
    }

    #[test]
    fn a_writer_reply_survives_shutdown_and_the_next_profile_keeps_its_scope_and_conflict_owner() {
        let dir = tempfile::tempdir().unwrap();
        let saved = video_keys();
        futures::executor::block_on(async {
            let worker = ProfileWorker::start(dir.path().to_owned(), ProfileMode::Normal)
                .await
                .unwrap();
            let next = saved.clone();
            let pending = worker
                .client()
                .submit(move |db| write(db.profile(), None, &next))
                .unwrap();
            worker.shutdown().unwrap();
            pending.recv().await.unwrap().unwrap();
        });
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let current = read(&profile).unwrap().unwrap();
        assert_eq!(current, saved);
        let mut map = Keymap::default();
        map.confirm(shortcuts::restore_keyboard(&map, &current).unwrap())
            .unwrap();
        assert_eq!(map.recorded(TogglePause, Video), ["f12"]);
        assert_eq!(map.recorded(TogglePause, Audio), ["space"]);
        assert!(map.keys(VolumeUp, Video).is_empty());
        assert_eq!(map.keys(VolumeDown, Video).len(), 1);
        let reset = map.edit(VolumeDown, Video, Edit::Reset).unwrap();
        let next = shortcuts::save_keyboard(reset.candidate()).unwrap();
        assert!(write(&profile, None, &next).is_err());
        assert_eq!(read(&profile).unwrap().as_ref(), Some(&current));
        write(&profile, Some(&current), &next).unwrap();
        map.confirm(shortcuts::restore_keyboard(&map, &read(&profile).unwrap().unwrap()).unwrap())
            .unwrap();
        assert!(!map.customized(VolumeDown, Video));
        assert_eq!(map.keys(VolumeUp, Video).len(), 1);
        assert_eq!(map.recorded(TogglePause, Video), ["f12"]);
    }

    #[test]
    fn a_malformed_payload_inside_a_valid_device_envelope_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let mut file = DeviceFile::keymap(&profile).unwrap();
        assert!(file.read::<SavedKeymap>().unwrap().is_none());
        let broken = SavedKeymap {
            scheme: "iris_default".into(),
            payload: "{".into(),
        };
        file.commit(&broken).unwrap();
        let path = profile.root().unwrap().join("keymap.json");
        let original = std::fs::read(&path).unwrap();
        assert!(read(&profile).is_err());
        assert!(write(&profile, Some(&broken), &video_keys()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn a_peer_keeps_its_gestures_and_temporary_or_restricted_bindings() {
        let mut sibling = Keymap::default();
        let original = sibling.keyboard();
        sibling
            .confirm(sibling.edit_gesture(Video, Gesture::Click, None).unwrap())
            .unwrap();
        let saved = video_keys();
        for mode in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            assert!(receive(mode, &sibling, &original, &saved).is_none());
        }
        let accepted = receive(Mode::Normal, &sibling, &original, &saved).unwrap();
        assert!(accepted.gesture_changes().is_empty());
        assert_eq!(accepted.candidate().gesture(Video, Gesture::Click), None);
        sibling
            .confirm(
                sibling
                    .edit(TogglePause, Video, Edit::Replace("f9"))
                    .unwrap(),
            )
            .unwrap();
        assert!(receive(Mode::Normal, &sibling, &original, &saved).is_none());
        assert!(sibling.confirm(accepted).is_err());
    }

    #[test]
    fn an_obsolete_read_or_write_cannot_overwrite_later_profile_state() {
        let mut state = Store::default();
        let old = state.begin_read();
        let fresh = state.begin_read();
        assert!(!state.loaded(&old, Ok(None)));
        let saved = video_keys();
        assert!(state.loaded(&fresh, Ok(Some(saved.clone()))));
        assert_eq!(state.saved(), Some(&saved));
        let original = Rc::new(());
        state = Store::Writing(original.clone(), Some(saved.clone()));
        assert!(!state.complete(&Rc::new(()), None));
        assert!(state.complete(&original, None));
        assert_eq!(state.saved(), Some(&saved));
        let reload = state.begin_read();
        assert!(!state.complete(&original, None));
        assert!(state.loaded(&reload, Err(io::ErrorKind::InvalidData.into())));
        assert!(matches!(state, Store::Blocked));
    }
}
