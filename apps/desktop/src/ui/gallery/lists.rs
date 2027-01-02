//! A subpage of the gallery. Opening it, browsing and editing never replace
//! the active queue. Only explicit selection and resume may issue a request.
use super::*;
use crate::{
    library::{
        Request,
        lists::{self as storage, Job, Page},
    },
    ui::{
        input::{Purpose, SingleLine},
        kit::Appearance,
    },
};
use gpui::Entity;
use iris_app::{
    LoadId,
    playlist::{
        ListVersion, MAX_PLAYLIST_ROWS, PlaylistCheckpoint, RowId, Selection, SourceRow, Track,
    },
    resume::MediaKey,
};
use iris_data::db::DbError;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

const ROW_HEIGHT: f32 = 30.;

mod actions;
mod keyboard;
mod playlist;
mod render;
pub(in crate::ui) use render::PlaylistMenuTarget;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Lists {
    pub(super) view: Option<View>,
    grants: Grants,
}

impl Lists {
    pub(super) fn forget_folder(&mut self, directory: &std::path::Path) {
        self.grants
            .paths
            .retain(|_, path| path.parent() != Some(directory));
    }
}

// Never reconstruct a grant from an index, label, checkpoint or another
// window. Retain only files used by the explicitly viewed list or insert.
// The resolver re-hashes each requested path before admitting playback.
#[derive(Default)]
struct Grants {
    session: Option<u64>,
    paths: HashMap<MediaKey, PathBuf>,
}

impl Grants {
    fn grant(&mut self, session: u64, media: MediaKey, path: PathBuf) -> bool {
        if self.session != Some(session) {
            self.paths.clear();
            self.session = Some(session);
        }
        if self.paths.len() >= MAX_PLAYLIST_ROWS && !self.paths.contains_key(&media) {
            return false;
        }
        self.paths.insert(media, path);
        true
    }

    fn path(&self, session: u64, media: MediaKey) -> Option<&PathBuf> {
        if self.session != Some(session) {
            return None;
        }
        self.paths.get(&media)
    }

    fn admit_list(
        &mut self,
        scope: Scope,
        batch: &LocalBatch,
        browser: &SourceBrowser,
        page: &Page,
    ) {
        let Page::List(store) = page else { return };
        let items = batch.items();
        if scope.profile != browser.profile().0 || items.len() != browser.len() + 1 {
            return;
        }
        let mut wanted: HashSet<_> = store
            .list()
            .rows()
            .iter()
            .map(|row| row.track.media)
            .collect();
        for (index, item) in items.iter().skip(1).enumerate() {
            if wanted.is_empty() {
                break;
            }
            if let Some(row) = browser.row(index)
                && wanted.remove(&row.media())
                && let Some(path) = item.path()
                && path.is_absolute()
                && item.intent().can_play()
            {
                self.grant(scope.session, row.media(), path.to_owned());
            }
        }
    }
}

impl Gallery {
    pub(in crate::ui) fn update_playlist_language(&self, english: bool, cx: &mut Context<Desktop>) {
        if let Some(name) = self.lists.view.as_ref().and_then(|view| view.name.as_ref()) {
            name.update(cx, |field, cx| {
                field.draft.set_playlist_english(english);
                cx.notify();
            });
        }
    }

    pub(in crate::ui) fn playlist_path(&self, key: MediaKey, session: u64) -> Option<PathBuf> {
        self.lists.grants.path(session, key).cloned()
    }

    pub(in crate::ui) fn validate_playlist_menu_target(
        &self,
        target: &PlaylistMenuTarget,
    ) -> Option<usize> {
        self.lists
            .view
            .as_ref()
            .and_then(|view| view.validate_menu_target(target))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    profile: u64,
    session: u64,
}

#[derive(Clone)]
struct Offered {
    row: SourceRow,
    path: PathBuf,
}

impl Offered {
    fn track(&self) -> Track {
        let title = crate::startup::file_title(&self.path);
        Track {
            media: self.row.media(),
            title: (!title.is_empty()
                && title.len() <= 256
                && !title.contains(['\u{2028}', '\u{2029}']))
            .then_some(title),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Back,
    Refresh,
    Import,
    Export,
    Approve,
    New,
    Create,
    Open,
    Append,
    Next,
    Up,
    Down,
    Play,
    Save,
    Resume,
}

#[derive(Clone, Copy)]
enum Effect {
    Browse,
    Created,
    Edited(ListVersion, Option<RowId>),
    Saved(PlaylistCheckpoint),
    Play(Selection, Option<PlaylistCheckpoint>),
    Next(MediaKey, LoadId),
}

struct Pending {
    request: Request,
    effect: Effect,
    load: Option<LoadId>,
}

pub(super) struct View {
    scope: Scope,
    page: Page,
    cursor: usize,
    offered: Option<Offered>,
    pending: Option<Pending>,
    // The language can change while the column and its editor stay open.
    status: Option<(&'static str, &'static str)>,
    name: Option<Entity<SingleLine>>,
    review: Option<Box<playlist::Review>>,
    unavailable: HashSet<MediaKey>,
    mount: Mount,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    buttons: Vec<(Button, FocusHandle)>,
    // A retained button may not act on a later load after an EOF or drop.
    load: Option<LoadId>,
}

impl View {
    fn new(
        scope: Scope,
        offered: Option<Offered>,
        load: Option<LoadId>,
        cx: &Context<Desktop>,
    ) -> Self {
        Self {
            scope,
            page: Page::Catalog(Vec::new()),
            cursor: 0,
            offered,
            pending: None,
            status: None,
            name: None,
            review: None,
            unavailable: HashSet::new(),
            mount: Mount::default(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_index(LIST_TAB).tab_stop(true),
            buttons: Vec::new(),
            load,
        }
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window) || self.buttons.iter().any(|(_, h)| h.is_focused(window))
    }

    pub(super) fn confirming(&self) -> bool {
        self.review.is_some()
    }

    fn count(&self) -> usize {
        match &self.page {
            Page::Catalog(items) => items.len(),
            Page::List(store) => store.list().rows().len(),
        }
    }

    fn selection(&self) -> Option<Selection> {
        let Page::List(store) = &self.page else {
            return None;
        };
        store.list().select(self.cursor)
    }

    fn controls(&mut self, cx: &Context<Desktop>) {
        use Button::*;
        let mut buttons = vec![Back];
        if self.pending.is_none() {
            if self.review.is_some() {
                buttons.push(Approve);
            } else if self.name.is_some() {
                buttons.push(Create);
            } else {
                match &self.page {
                    Page::Catalog(items) => {
                        buttons.extend([Refresh, Import]);
                        if !items.is_empty() {
                            buttons.push(Open);
                        }
                        if self.offered.is_some() {
                            buttons.push(New);
                            if self.load.is_some() {
                                buttons.push(Next);
                            }
                        }
                    }
                    Page::List(store) => {
                        if self.selection().is_some() {
                            buttons.push(Play);
                            if self.load.is_some() {
                                buttons.push(Next);
                            }
                            if self.cursor > 0 {
                                buttons.push(Up);
                            }
                            if self.cursor + 1 < self.count() {
                                buttons.push(Down);
                            }
                            if self.load.is_some() {
                                buttons.push(Save);
                            }
                        }
                        if store.checkpoint().is_some() {
                            buttons.push(Resume);
                        }
                        if self.offered.is_some() {
                            buttons.push(Append);
                        }
                        if self.count() > 0 {
                            buttons.push(Export);
                        }
                    }
                }
            }
        }
        self.buttons = buttons
            .into_iter()
            .map(|action| {
                (
                    action,
                    cx.focus_handle().tab_index(LIST_TAB + 1).tab_stop(true),
                )
            })
            .collect();
    }

    fn reveal(&self) {
        if self.cursor < self.count() {
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }
    }

    fn reset(&mut self, load: Option<LoadId>, cx: &Context<Desktop>) {
        self.mount = Mount::default();
        self.scroll = UniformListScrollHandle::new();
        self.focus = cx.focus_handle().tab_index(LIST_TAB).tab_stop(true);
        self.load = load;
        self.name = None;
        self.review = None;
        self.controls(cx);
        self.reveal();
    }
}
