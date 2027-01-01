//! Input slots are stable only for one gesture. Never turn file names,
//! playback state or slot numbers into cross-gesture identities.
use super::state::Row;
use iris_app::playlist::{SourceBrowser, SourceRow};
use iris_app::{LocalBatch, OpenIntent, file_intent, is_video};

pub(super) struct Snapshot {
    pub rows: Vec<Row>,
    pub partial: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Source {
    pub scope: u64,
    pub revision: u64,
    session: u64,
}

impl Source {
    pub fn new(browser: &SourceBrowser, session: u64) -> Self {
        Self {
            scope: browser.scope(),
            revision: browser.revision(),
            session,
        }
    }

    pub fn current(self, browser: &SourceBrowser, profile: u64, session: u64) -> bool {
        self == Self::new(browser, session) && browser.profile().0 == profile
    }

    pub fn same_source(self, other: Self) -> bool {
        self.scope == other.scope && self.session == other.session
    }

    pub fn selected(self, browser: &SourceBrowser, row: Row) -> Option<SourceRow> {
        if self != Self::new(browser, self.session) {
            return None;
        }
        let current = browser.row(row.slot.checked_sub(1)?)?;
        (current.id().0 == row.id).then_some(current)
    }
}

/// The library publishes one directory marker followed by the exact ordered
/// grants. A mismatch must not shift a slot or fall back to an unbound open.
pub(super) fn source(batch: &LocalBatch, browser: &SourceBrowser) -> Option<Snapshot> {
    let (directory, items) = batch.items().split_first()?;
    let OpenIntent::Directory { truncated: partial } = directory.intent() else {
        return None;
    };
    if items.len() != browser.len() {
        return None;
    }
    let rows = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            if !item.intent().can_play() {
                return None;
            }
            Some(Row {
                id: browser.row(index)?.id().0,
                slot: index + 1,
                photo: file_intent(item.path()?) == OpenIntent::Image,
                video: is_video(item.path()?),
            })
        })
        .collect::<Option<_>>()?;
    Some(Snapshot { rows, partial })
}

pub(super) fn index(batch: &LocalBatch, next_id: &mut u64) -> Snapshot {
    let mut partial = false;
    let rows = batch
        .items()
        .iter()
        .enumerate()
        .filter_map(|(slot, item)| {
            match item.intent() {
                OpenIntent::Directory { truncated: true } => {
                    partial = true;
                    return None;
                }
                intent if !intent.can_play() => return None,
                _ => {}
            }
            // The current item is temporarily marked Play, even if it is a photo.
            let photo = file_intent(item.path()?) == OpenIntent::Image;
            *next_id += 1;
            Some(Row {
                id: *next_id,
                slot,
                photo,
                video: is_video(item.path()?),
            })
        })
        .collect();
    Snapshot { rows, partial }
}

#[cfg(test)]
mod tests {
    use super::super::state::{Filter, Rows};
    use super::*;
    use iris_app::LocalInput;
    use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};

    #[test]
    fn source_reordering_keeps_the_second_duplicate_but_retires_the_old_activation() {
        let profile = ProfileId(1);
        let a = MediaKey {
            profile,
            content: ContentId(8),
            revision: ContentRevision(1),
        };
        let b = MediaKey {
            profile,
            content: ContentId(9),
            revision: ContentRevision(1),
        };
        let mut browser = SourceBrowser::new(profile, [a, a, b]).unwrap();
        let batch = |names: &[&str]| {
            let directory = LocalInput::Directory {
                path: "album".into(),
                truncated: false,
            };
            LocalBatch::route(
                std::iter::once(directory).chain(
                    names
                        .iter()
                        .map(|name| LocalInput::Listed(format!("album/{name}").into())),
                ),
            )
        };
        let before = batch(&["a.jpg", "a.jpg", "b.mp4"]);
        let old = Source::new(&browser, 33);
        assert!(old.current(&browser, 1, 33));
        assert!(!old.current(&browser, 2, 33));
        assert!(!old.current(&browser, 1, 34));
        assert!(!old.same_source(Source::new(&browser, 34)));
        let mut rows = Rows::default();
        rows.replace(source(&before, &browser).unwrap().rows, None, false, 0.)
            .unwrap();
        assert!(rows.select(1));
        let old_row = rows.selected().unwrap();
        let ticket = old.selected(&browser, old_row).unwrap();
        assert_eq!(ticket.media(), a);
        assert_eq!(old_row.slot, 2);
        assert!(old.selected(&browser, Row { slot: 1, ..old_row }).is_none());
        let order = [
            browser.row(0).unwrap().id(),
            browser.row(2).unwrap().id(),
            ticket.id(),
        ];
        browser.reorder(&order).unwrap();
        assert!(old.same_source(Source::new(&browser, 33)));
        assert!(old.selected(&browser, old_row).is_none());
        let after = batch(&["a.jpg", "b.mp4", "a.jpg"]);
        let next = source(&after, &browser).unwrap();
        assert_eq!(
            rows.replace(next.rows, None, true, 80. + 9.),
            Some(160. + 9.)
        );
        let row = rows.selected().unwrap();
        assert_eq!(row.slot, 3);
        let refreshed = Source::new(&browser, 33).selected(&browser, row).unwrap();
        assert_eq!(ticket.id(), refreshed.id());
        assert_ne!(ticket, refreshed);
        let other = SourceBrowser::new(profile, [a, a, b]).unwrap();
        assert!(old.selected(&other, old_row).is_none());
        assert!(source(&batch(&["a.jpg"]), &browser).is_none());
        assert!(source(&batch(&["a.jpg", "b.mp4", "c.pdf"]), &browser).is_none());
        assert!(source(&LocalBatch::default(), &browser).is_none());
    }

    #[test]
    fn filter_resolves_the_play_marker_and_duplicate_slots_from_real_batches() {
        let mut batch = LocalBatch::route([
            LocalInput::Unreadable,
            LocalInput::File("x/duplicate.jpg".into()),
            LocalInput::File("x/doc.pdf".into()),
            LocalInput::File("x/duplicate.jpg".into()),
            LocalInput::File("x/movie.mkv".into()),
            LocalInput::File("x/movie.srt".into()),
            LocalInput::Directory {
                path: "y".into(),
                truncated: true,
            },
            LocalInput::Listed("y/song.mp3".into()),
        ]);
        assert_eq!(batch.items()[1].intent(), OpenIntent::Play);
        let mut next = 0;
        let first = index(&batch, &mut next);
        assert!(first.partial);
        assert_eq!(
            first.rows.iter().map(|r| r.slot).collect::<Vec<_>>(),
            [1, 3, 4, 7]
        );
        assert_ne!(first.rows[0].id, first.rows[1].id);
        assert!(first.rows[0].photo);
        let mut rows = Rows::default();
        rows.replace(first.rows, batch.start_row(), false, 0.)
            .unwrap();
        rows.filter_to(Filter::Photos, 0.);
        assert_eq!(rows.len(), 2);
        assert!(rows.select(1));
        assert_eq!(rows.selected().unwrap().slot, 3);
        assert_eq!(batch.start_row(), Some(1));
        batch.select_media(rows.selected().unwrap().slot).unwrap();
        rows.follow(batch.start_row());
        assert_eq!(rows.target(), Some(3));
        let current = rows.selected().unwrap();
        let rebound = index(&batch, &mut next);
        assert_ne!(current.id, rebound.rows[1].id);
        assert!(rebound.rows[1].photo);
        rows.filter_to(Filter::Media, 0.);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.selected().unwrap().slot, 4);
    }

    #[test]
    fn mixed_album_navigation_keeps_occurrences_and_playback_distinct_across_views() {
        let mut batch = LocalBatch::route((1..=398).map(|n| {
            let name = match n {
                1 => "clip.y4m".to_string(),
                2 | 4 => "a.png".to_string(),
                3 => "b.png".to_string(),
                _ => format!("p{n:03}.png"),
            };
            LocalInput::File(format!("album/{name}").into())
        }));
        let input = index(&batch, &mut 0);
        assert_eq!(input.rows.len(), 398);
        let mut rows = Rows::default();
        rows.replace(input.rows, batch.start_row(), false, 0.)
            .unwrap();
        assert_eq!(rows.navigate("pagedown", 375.), Some(3));
        assert_eq!(rows.navigate("pageup", 375.), Some(0));
        assert_eq!(rows.navigate("down", 375.), Some(1));
        let first = rows.selected().unwrap();
        assert_eq!((first.slot, first.id), (1, 2));
        assert_eq!(rows.toggle_density(0.), 0.);
        assert_eq!(rows.filter_to(Filter::Media, 0.), 0.);
        assert_eq!((rows.len(), rows.has_photos), (1, false));
        assert_eq!(rows.filter_to(Filter::Photos, 0.), 0.);
        assert_eq!(rows.len(), 397);
        assert_eq!(rows.selected(), Some(first));
        assert_eq!(rows.navigate("end", 375.), Some(396));
        assert_eq!(rows.selected().unwrap().slot, 397);
        assert_eq!(rows.navigate("up", 375.), Some(395));
        assert_eq!(rows.selected().unwrap().id, 397);
        assert_eq!(batch.start_row(), Some(0));
        batch.select_media(rows.selected().unwrap().slot).unwrap();
        rows.follow(batch.start_row());
        assert_eq!(rows.target(), Some(396));
        assert_eq!(rows.navigate("home", 375.), Some(0));
        assert_eq!(rows.selected(), Some(first));
        assert!(rows.select(2));
        let duplicate = rows.selected().unwrap();
        assert_ne!(first.id, duplicate.id);
        assert_eq!(
            batch.items()[duplicate.slot].path(),
            batch.items()[first.slot].path()
        );
        assert_eq!(rows.target(), Some(396));
        batch.select_media(duplicate.slot).unwrap();
        rows.follow(batch.start_row());
        assert_eq!(rows.target(), Some(3));
        assert_eq!(rows.navigate("end", 308.), Some(396));
        assert_eq!(rows.strip_range(880.), 387..397);
        assert_eq!(rows.target(), Some(3));
        assert_eq!(batch.start_row(), Some(3));
    }

    #[test]
    fn browsing_large_listings_never_starts_a_queue_or_reads_files() {
        let batch = LocalBatch::route((0..398).map(|i| {
            let suffix = if i % 2 == 0 { "png" } else { "mp4" };
            LocalInput::Listed(format!("synthetic/{i}.{suffix}").into())
        }));
        let first = index(&batch, &mut 0);
        assert!(!first.partial);
        assert_eq!(first.rows.len(), 398);
        let mut rows = Rows::default();
        rows.replace(first.rows, batch.start_row(), false, 0.)
            .unwrap();
        rows.filter_to(Filter::Photos, 0.);
        assert_eq!(rows.navigate("end", 310.), Some(198));
        assert_eq!(rows.selected().unwrap().slot, 396);
        assert_eq!(batch.start_row(), None);
        assert_eq!(rows.target(), None);
    }
}
