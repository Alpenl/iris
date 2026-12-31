//! Where links lead.
use super::super::{Destination, NotesEvent, Place, Spot, store};
use super::{NotesView, ask, text};
use gpui::Context;
use iris_app::resume::PointLink;
use iris_data::db::{Database, DbError};
use iris_plugin_host::highlights::NoteTarget;
use std::time::Duration;

/// Links other than notes, times, points, pictures and web pages.
fn foreign(target: &str) -> bool {
    target.contains("://") || target.starts_with("mailto:") || target.starts_with("file:")
}

/// What a click asks for. `None` leads nowhere from here.
pub(super) fn destination(target: &str) -> Option<Destination> {
    Destination::parse(target).filter(
        |to| !matches!(to, Destination::Note(name) if foreign(name) || name.trim().is_empty()),
    )
}

/// Links the notes window makes itself. Their targets are long digests that
/// nobody reads, so the text shows only the label.
pub(super) fn is_own(target: &str) -> bool {
    matches!(
        destination(target),
        Some(Destination::Time(_) | Destination::Point(_) | Destination::Picture(_))
    )
}

/// Why a file could not be found or named.
pub(super) fn unlocated(english: bool, error: DbError) -> &'static str {
    match (error, english) {
        (DbError::Stale, false) => "这个文件不在资料库里。",
        (DbError::Stale, true) => "This file is not in the library.",
        (_, false) => "现在读不出资料库，请稍后再试。",
        (_, true) => "The library cannot be read now. Please try again later.",
    }
}

impl NotesView {
    pub(super) fn follow(&mut self, target: &str, cx: &mut Context<Self>) {
        let Some(to) = destination(target) else {
            self.warn(
                self.appearance
                    .label("打不开这种链接。", "This kind of link cannot be opened."),
                cx,
            );
            return;
        };
        let note = self
            .active()
            .map_or(NoteTarget::General, |tab| tab.target.clone());
        match to {
            Destination::Time(link) => {
                let spot = Spot::Time(Duration::from_millis(link.position_ms));
                self.locate(spot, cx, move |db| {
                    store::locate_time(db, &link, note.clone())
                });
            }
            Destination::Point(link) => {
                let unit = f32::from(PointLink::UNIT);
                let spot = Spot::Point(f32::from(link.x) / unit, f32::from(link.y) / unit);
                self.locate(spot, cx, move |db| {
                    store::locate_point(db, &link, note.clone())
                });
            }
            Destination::Picture(_) => self.set_split(true, cx),
            Destination::Web(url) => cx.open_url(&url),
            Destination::Note(name) => self.open_named(name.trim().to_owned(), cx),
        }
    }

    fn locate(
        &mut self,
        spot: Spot,
        cx: &mut Context<Self>,
        find: impl Fn(&mut Database<'_>) -> store::Result<Place> + Clone + Send + 'static,
    ) {
        let profile = self.profile.clone();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let place = ask(&profile, cx, find).await;
            let _ = this.update(cx, |view, cx| match place {
                Ok(place) => view.jump(place, spot, cx),
                Err(error) => view.warn(unlocated(view.appearance.english(), error), cx),
            });
        }));
    }

    pub(super) fn jump(&mut self, place: Place, spot: Spot, cx: &mut Context<Self>) {
        let open = self
            .media
            .as_ref()
            .is_some_and(|media| media.key == Some(place.key));
        if place.path.is_some() || open {
            cx.emit(NotesEvent::Jump(place, spot));
        } else {
            let message = if self.appearance.english() {
                format!(
                    "“{}” is not where it was. Connect its disk or put it back.",
                    place.title
                )
            } else {
                format!("找不到《{}》，请接上它所在的磁盘或放回原处。", place.title)
            };
            self.warn(message, cx);
        }
    }

    fn open_named(&mut self, name: String, cx: &mut Context<Self>) {
        // Unsaved titles are only known here.
        let shown = self
            .tabs
            .iter()
            .find(|tab| text::same_title(&tab.reading.title, &name))
            .map(|tab| tab.id);
        if let Some(id) = shown {
            self.activate(id, cx);
            return;
        }
        let profile = self.profile.clone();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let listing = ask(&profile, cx, |db| store::list(db, "")).await;
            let _ = this.update(cx, |view, cx| match listing {
                Ok(listing) => match text::named(&listing.rows, &name) {
                    Some(row) => view.open(row.key, cx),
                    None => view.create(NoteTarget::General, format!("# {name}\n\n"), cx),
                },
                Err(_) => view.warn(
                    view.appearance
                        .label("读不出笔记列表。", "Could not read the list of notes."),
                    cx,
                ),
            });
        }));
    }
}
