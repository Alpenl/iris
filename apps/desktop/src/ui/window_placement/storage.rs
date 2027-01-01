//! The profile owns the device file. GPUI only receives an in-memory copy.
use super::geometry::{DisplayKey, Mode, Pin, Rect, Saved, Scale};
use crate::startup;
use gpui::{Global, WindowId};
use iris_data::{
    Profile,
    config::{Config, DeviceFile, Preferences},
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
    /// Where the notes last stood in a window of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notes: Option<Place>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Place {
    normal: [f32; 4],
    display: Option<DisplayKey>,
}

fn frame([x, y, w, h]: [f32; 4]) -> io::Result<Rect> {
    let normal = Rect::new(x, y, w, h);
    if normal.valid() {
        Ok(normal)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid saved window bounds",
        ))
    }
}

impl TryFrom<Place> for Saved {
    type Error = io::Error;
    fn try_from(record: Place) -> io::Result<Self> {
        Ok(Self {
            normal: frame(record.normal)?,
            display: record.display,
            mode: Mode::Windowed,
        })
    }
}

impl From<Saved> for Place {
    fn from(saved: Saved) -> Self {
        let Rect { x, y, w, h } = saved.normal;
        Self {
            normal: [x, y, w, h],
            display: saved.display,
        }
    }
}

impl Snapshot {
    fn windows(self) -> io::Result<(Saved, Option<Saved>)> {
        let notes = self.notes.map(Saved::try_from).transpose()?;
        Ok((Saved::try_from(self)?, notes))
    }

    fn new(player: Saved, notes: Option<Saved>) -> Self {
        Self {
            notes: notes.map(Place::from),
            ..Self::from(player)
        }
    }
}

impl TryFrom<Snapshot> for Saved {
    type Error = io::Error;
    fn try_from(record: Snapshot) -> io::Result<Self> {
        let normal = frame(record.normal)?;
        if record.fullscreen && record.maximized {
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
            notes: None,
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
pub(in crate::ui) struct Policy {
    pub(super) open: Open,
    pub(super) fit: bool,
    pub(super) frameless: bool,
    pub(super) pin: Pin,
    pub(super) hide: Duration,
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
    notes: Option<Saved>,
}

#[derive(Clone, Default)]
pub(crate) struct LayoutState {
    pub(in crate::ui) policy: Policy,
    pub(super) original: Option<Saved>,
    original_notes: Option<Saved>,
    pub(in crate::ui) start_default: bool,
    active: Option<WindowId>,
    changes: Arc<Mutex<Changes>>,
    frozen: bool,
    writable: bool,
    pub(in crate::ui) invalid_layout: bool,
}

impl Global for LayoutState {}

impl LayoutState {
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

    pub(super) fn notes(&self) -> Option<Saved> {
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        changes
            .notes
            .or(self.original_notes.filter(|_| !self.start_default))
    }

    /// Kept for this run even when positions are not stored.
    pub(super) fn remember_notes(&self, value: Saved) {
        if !self.frozen && value.normal.valid() {
            self.changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .notes = Some(value);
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
    session: Option<u64>,
    state: LayoutState,
}

impl<'profile> Layout<'profile> {
    pub(crate) fn damaged(profile: &Profile) -> io::Result<Option<iris_data::config::DamagedFile>> {
        DeviceFile::layout(profile)?.damaged::<Snapshot>(|value| value.windows().is_ok())
    }

    fn disabled() -> Self {
        Self {
            store: None,
            session: None,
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
        result.session = Some(profile.session_id());
        let prefs = config.preferences();
        result.state.policy = Policy::from(prefs);
        result.state.start_default = prefs.start_window == "default";
        if prefs.remember_window_size {
            let mut store = DeviceFile::layout(profile)?;
            let original = store.read::<Snapshot>()?.map(Snapshot::windows).transpose();
            match original {
                Ok(saved) => {
                    let (player, notes) = saved.unzip();
                    result.state.original = player;
                    result.state.original_notes = notes.flatten();
                }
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
        let Some(session) = self.session else {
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
        if config.preferences().remember_window_size
            && let Some(store) = &mut self.store
            && let Some(player) = changed.pending.or(self.state.original)
        {
            let notes = changed.notes.or(self.state.original_notes);
            if (Some(player), notes) != (self.state.original, self.state.original_notes) {
                store.commit(&Snapshot::new(player, notes))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_data::config::Change;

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
        state.activate(b);
        state.remember(b, last);
        state.freeze();
        state.activate(a);
        state.remember(a, first);
        // A close or delayed resize on the selected window cannot move it either.
        state.remember(b, first);
        config
            .commit(config.revision(), &[Change::SeekStep(10.)])
            .unwrap();
        layout.finish(Some(&profile), Some(&mut config)).unwrap();
        let reopened = Layout::open(startup::Mode::Normal, &profile, &config, false).unwrap();
        assert_eq!(reopened.state().original, Some(last));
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
            let state = layout.state();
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
            notes: None,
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
        layout.finish(Some(&profile), Some(&mut config)).unwrap();
        assert_eq!(
            DeviceFile::layout(&profile)
                .unwrap()
                .read::<Snapshot>()
                .unwrap(),
            Some(snapshot)
        );
    }

    #[test]
    fn the_notes_keep_their_place_beside_that_of_the_player() {
        let root = tempfile::tempdir().unwrap();
        let profile = Profile::open(root.path(), iris_data::ProfileMode::Normal).unwrap();
        let mut config = Config::open(&profile).unwrap();
        let at = |x| Saved {
            normal: Rect::new(x, 32., 1024., 576.),
            display: Some([3; 16]),
            mode: Mode::Windowed,
        };
        let id = WindowId::from(1u64);
        let mut run = |player: Option<Saved>, notes: Option<Saved>| {
            let layout = Layout::open(startup::Mode::Normal, &profile, &config, false).unwrap();
            let mut state = layout.state();
            state.activate(id);
            if let Some(saved) = player {
                state.remember(id, saved);
            }
            if let Some(saved) = notes {
                state.remember_notes(saved);
                assert_eq!(state.notes(), notes);
            }
            layout.finish(Some(&profile), Some(&mut config)).unwrap();
            let state = Layout::open(startup::Mode::Normal, &profile, &config, false)
                .unwrap()
                .state();
            (state.original, state.notes())
        };
        assert_eq!(run(Some(at(10.)), None), (Some(at(10.)), None));
        assert_eq!(run(None, Some(at(20.))), (Some(at(10.)), Some(at(20.))));
        assert_eq!(run(Some(at(30.)), None), (Some(at(30.)), Some(at(20.))));
    }
}
