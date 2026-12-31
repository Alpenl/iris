//! The profile owns the device file. GPUI only receives an in-memory copy.
use super::geometry::{DisplayKey, Mode, Pin, Rect, Saved, Scale};
use crate::startup;
use gpui::{Global, WindowId};
use iris_data::{
    Profile,
    config::{Change, Config, DeviceFile, Preferences, Revision},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    normal: [f32; 4],
    display: Option<DisplayKey>,
    maximized: bool,
    fullscreen: bool,
}

impl TryFrom<Snapshot> for Saved {
    type Error = io::Error;
    fn try_from(record: Snapshot) -> io::Result<Self> {
        let [x, y, w, h] = record.normal;
        let normal = Rect::new(x, y, w, h);
        if !normal.valid() || (record.fullscreen && record.maximized) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid saved window bounds",
            ));
        }
        Ok(Self {
            normal,
            display: record.display,
            mode: if record.fullscreen {
                Mode::Fullscreen
            } else if record.maximized {
                Mode::Maximized
            } else {
                Mode::Windowed
            },
        })
    }
}

impl From<Saved> for Snapshot {
    fn from(saved: Saved) -> Self {
        let Rect { x, y, w, h } = saved.normal;
        Self {
            normal: [x, y, w, h],
            display: saved.display,
            maximized: saved.mode == Mode::Maximized,
            fullscreen: saved.mode == Mode::Fullscreen,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Open {
    Keep,
    Resize(Scale),
    Fullscreen,
}

#[derive(Clone, Copy)]
pub(super) struct Policy {
    pub open: Open,
    pub fit: bool,
    pub frameless: bool,
    pub pin: Pin,
    pub hide: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self::from(&Preferences::default())
    }
}

impl From<&Preferences> for Policy {
    fn from(prefs: &Preferences) -> Self {
        Self {
            open: match prefs.open_window_size.as_str() {
                "50%" => Open::Resize(Scale::Half),
                "100%" => Open::Resize(Scale::Actual),
                "150%" => Open::Resize(Scale::OneAndHalf),
                "200%" => Open::Resize(Scale::Double),
                "fullscreen" => Open::Fullscreen,
                _ => Open::Keep,
            },
            fit: prefs.fit_window_to_video,
            frameless: prefs.frameless_window,
            pin: match prefs.always_on_top_mode.as_str() {
                "always" => Pin::Always,
                "while_playing" => Pin::WhilePlaying,
                _ => Pin::Never,
            },
            hide: Duration::from_millis(u64::from(prefs.fullscreen_hide_ms.clamp(1000, 10000))),
        }
    }
}

impl Policy {
    /// A frameless window has nowhere to put black bars.
    pub(super) fn fits(&self) -> bool {
        self.fit || self.frameless
    }
}

/// The profile worker reads this copy only after the UI has finished.
/// No profile, file, or configuration handle crosses that boundary.
#[derive(Clone, Copy, Default)]
struct Changes {
    pending: Option<Saved>,
    pin_edit: Option<Pin>,
    frameless_edit: Option<bool>,
}

#[derive(Clone, Default)]
pub(crate) struct LayoutState {
    pub(super) policy: Policy,
    pub(super) original: Option<Saved>,
    active: Option<WindowId>,
    changes: Arc<Mutex<Changes>>,
    frozen: bool,
    writable: bool,
    pub(in crate::ui) invalid_layout: bool,
}

impl Global for LayoutState {}

impl LayoutState {
    pub(super) fn edit_pin(&mut self, pin: Pin) {
        if self.frozen {
            return;
        }
        self.policy.pin = pin;
        self.changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pin_edit = Some(pin);
    }

    pub(super) fn edit_frameless(&mut self, on: bool) {
        if self.frozen {
            return;
        }
        self.policy.frameless = on;
        self.changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .frameless_edit = Some(on);
    }

    pub(super) fn activate(&mut self, id: WindowId) {
        if self.writable && !self.frozen {
            self.active = Some(id);
        }
    }

    pub(super) fn remember(&self, id: WindowId, value: Saved) {
        if self.writable && !self.frozen && self.active == Some(id) && value.normal.valid() {
            self.changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending = Some(value);
        }
    }

    /// Process-wide quit may bring a different sibling to the front.
    pub(in crate::ui) fn freeze(&mut self) {
        self.frozen = true;
    }
}

/// This borrow outlives GPUI. A load error never creates a writable handle.
pub(crate) struct Layout<'profile> {
    store: Option<DeviceFile<'profile>>,
    base: Option<(u64, Revision)>,
    state: LayoutState,
}

impl<'profile> Layout<'profile> {
    pub(crate) fn damaged(profile: &Profile) -> io::Result<Option<iris_data::config::DamagedFile>> {
        DeviceFile::layout(profile)?.damaged::<Snapshot>(|value| Saved::try_from(value).is_ok())
    }

    fn disabled() -> Self {
        Self {
            store: None,
            base: None,
            state: LayoutState::default(),
        }
    }

    pub(crate) fn open(
        mode: startup::Mode,
        profile: &'profile Profile,
        config: &Config<'_>,
        recover_position: bool,
    ) -> io::Result<Self> {
        if mode != startup::Mode::Normal {
            return Ok(Self::disabled());
        }
        let mut result = Self::disabled();
        result.base = Some((profile.session_id(), config.revision()));
        let prefs = config.preferences();
        result.state.policy = Policy::from(prefs);
        if prefs.remember_window_size {
            let mut store = DeviceFile::layout(profile)?;
            let original = store.read::<Snapshot>()?.map(Saved::try_from).transpose();
            match original {
                Ok(saved) => result.state.original = saved,
                Err(error) if recover_position && error.kind() == io::ErrorKind::InvalidData => {
                    // Keep the verified preferences, but drop the device file.
                    // No resize, including on quit, may replace the original.
                    result.state.invalid_layout = true;
                    return Ok(result);
                }
                Err(error) => return Err(error),
            }
            result.state.writable = true;
            result.store = Some(store);
        }
        Ok(result)
    }

    pub(crate) fn state(&self) -> LayoutState {
        self.state.clone()
    }

    pub(crate) fn finish(
        mut self,
        profile: Option<&Profile>,
        config: Option<&mut Config<'_>>,
    ) -> io::Result<()> {
        let Some((session, base)) = self.base else {
            return Ok(());
        };
        if profile.is_none_or(|p| p.session_id() != session) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "window profile changed",
            ));
        }
        let config = config.ok_or_else(|| io::Error::other("window configuration closed"))?;
        let changed = *self
            .state
            .changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut edits = Vec::new();
        if let Some(pin) = changed.pin_edit {
            let value = match pin {
                Pin::Always => "always",
                Pin::Never => "never",
                Pin::WhilePlaying => "while_playing",
            };
            edits.push(Change::AlwaysOnTopMode(value.to_owned()));
        }
        edits.extend(changed.frameless_edit.map(Change::FramelessWindow));
        if !edits.is_empty() {
            config.commit(base, &edits)?;
        }
        if config.preferences().remember_window_size
            && let Some(store) = &mut self.store
            && let Some(saved) = changed.pending
            && Some(saved) != self.state.original
        {
            store.commit(&Snapshot::from(saved))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_active_window_publishes_and_shutdown_cannot_steal_ownership() {
        fn transferable<T: Send + 'static>() {}
        transferable::<LayoutState>();
        let root = tempfile::tempdir().unwrap();
        let profile = Profile::open(root.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&profile).unwrap();
        let layout = Layout::open(startup::Mode::Normal, &profile, &config, false).unwrap();
        let mut state = layout.state();
        let a = WindowId::from(1u64);
        let b = WindowId::from(2u64);
        let first = Saved {
            normal: Rect::new(24., 32., 1024., 576.),
            display: None,
            mode: Mode::Windowed,
        };
        let last = Saved {
            normal: Rect::new(-1230., 40., 980., 630.),
            display: Some([1; 16]),
            mode: Mode::Fullscreen,
        };
        state.activate(a);
        state.remember(a, first);
        state.edit_pin(Pin::Always);
        state.edit_frameless(true);
        state.activate(b);
        state.remember(b, last);
        state.freeze();
        state.activate(a);
        state.edit_pin(Pin::Never);
        state.edit_frameless(false);
        state.remember(a, first);
        // A close or delayed resize on the selected window cannot move it either.
        state.remember(b, first);
        config
            .commit(config.revision(), &[Change::SeekStep(10.)])
            .unwrap();
        layout.finish(Some(&profile), Some(&mut config)).unwrap();
        let reopened = Layout::open(startup::Mode::Normal, &profile, &config, false).unwrap();
        assert_eq!(reopened.state().original, Some(last));
        assert_eq!(reopened.state().policy.pin, Pin::Always);
        assert!(reopened.state().policy.frameless);
        assert_eq!(config.preferences().seek_step, 10.);
    }

    #[test]
    fn restricted_mode_cannot_restore_or_write_even_if_given_an_open_normal_profile() {
        let root = tempfile::tempdir().unwrap();
        let profile = Profile::open(root.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&profile).unwrap();
        for mode in [
            startup::Mode::Safe,
            #[cfg(feature = "devtools")]
            startup::Mode::Private,
            #[cfg(feature = "devtools")]
            startup::Mode::Probe,
        ] {
            let layout = Layout::open(mode, &profile, &config, true).unwrap();
            let mut state = layout.state();
            state.edit_pin(Pin::Always);
            assert!(!state.writable);
            assert!(state.original.is_none());
            layout.finish(Some(&profile), Some(&mut config)).unwrap();
            assert_eq!(config.preferences().always_on_top_mode, "never");
        }
    }

    #[test]
    fn later_profile_cannot_publish_an_earlier_windows_preferences() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = Profile::open(a.path(), iris_data::ProfileMode::Normal).unwrap();
        let second = Profile::open(b.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&first).unwrap();
        let layout = Layout::open(startup::Mode::Normal, &first, &config, false).unwrap();
        layout.state().edit_pin(Pin::Always);
        assert_eq!(
            layout
                .finish(Some(&second), Some(&mut config))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(config.preferences().always_on_top_mode, "never");
    }

    #[test]
    fn disabling_restore_at_open_or_shutdown_keeps_the_device_file_untouched() {
        let parent = tempfile::tempdir().unwrap();
        let profile = Profile::open(parent.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&profile).unwrap();
        for enabled in [false, true] {
            let layout = Layout::open(startup::Mode::Normal, &profile, &config, false).unwrap();
            let mut state = layout.state();
            assert_ne!(state.writable, enabled);
            let id = WindowId::from(1u64);
            state.activate(id);
            state.remember(
                id,
                Saved {
                    normal: Rect::new(42., 38., 1080., 624.),
                    display: None,
                    mode: Mode::Maximized,
                },
            );
            config
                .commit(config.revision(), &[Change::RememberWindowSize(enabled)])
                .unwrap();
            layout.finish(Some(&profile), Some(&mut config)).unwrap();
        }
        assert!(
            DeviceFile::layout(&profile)
                .unwrap()
                .read::<Snapshot>()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn invalid_device_layout_is_not_a_write_permit() {
        let mut snapshot = Snapshot {
            normal: [0., 20., 980., 512.],
            display: Some([9; 16]),
            maximized: false,
            fullscreen: true,
        };
        assert_eq!(Snapshot::from(Saved::try_from(snapshot).unwrap()), snapshot);
        for bad in [0., -40., f32::NAN, f32::INFINITY] {
            snapshot.normal[2] = bad;
            assert_eq!(
                Saved::try_from(snapshot).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let parent = tempfile::tempdir().unwrap();
        let profile = Profile::open(parent.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&profile).unwrap();
        let mut store = DeviceFile::layout(&profile).unwrap();
        assert!(store.read::<Snapshot>().unwrap().is_none());
        snapshot.normal[2] = -1.;
        store.commit(&snapshot).unwrap();
        assert!(matches!(
            Layout::open(startup::Mode::Normal, &profile, &config, false),
            Err(e) if e.kind() == io::ErrorKind::InvalidData
        ));
        let layout = Layout::open(startup::Mode::Normal, &profile, &config, true).unwrap();
        let mut state = layout.state();
        assert!(state.invalid_layout && state.original.is_none());
        assert!(!state.writable && layout.store.is_none());
        let id = WindowId::from(1u64);
        state.activate(id);
        state.remember(
            id,
            Saved {
                normal: Rect::new(24., 32., 1024., 576.),
                display: None,
                mode: Mode::Windowed,
            },
        );
        state.edit_pin(Pin::Always);
        layout.finish(Some(&profile), Some(&mut config)).unwrap();
        assert_eq!(config.preferences().always_on_top_mode, "always");
        assert_eq!(
            DeviceFile::layout(&profile)
                .unwrap()
                .read::<Snapshot>()
                .unwrap(),
            Some(snapshot)
        );
    }
}
