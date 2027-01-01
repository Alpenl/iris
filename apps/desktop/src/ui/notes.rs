//! Notes tied to what is being watched, heard or looked at.
//!
//! One `NotesView` serves the whole profile. It is shown either in its own
//! window or beside the player, so a note never has two competing editors.
//! It never touches a player directly: it asks its host through `NotesEvent`.
mod host;
mod preview;
mod store;
mod view;

pub(in crate::ui) use host::{Capture, Piece};
pub(in crate::ui) use view::{NotesView, NotesWindow};

use iris_app::resume::{MediaKey, PointLink, TimeLink};
use std::{path::PathBuf, time::Duration};

/// What the player in charge is showing. Positions are read when needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Kind {
    Video,
    Audio,
    Photo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Media {
    /// `None` until something of the user's points at this file.
    pub key: Option<MediaKey>,
    pub title: String,
    pub kind: Kind,
}

/// A library file a note points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Place {
    pub key: MediaKey,
    pub title: String,
    /// `None` for a remote entry or a file that is currently missing.
    pub path: Option<PathBuf>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum Spot {
    Start,
    Time(Duration),
    /// Fractions of the photo's width and height, 0..=1.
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
    /// Seek in this file, opening it first when another one is showing.
    Jump(Place, Spot),
    /// Ask the player for something to put at the caret.
    Insert(Insert),
    /// Begin a note about the file on show.
    Begin,
    Dock,
    PopOut,
    /// Stay with the followed player, or go along with the one in front again.
    Fix,
    Close,
}

/// Where a link written in a note leads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Destination {
    Time(TimeLink),
    Point(PointLink),
    /// Digest of an attached picture.
    Picture(String),
    Web(String),
    Note(String),
}

impl Destination {
    fn parse(target: &str) -> Option<Self> {
        if let Some(time) = TimeLink::parse(target) {
            return Some(Self::Time(time));
        }
        if let Some(point) = PointLink::parse(target) {
            return Some(Self::Point(point));
        }
        if let Some(digest) = target.strip_prefix("attachment:") {
            return Some(Self::Picture(digest.to_owned()));
        }
        if target.starts_with("https://") || target.starts_with("http://") {
            return Some(Self::Web(target.to_owned()));
        }
        (!target.is_empty() && !target.starts_with('#')).then(|| Self::Note(target.to_owned()))
    }
}
