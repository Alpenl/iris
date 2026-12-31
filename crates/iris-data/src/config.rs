//! Preference edits are applied to the current document. Only explicitly
//! changed values are replaced. Device state never enters a preference backup.
mod recovery;
pub use recovery::DamagedFile;
mod selected;
pub(crate) use selected::external;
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
const KEYMAP: &str = "keymap.json";
const PRESETS: &str = "presets.json";
pub const KEYMAP_MAX_BYTES: usize = 64 * 1024;
pub const PRESETS_MAX_BYTES: usize = 64 * 1024;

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

/// The three spellings a preference can take in the settings file.
trait Stored: Sized {
    fn read(item: &toml_edit::Item) -> Option<Self>;
    fn write(&self) -> Value;
}

impl Stored for bool {
    fn read(item: &toml_edit::Item) -> Option<Self> {
        item.as_bool()
    }
    fn write(&self) -> Value {
        Value::from(*self)
    }
}

impl Stored for f64 {
    fn read(item: &toml_edit::Item) -> Option<Self> {
        item.as_float()
            .or_else(|| item.as_integer().map(|n| n as f64))
    }
    fn write(&self) -> Value {
        Value::from(*self)
    }
}

impl Stored for u16 {
    fn read(item: &toml_edit::Item) -> Option<Self> {
        item.as_integer()?.try_into().ok()
    }
    fn write(&self) -> Value {
        Value::from(i64::from(*self))
    }
}

impl Stored for String {
    fn read(item: &toml_edit::Item) -> Option<Self> {
        item.as_str().map(Into::into)
    }
    fn write(&self) -> Value {
        Value::from(self.as_str())
    }
}

/// One row per preference: its key, its edit, its type and its default. A
/// missing row cannot be saved, restored or read back.
macro_rules! preferences {
    ($($(#[$doc:meta])* $field:ident, $change:ident: $kind:ty = $default:expr;)*) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        pub struct Preferences {
            $($(#[$doc])* pub $field: $kind,)*
        }

        impl Default for Preferences {
            fn default() -> Self {
                Self { $($field: $default.into(),)* }
            }
        }

        #[derive(Clone, Debug, PartialEq)]
        pub enum Change {
            $($change($kind),)*
        }

        impl Change {
            fn field(&self) -> (&'static str, Value) {
                match self {
                    $(Self::$change(value) => (stringify!($field), value.write()),)*
                }
            }

            /// The same preference as it stands in `source`.
            pub fn from_preferences(&self, source: &Preferences) -> Self {
                match self {
                    $(Self::$change(_) => Self::$change(source.$field.clone()),)*
                }
            }
        }

        impl Preferences {
            fn changes(&self) -> Vec<Change> {
                vec![$(Change::$change(self.$field.clone()),)*]
            }

            fn read(&mut self, key: &str, item: &toml_edit::Item) -> io::Result<()> {
                match key {
                    $(stringify!($field) => {
                        self.$field = Stored::read(item).ok_or_else(invalid)?;
                    })*
                    _ => {}
                }
                Ok(())
            }
        }
    };
}

preferences! {
    /// Seconds per small seek.
    seek_step, SeekStep: f64 = 5.;
    resume_playback, ResumePlayback: bool = true;
    simultaneous_playback, SimultaneousPlayback: bool = true;
    remember_window_size, RememberWindowSize: bool = true;
    always_on_top_mode, AlwaysOnTopMode: String = "never";
    open_window_size, OpenWindowSize: String = "default";
    fit_window_to_video, FitWindowToVideo: bool = false;
    frameless_window, FramelessWindow: bool = false;
    fullscreen_hide_ms, FullscreenHideMs: u16 = 2000u16;
    theme, Theme: String = "graphite";
    ui_size, UiSize: String = "standard";
    language, Language: String = "zh";
    ui_font, UiFont: String = "iris";
    mono_font, MonoFont: String = "iris";
    /// An energy curve needs data. Without it the bar looks standard.
    timeline_style, TimelineStyle: String = "energy";
    timeline_visibility, TimelineVisibility: String = "always";
    dock_style, DockStyle: String = "docked";
    sidebar_side, SidebarSide: String = "right";
    sidebar_edge_reveal, SidebarEdgeReveal: bool = false;
    end_behavior, EndBehavior: String = "pause";
    /// Percent while the right arrow is held. Zero leaves the key alone.
    hold_speed, HoldSpeed: u16 = 200u16;
    /// Percentage points per press.
    speed_step, SpeedStep: u16 = 10u16;
    single_window, SingleWindow: bool = false;
    hardware_decoding, HardwareDecoding: bool = true;
    screenshot_format, ScreenshotFormat: String = "png";
    screenshot_subtitles, ScreenshotSubtitles: bool = true;
    start_window, StartWindow: String = "inherit";
    music_mode_fit, MusicModeFit: bool = false;
    fine_tools, FineTools: bool = false;
    osd_position, OsdPosition: String = "top_center";
    fullscreen_clock, FullscreenClock: String = "off";
    screenshot_dir, ScreenshotDir: String = "";
    screenshot_clipboard, ScreenshotClipboard: bool = false;
    photo_default_view, PhotoDefaultView: String = "fit";
    photo_dblclick, PhotoDblclick: String = "actual";
    photo_filmstrip, PhotoFilmstrip: bool = true;
    sub_lang, SubLang: String = "auto";
    sub_font, SubFont: String = "";
    sub_border, SubBorder: f64 = 3.0;
    sub_shadow, SubShadow: f64 = 0.0;
    sub_bg_opacity, SubBgOpacity: u16 = 0u16;
    ass_override, AssOverride: String = "scale";
    audio_pitch, AudioPitch: bool = true;
    audio_passthrough, AudioPassthrough: String = "off";
    audio_gain, AudioGain: f64 = 0.0;
    downmix_normalize, DownmixNormalize: bool = false;
    downmix_lfe, DownmixLfe: bool = false;
    downmix_center, DownmixCenter: f64 = 0.0;
    downmix_surround, DownmixSurround: f64 = 0.0;
    /// Vertical position of the secondary subtitle slot (0..=150, mpv `secondary-sub-pos`).
    secondary_sub_pos, SecondarySubPos: u16 = 0u16;
}

fn valid_font_name(name: &str, allow_empty: bool) -> bool {
    if name.is_empty() {
        return allow_empty;
    }
    name.chars().count() <= 80
        && name.trim() == name
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        && !name.to_ascii_lowercase().starts_with("irf-")
}

fn valid_screenshot_dir(dir: &str) -> bool {
    if dir.is_empty() {
        return true;
    }
    dir.len() <= 1024
        && dir.trim_end() == dir
        && !dir
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        && std::path::Path::new(dir).is_absolute()
}

impl Preferences {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let choices: [(&str, &[&str]); 19] = [
            (
                &self.always_on_top_mode,
                &["never", "always", "while_playing"],
            ),
            (
                &self.open_window_size,
                &["default", "50%", "100%", "150%", "200%", "fullscreen"],
            ),
            (
                &self.theme,
                &["graphite", "oled", "studio", "glacier", "daylight", "paper"],
            ),
            (&self.ui_size, &["small", "standard", "large", "xlarge"]),
            (&self.language, &["system", "zh", "en"]),
            (&self.timeline_style, &["standard", "energy"]),
            (&self.timeline_visibility, &["hover", "always", "hidden"]),
            (&self.dock_style, &["docked", "floating"]),
            (&self.sidebar_side, &["left", "right"]),
            (
                &self.end_behavior,
                &["pause", "next", "repeat_all", "loop", "shuffle"],
            ),
            (&self.screenshot_format, &["png", "jpeg", "webp"]),
            (&self.start_window, &["inherit", "default"]),
            (
                &self.osd_position,
                &["top_center", "top_left", "top_right", "bottom_center"],
            ),
            (&self.fullscreen_clock, &["off", "hm", "hms"]),
            (&self.photo_default_view, &["fit", "actual"]),
            (&self.photo_dblclick, &["actual", "follow"]),
            (&self.sub_lang, &["auto", "zh-Hans", "zh-Hant", "en"]),
            (&self.ass_override, &["no", "scale", "force", "strip"]),
            (&self.audio_passthrough, &["off", "ac3_dts", "all"]),
        ];
        if choices.iter().any(|(value, all)| !all.contains(value))
            || !valid_font_name(&self.ui_font, false)
            || !valid_font_name(&self.mono_font, false)
            || !valid_font_name(&self.sub_font, true)
            || !valid_screenshot_dir(&self.screenshot_dir)
            || !(1.0..=60.0).contains(&self.seek_step)
            || !(1000..=10000).contains(&self.fullscreen_hide_ms)
            || ![0, 200, 250, 300].contains(&self.hold_speed)
            || ![1, 5, 10, 25].contains(&self.speed_step)
            || !(0.0..=10.0).contains(&self.sub_border)
            || !(0.0..=10.0).contains(&self.sub_shadow)
            || self.sub_bg_opacity > 100
            || !(-12.0..=12.0).contains(&self.audio_gain)
            || !(-12.0..=12.0).contains(&self.downmix_center)
            || !(-12.0..=12.0).contains(&self.downmix_surround)
            || self.secondary_sub_pos > 150
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn parse(text: &str) -> io::Result<Self> {
        let document = ImDocument::parse(text).map_err(|_| invalid())?;
        let mut prefs = Self::default();
        for (key, item) in document.as_table() {
            prefs.read(key, item)?;
        }
        prefs.validate()?;
        Ok(prefs)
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
            version: 2,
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

    pub(crate) fn replace_all(&mut self, preferences: &Preferences) -> io::Result<Revision> {
        preferences.validate()?;
        self.apply(self.revision, &preferences.changes(), || Ok(()))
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
    if backup.payload.version != 2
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

/// Portable keyboard shortcut snapshot stored separately from `settings.toml`.
/// `payload` is an opaque UTF-8 JSON document owned by the caller.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedKeymap {
    pub scheme: String,
    pub payload: String,
}

impl SavedKeymap {
    pub fn validate(&self) -> io::Result<()> {
        if self.scheme.is_empty()
            || self.scheme.len() > 32
            || !self
                .scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || self.payload.is_empty()
            || self.payload.len() > KEYMAP_MAX_BYTES
            || self.payload.contains('\0')
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Portable workspace presets snapshot stored separately from `settings.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPresets {
    pub payload: String,
}

impl SavedPresets {
    pub fn validate(&self) -> io::Result<()> {
        if self.payload.is_empty()
            || self.payload.len() > PRESETS_MAX_BYTES
            || self.payload.contains('\0')
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl<'a> DeviceFile<'a> {
    pub fn layout(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, LAYOUT)
    }

    pub fn controls(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, "playback-controls.json")
    }

    pub fn keymap(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, KEYMAP)
    }

    pub fn presets(profile: &'a Profile) -> io::Result<Self> {
        Self::open(profile, PRESETS)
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
