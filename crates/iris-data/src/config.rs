//! Preference edits are applied to the current document. Only explicitly
//! changed values are replaced. Device state never enters a preference backup.
mod recovery;
pub use recovery::DamagedFile;
mod selected;
pub use selected::{PreferenceBackup, PreferenceCopy};

use crate::{Profile, profile::next_session};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    any::TypeId,
    collections::BTreeMap,
    io::{self, ErrorKind},
};
use toml_edit::{ImDocument, Value};

const LIMIT: usize = 1024 * 1024;
const SETTINGS: &str = "settings.toml";
const BACKUP: &str = "preferences.backup.json";
const LAYOUT: &str = "window-layout.json";

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}

fn conflict() -> io::Error {
    ErrorKind::AlreadyExists.into()
}

struct Slot<'a> {
    profile: &'a Profile,
    name: &'static str,
    baseline: Option<(Vec<u8>, FileStamp)>,
}

impl<'a> Slot<'a> {
    fn open(profile: &'a Profile, name: &'static str) -> io::Result<Self> {
        Self::open_bounded(profile, name, LIMIT)
    }

    fn open_bounded(profile: &'a Profile, name: &'static str, limit: usize) -> io::Result<Self> {
        let path = profile.checked_file(name)?;
        let baseline = fs_util::read_stamped_file_bounded(&path, limit)?;
        let slot = Self {
            profile,
            name,
            baseline,
        };
        slot.verify()?;
        Ok(slot)
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.baseline.as_ref().map(|(bytes, _)| bytes.as_slice())
    }

    fn verify(&self) -> io::Result<()> {
        let path = self.profile.checked_file(self.name)?;
        match (&self.baseline, fs_util::open_stamped_file(&path)?) {
            (None, None) => Ok(()),
            (Some((bytes, stamp)), Some((file, actual))) if *stamp == actual => {
                if !fs_util::file_matches_bytes(file, bytes)? {
                    return Err(conflict());
                }
                FileStamp::verify(&path, Some(stamp))
            }
            _ => Err(conflict()),
        }
    }

    fn publish(
        &mut self,
        bytes: Vec<u8>,
        mut verify_source: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        if bytes.is_empty() || bytes.len() > LIMIT {
            return Err(invalid());
        }
        let _guard = self.profile.publish_guard()?;
        let path = self.profile.checked_file(self.name)?;
        let mut preflight = || {
            verify_source()?;
            self.verify()
        };
        preflight()?;
        let stamp = if self.baseline.is_none() {
            // An import only enters this branch. The final move itself must
            // refuse an intervening creation, even after the last preflight.
            let mut pending =
                fs_util::new_file::NewFile::selected(&path)?.stage(bytes.len() as u64, None)?;
            pending.append(&bytes)?;
            let mut blocked = None;
            pending
                .publish(|| {
                    blocked = preflight().err();
                    blocked.is_none()
                })
                .map_err(|err| blocked.unwrap_or(err))?;
            FileStamp::read(&path)?.ok_or_else(conflict)?
        } else {
            let file = fs_util::atomic_write_private_checked(&path, &bytes, preflight)?;
            FileStamp::published(&path, file)?
        };
        let published = Self {
            profile: self.profile,
            name: self.name,
            baseline: Some((bytes, stamp)),
        };
        published.verify()?;
        *self = published;
        Ok(())
    }
}

/// This device preference must not create settings.toml and block the first
/// legacy import. Like startup metadata it is absent from portable backups.
/// The updater owns the spelling and interpretation of the single value.
pub struct UpdatePolicyFile<'a>(Slot<'a>);

impl<'a> UpdatePolicyFile<'a> {
    const LIMIT: usize = 32;

    pub fn open(profile: &'a Profile) -> io::Result<Self> {
        Slot::open_bounded(profile, "update-policy", Self::LIMIT).map(Self)
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.0.bytes()
    }

    /// Consume the reviewed snapshot. Publication rechecks the identity,
    /// lock, file revision and original bytes, even on the first save.
    pub fn publish(mut self, value: &str) -> io::Result<()> {
        if value.len() > Self::LIMIT {
            return Err(invalid());
        }
        self.0.publish(value.as_bytes().to_vec(), || Ok(()))
    }
}

/// Local startup metadata is bound to a single live profile lease. Move the
/// original revision with the opening attempt, never with settings or exports.
pub struct StartupFile {
    session: u64,
    baseline: Option<(Vec<u8>, FileStamp)>,
}

impl StartupFile {
    const NAME: &str = "startup-attempts";

    pub fn open(profile: &Profile) -> io::Result<Self> {
        let file = Slot::open_bounded(profile, Self::NAME, 32)?;
        Ok(Self {
            session: profile.session_id(),
            baseline: file.baseline,
        })
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.baseline.as_ref().map(|(bytes, _)| bytes.as_slice())
    }

    pub fn publish(&mut self, profile: &Profile, bytes: &[u8]) -> io::Result<()> {
        if self.session != profile.session_id() || bytes.len() > 32 {
            return Err(invalid());
        }
        let mut file = Slot {
            profile,
            name: Self::NAME,
            baseline: self.baseline.take(),
        };
        let result = file.publish(bytes.to_vec(), || Ok(()));
        self.baseline = file.baseline;
        result
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    /// Seconds per small seek.
    pub seek_step: f64,
    pub resume_playback: bool,
    pub simultaneous_playback: bool,
    pub remember_window_size: bool,
    pub always_on_top_mode: String,
    pub open_window_size: String,
    pub fit_window_to_video: bool,
    pub frameless_window: bool,
    pub fullscreen_hide_ms: u16,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            seek_step: 5.,
            resume_playback: true,
            simultaneous_playback: true,
            remember_window_size: true,
            always_on_top_mode: "never".into(),
            open_window_size: "default".into(),
            fit_window_to_video: false,
            frameless_window: false,
            fullscreen_hide_ms: 2000,
        }
    }
}

impl Preferences {
    fn changes(&self) -> [Change; 9] {
        [
            Change::SeekStep(self.seek_step),
            Change::ResumePlayback(self.resume_playback),
            Change::SimultaneousPlayback(self.simultaneous_playback),
            Change::RememberWindowSize(self.remember_window_size),
            Change::AlwaysOnTopMode(self.always_on_top_mode.clone()),
            Change::OpenWindowSize(self.open_window_size.clone()),
            Change::FitWindowToVideo(self.fit_window_to_video),
            Change::FramelessWindow(self.frameless_window),
            Change::FullscreenHideMs(self.fullscreen_hide_ms),
        ]
    }

    fn validate(&self) -> io::Result<()> {
        if !(1.0..=60.0).contains(&self.seek_step)
            || !matches!(
                self.always_on_top_mode.as_str(),
                "never" | "always" | "while_playing"
            )
            || !matches!(
                self.open_window_size.as_str(),
                "default" | "50%" | "100%" | "150%" | "200%" | "fullscreen"
            )
            || !(1000..=10000).contains(&self.fullscreen_hide_ms)
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn parse(text: &str) -> io::Result<Self> {
        let document = ImDocument::parse(text).map_err(|_| invalid())?;
        let mut prefs = Self::default();
        for (key, item) in document.as_table() {
            match key {
                "seek_step" => {
                    prefs.seek_step = item
                        .as_float()
                        .or_else(|| item.as_integer().map(|n| n as f64))
                        .ok_or_else(invalid)?;
                }
                "resume_playback" => prefs.resume_playback = item.as_bool().ok_or_else(invalid)?,
                "simultaneous_playback" => {
                    prefs.simultaneous_playback = item.as_bool().ok_or_else(invalid)?
                }
                "remember_window_size" => {
                    prefs.remember_window_size = item.as_bool().ok_or_else(invalid)?
                }
                "always_on_top_mode" => {
                    prefs.always_on_top_mode = item.as_str().ok_or_else(invalid)?.into()
                }
                "open_window_size" => {
                    prefs.open_window_size = item.as_str().ok_or_else(invalid)?.into()
                }
                "fit_window_to_video" => {
                    prefs.fit_window_to_video = item.as_bool().ok_or_else(invalid)?
                }
                "frameless_window" => {
                    prefs.frameless_window = item.as_bool().ok_or_else(invalid)?
                }
                "fullscreen_hide_ms" => {
                    prefs.fullscreen_hide_ms = item
                        .as_integer()
                        .and_then(|n| n.try_into().ok())
                        .ok_or_else(invalid)?
                }
                _ => {}
            }
        }
        prefs.validate()?;
        Ok(prefs)
    }
}

#[derive(Clone, Debug)]
pub enum Change {
    SeekStep(f64),
    ResumePlayback(bool),
    SimultaneousPlayback(bool),
    RememberWindowSize(bool),
    AlwaysOnTopMode(String),
    OpenWindowSize(String),
    FitWindowToVideo(bool),
    FramelessWindow(bool),
    FullscreenHideMs(u16),
}

impl Change {
    fn field(&self) -> (&'static str, Value) {
        match self {
            Self::SeekStep(n) => ("seek_step", Value::from(*n)),
            Self::ResumePlayback(b) => ("resume_playback", Value::from(*b)),
            Self::SimultaneousPlayback(b) => ("simultaneous_playback", Value::from(*b)),
            Self::RememberWindowSize(b) => ("remember_window_size", Value::from(*b)),
            Self::AlwaysOnTopMode(s) => ("always_on_top_mode", Value::from(s.as_str())),
            Self::OpenWindowSize(s) => ("open_window_size", Value::from(s.as_str())),
            Self::FitWindowToVideo(b) => ("fit_window_to_video", Value::from(*b)),
            Self::FramelessWindow(b) => ("frameless_window", Value::from(*b)),
            Self::FullscreenHideMs(n) => ("fullscreen_hide_ms", Value::from(i64::from(*n))),
        }
    }
}

/// A revision belongs to this particular opening, including after A → B → A.
/// It cannot be reconstructed from a path or the persisted profile identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision {
    opening: u64,
    sequence: u64,
}

struct Edit {
    bytes: Vec<u8>,
    preferences: Preferences,
    fields: BTreeMap<&'static str, Value>,
}

pub struct Config<'a> {
    file: Slot<'a>,
    preferences: Preferences,
    revision: Revision,
    changed: BTreeMap<&'static str, u64>,
}

impl<'a> Config<'a> {
    pub fn open(profile: &'a Profile) -> io::Result<Self> {
        let file = Slot::open(profile, SETTINGS)?;
        let preferences = match file.bytes() {
            None => Preferences::default(),
            Some([]) => return Err(invalid()),
            Some(bytes) => Preferences::parse(std::str::from_utf8(bytes).map_err(|_| invalid())?)?,
        };
        Ok(Self {
            file,
            preferences,
            revision: Revision {
                opening: next_session()?,
                sequence: 0,
            },
            changed: BTreeMap::new(),
        })
    }

    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Rebase an older window's edits only if every targeted field is untouched.
    pub fn commit(&mut self, base: Revision, changes: &[Change]) -> io::Result<Revision> {
        self.apply(base, changes, || Ok(()))
    }

    pub(crate) fn stamp(&self) -> Option<FileStamp> {
        self.file.baseline.as_ref().map(|(_, stamp)| *stamp)
    }

    pub(crate) fn preview_bytes(&self, changes: &[Change]) -> io::Result<usize> {
        Ok(self.prepare(self.revision, changes)?.bytes.len())
    }

    fn prepare(&self, base: Revision, changes: &[Change]) -> io::Result<Edit> {
        if base.opening != self.revision.opening || base.sequence > self.revision.sequence {
            return Err(conflict());
        }
        if changes.is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut fields = BTreeMap::new();
        for change in changes {
            let (key, value) = change.field();
            if self
                .changed
                .get(key)
                .is_some_and(|revision| *revision > base.sequence)
            {
                return Err(conflict());
            }
            if fields.insert(key, value).is_some() {
                return Err(ErrorKind::InvalidInput.into());
            }
        }
        let raw =
            std::str::from_utf8(self.file.bytes().unwrap_or_default()).map_err(|_| invalid())?;
        let bytes = edit(raw, &fields)?;
        let preferences = Preferences::parse(&bytes)?;
        Ok(Edit {
            bytes: bytes.into_bytes(),
            preferences,
            fields,
        })
    }

    pub(crate) fn apply(
        &mut self,
        base: Revision,
        changes: &[Change],
        verify_source: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Revision> {
        let edit = self.prepare(base, changes)?;
        let sequence = self.revision.sequence.checked_add(1).ok_or_else(conflict)?;
        self.file.publish(edit.bytes, verify_source)?;
        self.preferences = edit.preferences;
        self.revision.sequence = sequence;
        for &key in edit.fields.keys() {
            self.changed.insert(key, sequence);
        }
        Ok(self.revision)
    }

    /// Explicit local backup of known, portable preferences only. Existing
    /// invalid backups are left for recovery, never silently replaced.
    pub fn backup(&self) -> io::Result<()> {
        let mut target = Slot::open(self.file.profile, BACKUP)?;
        if target.bytes().is_some() {
            checked_backup(&target)?;
        }
        target.publish(self.backup_bytes()?, || self.file.verify())
    }

    fn backup_bytes(&self) -> io::Result<Vec<u8>> {
        let payload = PortablePreferences {
            version: 1,
            profile: self.file.profile.id(),
            preferences: self.preferences.clone(),
        };
        let record = Backup {
            digest: payload.digest()?,
            payload,
        };
        let bytes = bounded_json::encode(&record, LIMIT).map_err(|_| invalid())?;
        let decoded = decode_backup(&bytes, self.file.profile.id())?;
        if decoded != self.preferences {
            return Err(invalid());
        }
        Ok(bytes)
    }

    pub fn preview_restore(&self) -> io::Result<Restore<'a>> {
        self.file.verify()?;
        let source = Slot::open(self.file.profile, BACKUP)?;
        let preferences = checked_backup(&source)?;
        Ok(Restore {
            source,
            base: self.revision,
            preferences,
        })
    }

    /// Restore only the exact preview against its unchanged destination. This
    /// creates a new revision for every field, invalidating old window edits.
    pub fn restore(&mut self, preview: Restore<'a>) -> io::Result<Revision> {
        if preview.base != self.revision {
            return Err(conflict());
        }
        self.apply(preview.base, &preview.preferences.changes(), || {
            preview.source.verify()
        })
    }
}

/// Splice only value spans, without serializing unknown tables, comments or
/// numeric spellings. Root keys must precede a possible first table header.
fn edit(raw: &str, fields: &BTreeMap<&str, Value>) -> io::Result<String> {
    let document = ImDocument::parse(raw).map_err(|_| invalid())?;
    let mut replacements = Vec::new();
    let mut prefix = String::new();
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    for (key, value) in fields {
        if let Some(item) = document.as_table().get(key) {
            let span = item.as_value().and_then(Value::span).ok_or_else(invalid)?;
            if raw.get(span.clone()).is_none() {
                return Err(invalid());
            }
            replacements.push((span, value.to_string()));
        } else {
            prefix.push_str(&format!("{key} = {value}{newline}"));
        }
    }
    replacements.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    let mut output = raw.to_owned();
    for (span, value) in replacements {
        output.replace_range(span, &value);
    }
    output.insert_str(0, &prefix);
    if output.len() > LIMIT {
        return Err(invalid());
    }
    Ok(output)
}

#[derive(Serialize, Deserialize)]
struct PortablePreferences {
    version: u8,
    profile: u64,
    preferences: Preferences,
}

impl PortablePreferences {
    fn digest(&self) -> io::Result<[u8; 32]> {
        let bytes = bounded_json::encode(self, LIMIT).map_err(|_| invalid())?;
        let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
        digest.as_ref().try_into().map_err(|_| invalid())
    }
}

#[derive(Serialize, Deserialize)]
struct Backup {
    payload: PortablePreferences,
    digest: [u8; 32],
}

fn decode_backup(bytes: &[u8], profile_id: u64) -> io::Result<Preferences> {
    let backup: Backup = bounded_json::decode_exact(bytes, LIMIT).map_err(|_| invalid())?;
    if backup.payload.version != 1
        || backup.payload.profile != profile_id
        || backup.payload.digest()? != backup.digest
    {
        return Err(invalid());
    }
    backup.payload.preferences.validate()?;
    Ok(backup.payload.preferences)
}

fn checked_backup(file: &Slot<'_>) -> io::Result<Preferences> {
    decode_backup(file.bytes().ok_or(ErrorKind::NotFound)?, file.profile.id())
}

pub struct Restore<'a> {
    source: Slot<'a>,
    base: Revision,
    preferences: Preferences,
}

impl Restore<'_> {
    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }
}

/// One device-local checkpoint. A failing or lossy decode blocks the next
/// publication, even if the caller still has a default layout in memory.
pub struct DeviceFile<'a> {
    file: Slot<'a>,
    loaded: Option<TypeId>,
}

impl<'a> DeviceFile<'a> {
    pub fn layout(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, LAYOUT)
    }

    pub fn controls(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, "playback-controls.json")
    }

    fn open(profile: &'a Profile, name: &'static str) -> io::Result<Self> {
        Ok(Self {
            file: Slot::open(profile, name)?,
            loaded: None,
        })
    }

    pub fn read<T: DeserializeOwned + Serialize + 'static>(&mut self) -> io::Result<Option<T>> {
        self.loaded = None;
        self.file.verify()?;
        let value = self
            .file
            .bytes()
            .map(|bytes| bounded_json::decode_exact(bytes, LIMIT).map_err(|_| invalid()))
            .transpose()?;
        self.loaded = Some(TypeId::of::<T>());
        Ok(value)
    }

    pub fn commit<T: DeserializeOwned + Serialize + 'static>(
        &mut self,
        value: &T,
    ) -> io::Result<()> {
        if self.loaded != Some(TypeId::of::<T>()) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let bytes = bounded_json::encode(value, LIMIT).map_err(|_| invalid())?;
        let _: T = bounded_json::decode_exact(&bytes, LIMIT).map_err(|_| invalid())?;
        self.file.publish(bytes, || Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileMode;
    use std::fs;

    #[test]
    fn staged_settings_verify_the_source_again_before_publishing() {
        let temp = tempfile::tempdir().unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut file = Slot::open(&profile, SETTINGS).unwrap();
        let root = profile.root().unwrap();
        let before = root.read_dir().unwrap().count();
        let mut checks = 0;
        let result = file.publish(b"seek_step = 5\n".to_vec(), || {
            checks += 1;
            if checks == 1 { Ok(()) } else { Err(conflict()) }
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(checks, 2);
        assert!(file.bytes().is_none());
        assert!(!root.join(SETTINGS).exists());
        assert_eq!(before, root.read_dir().unwrap().count());

        let path = root.join(SETTINGS);
        let mut checks = 0;
        let result = file.publish(b"seek_step = 5\n".to_vec(), || {
            checks += 1;
            if checks == 2 {
                fs::write(&path, b"seek_step = 8\n")?;
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), b"seek_step = 8\n");
        assert_eq!(before + 1, root.read_dir().unwrap().count());
    }
}
