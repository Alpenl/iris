//! Keyboard settings for an ordinary profile. A flat exchange file cannot
//! represent per-content resets or a winner chosen between equal claims.
//! Pointer settings stay with the playback device and the receiving window.
use super::{Bindings, Chord, Command, Content, Error, Keymap, Preview, Row, Scheme};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyboard {
    pub scheme: Scheme,
    pub overrides: BTreeMap<String, String>,
    pub extra_bindings: BTreeMap<String, Vec<String>>,
    pub edits: BTreeMap<(Content, Command), ScopedKeys>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedKeys {
    /// None follows the scheme even when the profile-wide row was changed.
    /// Some("") explicitly disables that primary.
    pub primary: Option<String>,
    pub extras: Vec<String>,
    /// Original recorded spellings, never host-specific display labels.
    pub selected: Vec<String>,
}

impl Keymap {
    pub fn keyboard(&self) -> Keyboard {
        let mut edits = BTreeMap::new();
        for (&(content, command), row) in &self.edits {
            let mut keys = BTreeSet::new();
            let selected = self
                .recorded(command, content)
                .into_iter()
                .filter(|raw| {
                    let key = Chord::parse(raw).expect("validated shortcut").on(self.host);
                    self.selected.get(&(content, key.clone())) == Some(&command) && keys.insert(key)
                })
                .collect();
            edits.insert(
                (content, command),
                ScopedKeys {
                    primary: row.primary.clone(),
                    extras: row.extras.clone(),
                    selected,
                },
            );
        }
        Keyboard {
            scheme: self.scheme(),
            overrides: self.source.overrides.clone(),
            extra_bindings: self.source.extra_bindings.clone(),
            edits,
        }
    }

    pub fn restore_keyboard(&self, saved: Keyboard) -> Result<Preview, Error> {
        let source = Bindings {
            scheme: saved.scheme,
            overrides: saved.overrides,
            extra_bindings: saved.extra_bindings,
            gestures: self.source.gestures.clone(),
        };
        source.validate()?;
        let mut next = self.clone();
        next.source = source;
        next.edits.clear();
        next.selected.clear();
        for ((content, command), keys) in saved.edits {
            if !command.applies(content) {
                return Err(Error::Unavailable);
            }
            let row = Row {
                primary: keys.primary,
                extras: keys.extras,
            };
            row.validate(command, saved.scheme)?;
            next.edits.insert((content, command), row);
            let claimed = next.recorded(command, content);
            for raw in keys.selected {
                if command.awaits_extension() || !claimed.contains(&raw) {
                    return Err(Error::Invalid);
                }
                let key = Chord::parse(&raw)?.on(self.host);
                if key.protected(self.host).is_some()
                    || next.selected.insert((content, key), command).is_some()
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(self.preview(next, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::{Edit, Host};
    use Command::*;
    use Content::*;

    #[test]
    fn resetting_the_last_local_key_clears_the_reset_all_action() {
        let mut map = Keymap::default();
        let change = map.edit(TogglePause, Video, Edit::Replace("f12")).unwrap();
        map.confirm(change).unwrap();
        assert!(map.has_edits());
        map.confirm(map.edit(TogglePause, Video, Edit::Reset).unwrap())
            .unwrap();
        assert!(!map.has_edits());
        assert_eq!(map.keyboard(), Keymap::default().keyboard());
    }

    #[test]
    fn restoring_user_chosen_owners_preserves_dispatch_and_never_revives_a_review() {
        for host in [Host::Mac, Host::Other] {
            for scheme in Scheme::ALL {
                let mut map = Keymap::new(host, scheme);
                for (scope, command, edit) in [
                    (Video, VolumeDown, Edit::Replace("f8")),
                    (Video, VolumeUp, Edit::Replace("f8")),
                    (Video, VolumeUp, Edit::Add("secondary-shift-x")),
                    (Audio, VolumeDown, Edit::Disable),
                    (Image, ZoomIn, Edit::Add("f9")),
                    (Video, FrameForward, Edit::Reset),
                ] {
                    map.confirm(map.edit(command, scope, edit).unwrap())
                        .unwrap();
                }
                let saved = map.keyboard();
                let mut receiver = Keymap::new(host, Scheme::Iris);
                let before = receiver.switch(Scheme::Mpv);
                let change = receiver.restore_keyboard(saved.clone()).unwrap();
                receiver.confirm(change).unwrap();
                assert_eq!(receiver.index, map.index);
                assert_eq!(receiver.conflicts, map.conflicts);
                assert_eq!(receiver.keyboard(), saved);
                assert_eq!(receiver.confirm(before), Err(Error::Stale));

                let mut invalid = saved;
                invalid
                    .edits
                    .get_mut(&(Video, VolumeDown))
                    .unwrap()
                    .selected
                    .push("f8".into());
                assert_eq!(
                    receiver.restore_keyboard(invalid).err(),
                    Some(Error::Invalid)
                );
                assert_eq!(receiver.index, map.index);
            }
        }
    }
}
