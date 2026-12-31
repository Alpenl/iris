//! Read the emitted settings.conf subset from a0453e73. Unknown entries
//! remain exclusively in the original, including their names and values.
use super::ImportError::{self, InvalidSource, NoPreferences};
use crate::config::{Change, Preferences};
use std::{collections::BTreeSet, path::Path};

pub(super) struct Mapping {
    pub changes: Vec<Change>,
    pub omitted: usize,
}

fn boolean(value: &str) -> Result<bool, ImportError> {
    value.parse().map_err(|_| InvalidSource)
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
            let ms = value.parse().map_err(|_| InvalidSource)?;
            if !(1000..=10000).contains(&ms) {
                return Err(InvalidSource);
            }
            Change::FullscreenHideMs(ms)
        }
        "fit_window_to_video" => Change::FitWindowToVideo(match value {
            "on" => true,
            "off" => false,
            _ => return Err(InvalidSource),
        }),
        "window_frame" => Change::FramelessWindow(match value {
            "frameless" => true,
            "standard" => false,
            _ => return Err(InvalidSource),
        }),
        "always_on_top_mode" => match value {
            "never" | "always" | "while_playing" => Change::AlwaysOnTopMode(value.into()),
            _ => return Err(InvalidSource),
        },
        "open_window_size" => match value {
            "default" | "50%" | "100%" | "150%" | "200%" | "fullscreen" => {
                Change::OpenWindowSize(value.into())
            }
            _ => return Err(InvalidSource),
        },
        // The frozen writer blocks invalid values of these omitted keys.
        // This check is lexical. Never resolve or open an embedded path.
        "screenshot_dir"
            if !value.is_empty()
                && (value.len() > 1024
                    || value.trim_end() != value
                    || !Path::new(value).is_absolute()) =>
        {
            return Err(InvalidSource);
        }
        "ui_size" if !matches!(value, "small" | "standard" | "large" | "xlarge") => {
            return Err(InvalidSource);
        }
        "privacy_mode" | "telemetry_enabled" | "telemetry_errors" => {
            // A damaged privacy setting also blocked the frozen writer.
            // Even a valid setting never grants a permission here.
            boolean(value)?;
            return Ok(None);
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
            if key.is_empty()
                || key.len() > 128
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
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
        if changes.is_empty() {
            return Err(NoPreferences);
        }
        Ok(Self { changes, omitted })
    }

    pub fn differences(&self, current: &Preferences) -> usize {
        self.changes
            .iter()
            .filter(|change| match change {
                Change::SeekStep(n) => *n != current.seek_step,
                Change::ResumePlayback(b) => *b != current.resume_playback,
                Change::SimultaneousPlayback(b) => *b != current.simultaneous_playback,
                Change::RememberWindowSize(b) => *b != current.remember_window_size,
                Change::AlwaysOnTopMode(s) => *s != current.always_on_top_mode,
                Change::OpenWindowSize(s) => *s != current.open_window_size,
                Change::FitWindowToVideo(b) => *b != current.fit_window_to_video,
                Change::FramelessWindow(b) => *b != current.frameless_window,
                Change::FullscreenHideMs(n) => *n != current.fullscreen_hide_ms,
            })
            .count()
    }
}
