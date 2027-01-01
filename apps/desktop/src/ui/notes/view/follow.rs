//! Where links lead.
use super::super::{Destination, NotesEvent, Place, Spot, store};
use super::{NotesView, text};
use gpui::Context;
use iris_app::resume::PointLink;
use iris_data::db::DbError;
use iris_plugin_host::highlights::NoteTarget;
use std::time::Duration;

fn foreign(target: &str) -> bool {
    target.contains("://") || target.starts_with("mailto:") || target.starts_with("file:")
}

pub(super) fn destination(target: &str) -> Option<Destination<'_>> {
    Destination::parse(target).filter(
        |to| !matches!(to, Destination::Note(name) if foreign(name) || name.trim().is_empty()),
    )
}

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
            return self.warn_l(
                "打不开这种链接。",
                "This kind of link cannot be opened.",
                cx,
            );
        };
        let note = self
            .active()
            .map_or(NoteTarget::General, |t| t.target.clone());
        let u = f32::from(PointLink::UNIT);
        let (spot, media) = match to {
            Destination::Time { position_ms, media } => (
                Spot::Time(Duration::from_millis(position_ms)),
                media.map(str::to_owned),
            ),
            Destination::Point { x, y, media } => (
                Spot::Point(f32::from(x) / u, f32::from(y) / u),
                Some(media.to_owned()),
            ),
            Destination::Picture(_) => return self.set_split(true, cx),
            Destination::Web(url) => return cx.open_url(url),
            Destination::Note(name) => return self.open_named(name.trim().to_owned(), cx),
        };
        self.opening = Some(self.run_db(
            cx,
            move |db| store::locate(db, media.as_deref(), &note),
            move |v, place, cx| match place {
                Ok(place) => v.jump(place, spot, cx),
                Err(error) => v.warn(unlocated(v.appearance.english(), error), cx),
            },
        ));
    }

    pub(super) fn jump(&mut self, place: Place, spot: Spot, cx: &mut Context<Self>) {
        let open = self
            .media
            .as_ref()
            .is_some_and(|m| m.key == Some(place.key));
        if place.path.is_some() || open {
            cx.emit(NotesEvent::Jump(place, spot));
        } else {
            let msg = if self.appearance.english() {
                format!(
                    "“{}” is not where it was. Connect its disk or put it back.",
                    place.title
                )
            } else {
                format!("找不到《{}》，请接上它所在的磁盘或放回原处。", place.title)
            };
            self.warn(msg, cx);
        }
    }

    fn open_named(&mut self, name: String, cx: &mut Context<Self>) {
        if let Some(id) = self
            .tabs
            .iter()
            .find(|t| text::same_title(&t.reading.title, &name))
            .map(|t| t.id)
        {
            return self.activate(id, cx);
        }
        self.opening = Some(self.run_db(
            cx,
            |db| store::list(db, ""),
            move |v, listing, cx| match listing {
                Ok(l) => match l.rows.iter().find(|r| text::same_title(&r.title, &name)) {
                    Some(row) => v.open(row.key, cx),
                    None => v.create_note(NoteTarget::General, format!("# {name}\n\n"), false, cx),
                },
                Err(_) => v.warn_l("读不出笔记列表。", "Could not read the list of notes.", cx),
            },
        ));
    }
}
