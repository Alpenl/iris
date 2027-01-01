//! Read the emitted settings.conf subset from a0453e73. Unknown entries
//! remain exclusively in the original, including their names and values.
use super::ImportError::{self, InvalidSource, NoPreferences};
use crate::config::{Change, Preferences};
use std::{collections::BTreeSet, path::Path};

pub(super) struct Mapping {
    pub changes: Vec<Change>,
    pub omitted: usize,
}

crate::getters! {
    fn boolean(value: &str) -> Result<bool, ImportError> { value.parse().map_err(|_| InvalidSource) }
    fn choice(v: &str, opts: &str) -> Result<String, ImportError> {
        opts.split('|').any(|o| o == v).then(|| v.into()).ok_or(InvalidSource)
    }
}

fn flag(v: &str, t: &str, f: &str) -> Result<bool, ImportError> {
    if v == t {
        Ok(true)
    } else if v == f {
        Ok(false)
    } else {
        Err(InvalidSource)
    }
}

fn preference(key: &str, value: &str) -> Result<Option<Change>, ImportError> {
    Ok(Some(match key {
        "seek_step" => {
            let step: f64 = value.parse().map_err(|_| InvalidSource)?;
            if !(1.0..=60.0).contains(&step) || (step * 100.).round() / 100. != step {
                return Err(InvalidSource);
            }
            Change::SeekStep(step)
        }
        "remember_window_size" => Change::RememberWindowSize(boolean(value)?),
        "resume_playback" => Change::ResumePlayback(boolean(value)?),
        "simultaneous_playback" => Change::SimultaneousPlayback(boolean(value)?),
        "fullscreen_hide_ms" => {
            let ms = value.parse().ok().filter(|ms| (1000..=10000).contains(ms));
            Change::FullscreenHideMs(ms.ok_or(InvalidSource)?)
        }
        "fit_window_to_video" => Change::FitWindowToVideo(flag(value, "on", "off")?),
        "window_frame" => Change::FramelessWindow(flag(value, "frameless", "standard")?),
        "always_on_top_mode" => {
            Change::AlwaysOnTopMode(choice(value, "never|always|while_playing")?)
        }
        "open_window_size" => {
            Change::OpenWindowSize(choice(value, "default|50%|100%|150%|200%|fullscreen")?)
        }
        "screenshot_dir" => {
            let bad =
                value.len() > 1024 || value.trim_end() != value || !Path::new(value).is_absolute();
            if !value.is_empty() && bad {
                return Err(InvalidSource);
            }
            return Ok(None);
        }
        "ui_size" => return choice(value, "small|standard|large|xlarge").map(|_| None),
        "privacy_mode" | "telemetry_enabled" | "telemetry_errors" => {
            return boolean(value).map(|_| None);
        }
        _ => return Ok(None),
    }))
}

impl Mapping {
    pub fn parse(bytes: &[u8]) -> Result<Self, ImportError> {
        let text = std::str::from_utf8(bytes).map_err(|_| InvalidSource)?;
        // The legacy writer terminates every line. Do not accept a partial
        // final value after a truncated write, or silently pick a duplicate.
        if !text.ends_with('\n') || text.contains('\0') {
            return Err(InvalidSource);
        }
        let mut keys = BTreeSet::new();
        let mut changes = Vec::new();
        let mut omitted = 0;
        for raw in text.lines() {
            // lines() removed a real CRLF already. Reject stray line
            // separators before trimming or discarding comments.
            if raw
                .chars()
                .any(|c| (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return Err(InvalidSource);
            }
            let line = raw.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or(InvalidSource)?;
            let key = key.trim_end();
            let value = if key == "screenshot_dir" {
                value.trim_start()
            } else {
                value.trim()
            };
            let key_ok = !key.is_empty()
                && key.len() <= 128
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
            if !key_ok
                || !keys.insert(key)
                || value.len() > 4096
                || value.chars().any(char::is_control)
            {
                return Err(InvalidSource);
            }
            match preference(key, value)? {
                Some(change) => changes.push(change),
                None if omitted < 256 => omitted += 1,
                None => return Err(InvalidSource),
            }
        }
        (!changes.is_empty())
            .then_some(Self { changes, omitted })
            .ok_or(NoPreferences)
    }

    pub fn differences(&self, cur: &Preferences) -> usize {
        self.changes
            .iter()
            .filter(|c| **c != c.from_preferences(cur))
            .count()
    }
}
