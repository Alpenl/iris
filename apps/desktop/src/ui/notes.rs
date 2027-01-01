//! Notes tied to what is being watched, heard or looked at.
//!
//! One `NotesView` serves the whole profile, either in its own window or beside
//! the player, talking to its host solely through `NotesEvent`.
mod host;
mod preview;
mod store;
mod view;

pub(in crate::ui) use host::{Capture, Piece};
#[cfg(test)]
pub(in crate::ui) use view::bench_run;
pub(in crate::ui) use view::{NotesView, NotesWindow, cursor_index};

use iris_app::resume::{MediaKey, PointLink};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Kind {
    Video,
    Audio,
    Photo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Media {
    pub key: Option<MediaKey>,
    pub title: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Place {
    pub key: MediaKey,
    pub title: String,
    pub path: Option<PathBuf>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum Spot {
    Start,
    Time(Duration),
    Point(f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Insert {
    Time,
    Frame,
    Caption,
    Point,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum NotesEvent {
    WindowWork,
    Jump(Place, Spot),
    Insert(Insert),
    Begin,
    Dock,
    /// Stay with the followed player, or go along with the one in front again.
    Fix,
    Close,
}

/// Zero-allocation parsed destination of a link written in a note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination<'a> {
    Time {
        position_ms: u64,
        media: Option<&'a str>,
    },
    Point {
        x: u16,
        y: u16,
        media: &'a str,
    },
    Picture(&'a str),
    Web(&'a str),
    Note(&'a str),
}

impl<'a> Destination<'a> {
    fn parse(target: &'a str) -> Option<Self> {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if let Some(raw) = target.strip_prefix("#t=") {
            let (t, media) = raw
                .split_once("&media=")
                .map_or((raw, None), |(t, m)| (t, Some(m)));
            if digits(t) && media.is_none_or(valid_digest) {
                return t
                    .parse()
                    .ok()
                    .map(|position_ms| Self::Time { position_ms, media });
            }
        }
        if let Some(raw) = target.strip_prefix("#p=")
            && let Some((at, media)) = raw.split_once("&media=")
            && valid_digest(media)
            && let Some((xs, ys)) = at.split_once(',')
            && digits(xs)
            && digits(ys)
            && let (Ok(x), Ok(y)) = (xs.parse::<u16>(), ys.parse::<u16>())
            && x <= PointLink::UNIT
            && y <= PointLink::UNIT
        {
            return Some(Self::Point { x, y, media });
        }
        if let Some(d) = target.strip_prefix("attachment:") {
            valid_digest(d).then_some(Self::Picture(d))
        } else if let Some(rest) = target
            .strip_prefix("https://")
            .or_else(|| target.strip_prefix("http://"))
        {
            (!rest.trim().is_empty() && !iris_base::text::has_control_or_bidi(target))
                .then_some(Self::Web(target))
        } else {
            (!target.is_empty()
                && !target.starts_with('#')
                && !iris_base::text::has_control_or_bidi(target))
            .then_some(Self::Note(target))
        }
    }
}

fn is_own(target: &str) -> bool {
    matches!(
        Destination::parse(target),
        Some(Destination::Time { .. } | Destination::Point { .. } | Destination::Picture(_))
    )
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
