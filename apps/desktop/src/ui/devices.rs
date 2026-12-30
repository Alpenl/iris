//! Device-local choices for later ordinary windows. Native IDs, display
//! labels and per-load menu tokens never leave the media backend for storage.
use super::shortcuts::{GestureRows, gesture_rows, recorded_gestures};
use crate::{profile::ProfileClient, startup::Mode};
use iris_app::{
    audio_output::{Channels, Downmix, MixLevel, OutputPolicy, Passthrough},
    shortcuts::{Bindings, GestureChange, Keymap},
};
use iris_data::{
    Profile,
    config::{DamagedFile, DeviceFile},
};
use iris_media::AudioRoute;
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{Arc, Mutex},
};

#[derive(Serialize, Deserialize)]
#[serde(remote = "Channels", rename_all = "snake_case")]
enum Layout {
    AutoSafe,
    Mono,
    Stereo,
    Surround51,
    Surround71,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Passthrough", rename_all = "snake_case")]
enum Pass {
    Off,
    Ac3Dts,
    All,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    gestures: GestureRows,
    device: Option<[u8; 32]>,
    #[serde(with = "Layout")]
    channels: Channels,
    #[serde(with = "Pass")]
    passthrough: Passthrough,
    normalize: bool,
    center_tenths: i8,
    surround_tenths: i8,
    lfe: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Choices {
    bindings: Bindings,
    route: AudioRoute,
}

impl Saved {
    fn checked(self) -> io::Result<Choices> {
        let level = |n: i8| {
            if !(-120..=120).contains(&n) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok::<_, io::Error>(MixLevel::new(f64::from(n) / 10.))
        };
        Ok(Choices {
            bindings: recorded_gestures(self.gestures).map_err(|_| io::ErrorKind::InvalidData)?,
            route: AudioRoute {
                device: self.device,
                policy: OutputPolicy {
                    channels: self.channels,
                    passthrough: self.passthrough,
                    downmix: Downmix {
                        normalize: self.normalize,
                        center: level(self.center_tenths)?,
                        surround: level(self.surround_tenths)?,
                        lfe: self.lfe,
                    },
                },
            }
            .for_next_load(),
        })
    }

    fn encode(choices: &Choices) -> Self {
        let policy = choices.route.policy;
        Self {
            gestures: gesture_rows(&choices.bindings),
            device: choices.route.device,
            channels: policy.channels,
            passthrough: policy.passthrough,
            normalize: policy.downmix.normalize,
            center_tenths: policy.downmix.center.tenths(),
            surround_tenths: policy.downmix.surround.tenths(),
            lfe: policy.downmix.lfe,
        }
    }
}

#[derive(Clone)]
pub(super) struct Controls {
    owner: (u64, u64),
    current: Arc<Mutex<Choices>>,
}
impl gpui::Global for Controls {}

impl Controls {
    pub(super) fn damaged(profile: &Profile) -> io::Result<Option<DamagedFile>> {
        DeviceFile::controls(profile)?.damaged::<Saved>(|value| value.checked().is_ok())
    }

    pub(super) fn open(profile: &Profile) -> io::Result<(Self, crate::profile::Finish<'_>)> {
        let mut file = DeviceFile::controls(profile)?;
        let initial = file
            .read::<Saved>()?
            .map(Saved::checked)
            .transpose()?
            .unwrap_or_default();
        let current = Arc::new(Mutex::new(initial.clone()));
        let controls = Self {
            owner: (profile.id(), profile.session_id()),
            current: current.clone(),
        };
        Ok((
            controls,
            Box::new(move |_| {
                let latest = current.lock().map_err(|_| io::ErrorKind::InvalidData)?;
                if *latest != initial {
                    file.commit(&Saved::encode(&latest))?;
                }
                Ok(())
            }),
        ))
    }

    pub(super) fn for_window(
        mode: Mode,
        profile: Option<&ProfileClient>,
        cx: &gpui::App,
    ) -> Option<Self> {
        let profile = profile?;
        let controls = cx.try_global::<Self>()?;
        (mode == Mode::Normal && controls.owner == (profile.profile_id(), profile.session_id()))
            .then(|| controls.clone())
    }

    pub(super) fn restore(&self) -> Option<(Keymap, AudioRoute)> {
        let settings = self.current.lock().ok()?;
        let mut keymap = Keymap::default();
        keymap
            .confirm(keymap.import(settings.bindings.clone()).ok()?)
            .ok()?;
        Some((keymap, settings.route))
    }

    /// Merge only reviewed slots. An older sibling window cannot undo a
    /// change it neither saw nor confirmed.
    pub(super) fn gestures(&self, changes: &[GestureChange]) -> bool {
        let Ok(mut state) = self.current.lock() else {
            return false;
        };
        let rows = &mut state.bindings.gestures;
        if changes.iter().any(|change| {
            let now = rows.get(&(change.content, change.gesture)).copied();
            now != change.before && now != change.after
        }) {
            return false;
        }
        for change in changes {
            let key = (change.content, change.gesture);
            match change.after {
                Some(action) => {
                    rows.insert(key, action);
                }
                None => {
                    rows.remove(&key);
                }
            }
        }
        true
    }

    pub(super) fn output(&self, route: AudioRoute) {
        if let Ok(mut state) = self.current.lock() {
            state.route = route.for_next_load();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::{Content::Video, Gesture::*, GestureAction::*};
    use iris_data::ProfileMode;
    use std::fs;
    #[test]
    fn confirmed_gestures_and_route_survive_restart_without_changing_an_open_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let route = AudioRoute {
            device: Some([9; 32]),
            policy: OutputPolicy {
                channels: Channels::Surround51,
                passthrough: Passthrough::Ac3Dts,
                downmix: Downmix {
                    normalize: true,
                    center: MixLevel::new(2.5),
                    surround: MixLevel::new(-1.5),
                    lfe: true,
                },
            },
        };
        {
            let profile = open();
            let (controls, finish) = Controls::open(&profile).unwrap();
            let (map, _) = controls.restore().unwrap();
            let change = map.edit_gesture(Video, DoubleClick, Some(Mute)).unwrap();
            let disabled = map.edit_gesture(Video, Middle, None).unwrap();
            assert!(controls.gestures(change.gesture_changes()));
            assert!(controls.gestures(disabled.gesture_changes()));
            let stale = map.edit_gesture(Video, DoubleClick, None).unwrap();
            assert!(!controls.gestures(stale.gesture_changes()));
            assert_eq!(map.gesture(Video, DoubleClick), Some(Fullscreen));
            controls.output(route);
            finish(None).unwrap();
        }
        let profile = open();
        let (controls, finish) = Controls::open(&profile).unwrap();
        let (map, saved) = controls.restore().unwrap();
        assert!(saved == route);
        assert_eq!(map.gesture(Video, Click), Some(Pause));
        assert_eq!(map.gesture(Video, DoubleClick), Some(Mute));
        assert_eq!(map.gesture(Video, Middle), None);
        let path = profile.root().unwrap().join("playback-controls.json");
        fs::write(&path, b"{").unwrap();
        controls.output(AudioRoute::default());
        assert!(finish(None).is_err());
        assert!(Controls::open(&profile).is_err());
        let damaged = Controls::damaged(&profile).unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{");
        assert_eq!(fs::read(damaged.preserve(&profile).unwrap()).unwrap(), b"{");
    }

    #[test]
    fn automatic_output_never_persists_or_restores_bitstream_passthrough() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let auto_passthrough = AudioRoute {
            device: None,
            policy: OutputPolicy {
                channels: Channels::Surround51,
                passthrough: Passthrough::All,
                downmix: Downmix {
                    normalize: true,
                    center: MixLevel::new(1.5),
                    surround: MixLevel::new(-1.0),
                    lfe: true,
                },
            },
        };
        {
            let profile = open();
            let (controls, finish) = Controls::open(&profile).unwrap();
            controls.output(auto_passthrough);
            let (_, restored) = controls.restore().unwrap();
            assert_eq!(restored.device, None);
            assert_eq!(restored.policy.channels, Channels::Surround51);
            assert_eq!(restored.policy.passthrough, Passthrough::Off);
            finish(None).unwrap();
        }
        // Even if an on-disk file manually specifies passthrough on automatic
        // output, reopening strips passthrough while preserving other fields.
        let profile = open();
        let path = profile.root().unwrap().join("playback-controls.json");
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"passthrough\":\"off\""));
        let tampered = raw.replace("\"passthrough\":\"off\"", "\"passthrough\":\"all\"");
        fs::write(&path, tampered).unwrap();
        let (controls, finish) = Controls::open(&profile).unwrap();
        let (_, restored) = controls.restore().unwrap();
        assert_eq!(restored.device, None);
        assert_eq!(restored.policy.channels, Channels::Surround51);
        assert_eq!(restored.policy.passthrough, Passthrough::Off);
        finish(None).unwrap();
    }
}
