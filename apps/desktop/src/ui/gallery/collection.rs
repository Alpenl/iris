//! Profile metadata is a separate view. Browsing, favoriting and reviewing
//! a new location never select a transport target or scan a stored path.
use super::*;
use crate::{
    library::{
        Request,
        relink::{self, Candidate, Owner, Record, Response, Target, Work},
    },
    ui::kit::Appearance,
};
use gpui::PathPromptOptions;
use iris_app::resume::MediaKey;
use iris_data::library::Relink;
use std::path::{Path, PathBuf};

mod render;
#[cfg(test)]
mod tests;

const ROW_HEIGHT: f32 = 42.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Favorites,
    Missing,
}

impl Scope {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Favorites,
            Self::Favorites => Self::Missing,
            Self::Missing => Self::All,
        }
    }
    fn label(self, a: Appearance) -> &'static str {
        match self {
            Self::All => a.label("全部", "All"),
            Self::Favorites => a.label("收藏", "Favorites"),
            Self::Missing => a.label("失联", "Missing"),
        }
    }
    fn includes(
        self,
        available: bool,
        favorite: bool,
        bookmarked: bool,
        bookmarks_only: bool,
    ) -> bool {
        if bookmarks_only && !bookmarked {
            return false;
        }
        match self {
            Self::All => true,
            Self::Favorites => favorite,
            Self::Missing => !available,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryAction {
    Back,
    Refresh,
    Filter,
    BookmarksFilter,
    Favorite,
    Unfavorite,
    Bookmark,
    Unbookmark,
    Open,
    Offline,
    Folder,
    File,
    Confirm,
}

enum Decision {
    Offline {
        target: Target,
        group: PathBuf,
        count: usize,
    },
    Link(Box<Relink>),
}

enum Update {
    Refresh,
    Favorite(bool),
    Bookmark(bool),
    Disconnect(PathBuf),
    Preview,
    Relink,
}

struct Pending {
    request: Request,
    update: Update,
    selected: Option<MediaKey>,
}

pub(super) struct Collection {
    owner: Owner,
    records: Vec<Record>,
    visible: Vec<usize>,
    cursor: usize,
    scope: Scope,
    bookmarks_only: bool,
    decision: Option<Decision>,
    pending: Option<Pending>,
    // Keep a pending or completed notice in step with live language changes.
    status: Option<(&'static str, &'static str)>,
    focus: FocusHandle,
    buttons: Vec<(LibraryAction, FocusHandle)>,
    scroll: UniformListScrollHandle,
    mount: Mount,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CollectionAnchor {
    key: MediaKey,
    inset: f32,
}

fn capture_collection_anchor(
    records: &[Record],
    visible: &[usize],
    top: f32,
) -> Option<CollectionAnchor> {
    let top = if top.is_finite() { top.max(0.) } else { 0. };
    let index = ((top / ROW_HEIGHT) as usize).min(visible.len().checked_sub(1)?);
    let key = records.get(*visible.get(index)?)?.target.key;
    Some(CollectionAnchor {
        key,
        inset: (top - index as f32 * ROW_HEIGHT).clamp(0., ROW_HEIGHT - 1.),
    })
}

fn resolve_collection_anchor(
    records: &[Record],
    visible: &[usize],
    anchor: CollectionAnchor,
) -> Option<f32> {
    let index = visible
        .iter()
        .position(|&i| records[i].target.key == anchor.key)?;
    Some(index as f32 * ROW_HEIGHT + anchor.inset)
}

impl Collection {
    fn new(owner: Owner, cx: &Context<Desktop>) -> Self {
        Self {
            owner,
            records: Vec::new(),
            visible: Vec::new(),
            cursor: 0,
            scope: Scope::All,
            bookmarks_only: false,
            decision: None,
            pending: None,
            status: None,
            focus: cx.focus_handle().tab_index(LIST_TAB).tab_stop(true),
            buttons: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            mount: Mount::default(),
        }
    }

    pub(super) fn owned_by(&self, desktop: &Desktop) -> bool {
        desktop.collection_owner() == Some(self.owner)
    }

    pub(super) fn confirming(&self) -> bool {
        self.decision.is_some()
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
            || self
                .buttons
                .iter()
                .any(|(_, focus)| focus.is_focused(window))
    }

    fn active(&self) -> &FocusHandle {
        if self.decision.is_some() || self.pending.is_some() {
            &self.buttons[0].1
        } else {
            &self.focus
        }
    }

    fn selected(&self) -> Option<&Record> {
        self.records.get(*self.visible.get(self.cursor)?)
    }

    fn reveal(&self) {
        if self.selected().is_some() {
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }
    }

    fn controls(&mut self, cx: &Context<Desktop>) {
        use LibraryAction::*;
        let mut actions = vec![Back];
        if self.pending.is_none() {
            if self.decision.is_some() {
                actions.push(Confirm);
            } else {
                actions.extend([Refresh, Filter, BookmarksFilter]);
                if let Some(row) = self.selected() {
                    actions.push(if row.favorite { Unfavorite } else { Favorite });
                    actions.push(if row.bookmarked { Unbookmark } else { Bookmark });
                    if row.available {
                        actions.extend([Open, Offline]);
                    } else {
                        actions.extend([Folder, File]);
                    }
                }
            }
        }
        self.buttons = actions
            .into_iter()
            .map(|action| {
                (
                    action,
                    cx.focus_handle().tab_index(LIST_TAB + 1).tab_stop(true),
                )
            })
            .collect();
    }

    fn scroll_anchor(&self) -> Option<CollectionAnchor> {
        let top = -f32::from(self.scroll.0.borrow().base_handle.offset().y);
        capture_collection_anchor(&self.records, &self.visible, top)
    }

    fn project(
        &mut self,
        selected: Option<MediaKey>,
        anchor: Option<CollectionAnchor>,
        cx: &Context<Desktop>,
    ) {
        self.visible = self
            .records
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                self.scope
                    .includes(
                        row.available,
                        row.favorite,
                        row.bookmarked,
                        self.bookmarks_only,
                    )
                    .then_some(i)
            })
            .collect();
        self.cursor = self
            .visible
            .iter()
            .position(|&i| Some(self.records[i].target.key) == selected)
            .unwrap_or_else(|| self.cursor.min(self.visible.len().saturating_sub(1)));
        self.focus = cx.focus_handle().tab_index(LIST_TAB).tab_stop(true);
        self.mount = Mount::default();
        self.scroll = UniformListScrollHandle::new();
        self.controls(cx);
        if let Some(top) =
            anchor.and_then(|saved| resolve_collection_anchor(&self.records, &self.visible, saved))
        {
            self.scroll
                .0
                .borrow_mut()
                .base_handle
                .set_offset(point(px(0.), px(-top)));
        } else {
            self.reveal();
        }
    }
}

impl Desktop {
    fn collection_owner(&self) -> Option<Owner> {
        if !self.library_available() {
            return None;
        }
        Owner::ordinary(self.mode, self.profile.as_ref()?)
    }

    pub(super) fn open_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.collection_owner() else {
            return;
        };
        if self.library_scanning()
            || self.gallery.collection.is_some()
            || self.gallery.lists.view.is_some()
        {
            return;
        }
        let selected = self.gallery.rows.selected().and_then(|row| {
            self.gallery
                .source?
                .selected(self.inputs.gallery_source()?, row)
                .map(|r| r.media())
        });
        self.gallery.previews.suspend(window);
        self.gallery.mount = Mount::default();
        self.gallery.collection = Some(Collection::new(owner, cx));
        self.collection_submit(Work::Refresh, Update::Refresh, selected, window, cx);
    }

    fn close_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gallery.collection = None;
        self.gallery.mount = Mount::default();
        self.gallery.focus_list(window, cx);
        cx.notify();
    }

    fn collection_live(&self) -> bool {
        self.gallery_enabled()
            && self.gallery.panel.is_some()
            && self
                .gallery
                .collection
                .as_ref()
                .is_some_and(|view| view.owned_by(self))
    }

    fn collection_action(
        &mut self,
        action: LibraryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use LibraryAction::*;
        if !self.collection_live() {
            return;
        }
        let Some(view) = self.gallery.collection.as_mut() else {
            return;
        };
        if !view.buttons.iter().any(|(cmd, _)| *cmd == action) {
            return;
        }
        let selected = view.selected().map(|r| r.target.key);
        match action {
            Back if view.decision.is_some() || view.pending.is_some() => {
                let anchor = view.scroll_anchor();
                view.pending = None;
                view.decision = None;
                view.status = Some((
                    "已取消，请刷新核对当前状态",
                    "Cancelled. Refresh to check the current status.",
                ));
                view.project(selected, anchor, cx);
                window.focus(view.active(), cx);
                cx.notify();
            }
            Back => self.close_collection(window, cx),
            Refresh => self.collection_submit(Work::Refresh, Update::Refresh, selected, window, cx),
            Filter | BookmarksFilter => {
                if action == Filter {
                    view.scope = view.scope.next();
                } else {
                    view.bookmarks_only = !view.bookmarks_only;
                }
                view.status = None;
                view.cursor = 0;
                view.project(selected, None, cx);
                window.focus(view.active(), cx);
                cx.notify();
            }
            Favorite | Unfavorite | Bookmark | Unbookmark => {
                let Some(row) = view.selected() else {
                    return;
                };
                let is_fav = matches!(action, Favorite | Unfavorite);
                let desired = matches!(action, Favorite | Bookmark);
                if (if is_fav { row.favorite } else { row.bookmarked }) == desired {
                    return;
                }
                let (work, upd) = if is_fav {
                    (
                        Work::Favorite(row.target, desired),
                        Update::Favorite(desired),
                    )
                } else {
                    (
                        Work::Bookmark(row.target, desired),
                        Update::Bookmark(desired),
                    )
                };
                self.collection_submit(work, upd, selected, window, cx);
            }
            Offline => {
                let Some(row) = view.selected().filter(|r| r.available) else {
                    return;
                };
                let Some(group) = row.path.parent() else {
                    return;
                };
                let count = view
                    .records
                    .iter()
                    .filter(|r| r.available && r.path.parent() == Some(group))
                    .count();
                view.decision = Some(Decision::Offline {
                    target: row.target,
                    group: group.to_owned(),
                    count,
                });
                view.status = None;
                view.mount = Mount::default();
                view.controls(cx);
                window.focus(view.active(), cx);
                cx.notify();
            }
            Folder | File => {
                let Some(target) = view.selected().filter(|r| !r.available).map(|r| r.target)
                else {
                    return;
                };
                self.choose_relink(target, action == Folder, window, cx);
            }
            Confirm => {
                let Some(decision) = view.decision.take() else {
                    return;
                };
                let (work, update) = match decision {
                    Decision::Offline { target, group, .. } => {
                        (Work::Disconnect(target), Update::Disconnect(group))
                    }
                    Decision::Link(choice) => (Work::Confirm(choice), Update::Relink),
                };
                self.collection_submit(work, update, selected, window, cx);
            }
            Open => self.open_collection_item(window, cx),
        }
    }

    fn open_collection_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(record) = self
            .gallery
            .collection
            .as_ref()
            .and_then(Collection::selected)
            .filter(|r| r.available)
        else {
            return;
        };
        // A stored path is never used to play a favorite. Only the currently
        // authorized directory may supply its source occurrence and slot.
        let items = self.inputs.gallery_batch().items();
        let selected = self
            .inputs
            .gallery_source()
            .filter(|_| !self.gallery_stale())
            .and_then(|browser| {
                (0..browser.len()).find_map(|index| {
                    let row = browser.row(index)?;
                    if row.media() != record.target.key {
                        return None;
                    }
                    let slot = index + 1;
                    (items.get(slot)?.path()? == record.path).then_some((slot, row))
                })
            });
        if let Some((slot, row)) = selected {
            self.close_collection(window, cx);
            self.open_source_row(slot, row, window, cx);
        } else if let Some(view) = self.gallery.collection.as_mut() {
            view.status = Some((
                "请在图库添加此项目所在目录再播放",
                "Add the containing folder in Gallery to play.",
            ));
            cx.notify();
        }
    }
}

impl Desktop {
    fn choose_relink(
        &mut self,
        target: Target,
        folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.gallery.collection.as_ref() else {
            return;
        };
        let mount = view.mount.clone();
        let a = self.appearance;
        let prompt = if folder {
            a.label(
                "查找这一项的同名文件",
                "Check the same filename in this folder",
            )
        } else {
            a.label("选择要核对的文件", "Choose file to verify")
        };
        self.choosing = true;
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let input = self.inputs.request();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let result = picked.await;
            let _ = weak.update_in(cx, |desktop, window, cx| {
                desktop.choosing = false;
                cx.notify();
                if !desktop.inputs.current(input) || !desktop.collection_live() {
                    return;
                }
                let Some(view) = desktop.gallery.collection.as_mut() else {
                    return;
                };
                if !view.mount.same(&mount)
                    || view
                        .selected()
                        .is_none_or(|r| r.target != target || r.available)
                {
                    return;
                }
                let candidate = match result {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                        let path = paths.remove(0);
                        if folder {
                            Candidate::Folder(path)
                        } else {
                            Candidate::File(path)
                        }
                    }
                    Ok(Ok(None)) => {
                        window.focus(view.active(), cx);
                        return;
                    }
                    _ => {
                        view.status = Some((
                            "无法选择新位置，请重试",
                            "Could not choose a location. Retry.",
                        ));
                        window.focus(view.active(), cx);
                        return;
                    }
                };
                desktop.collection_submit(
                    Work::Preview(target, candidate),
                    Update::Preview,
                    Some(target.key),
                    window,
                    cx,
                );
            });
        })
        .detach();
        cx.notify();
    }

    fn collection_submit(
        &mut self,
        work: Work,
        update: Update,
        selected: Option<MediaKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.collection_live() {
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        let Some(view) = self
            .gallery
            .collection
            .as_mut()
            .filter(|v| v.pending.is_none())
        else {
            return;
        };
        let request = Request::default();
        let token = request.token();
        let cancel = token.clone();
        let owner = view.owner;
        view.pending = Some(Pending {
            request,
            update,
            selected,
        });
        view.mount = Mount::default();
        view.status = Some(("正在核对资料…", "Checking library…"));
        view.controls(cx);
        window.focus(view.active(), cx);
        cx.notify();
        let work = cx
            .background_executor()
            .spawn(async move { relink::run(client, owner, work, cancel).await });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |desktop, window, cx| {
                if desktop
                    .gallery
                    .collection
                    .as_ref()
                    .and_then(|v| v.pending.as_ref())
                    .is_some_and(|pending| pending.request.owns(&token))
                {
                    desktop.collection_finished(outcome, window, cx);
                }
            });
        })
        .detach();
    }

    fn collection_finished(
        &mut self,
        outcome: Result<Response, relink::Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.gallery_enabled();
        let scope = self.collection_owner();
        let Some(view) = self.gallery.collection.as_mut() else {
            return;
        };
        let Some(pending) = view.pending.take() else {
            return;
        };
        if Some(view.owner) != scope {
            self.gallery.collection = None;
            cx.notify();
            return;
        }
        let was_focused = focus && view.focused(window);
        let preserve_scroll = matches!(
            pending.update,
            Update::Refresh | Update::Favorite(_) | Update::Bookmark(_)
        );
        let anchor = preserve_scroll.then(|| view.scroll_anchor()).flatten();
        view.status = match outcome {
            Err(relink::Error::Busy) => Some((
                "无法读写资料库，请刷新重试",
                "Library unavailable. Refresh and retry.",
            )),
            Err(relink::Error::Changed) => Some((
                "文件、授权或目录已变化，请刷新后重试",
                "File, access or library changed. Refresh and try again.",
            )),
            Err(relink::Error::Candidate) => Some((
                "候选不可用、内容不同或位置已占用",
                "File unavailable, different, or already in use.",
            )),
            Ok(Response::Review(choice)) => {
                if view
                    .selected()
                    .is_some_and(|r| r.target.key == choice.target().0 && !r.available)
                {
                    view.decision = Some(Decision::Link(choice));
                    None
                } else {
                    Some(("原项目已变化，请刷新", "Item changed. Refresh first."))
                }
            }
            Ok(Response::Rows(records)) => {
                view.records = records;
                match pending.update {
                    Update::Refresh => None,
                    Update::Favorite(true) => Some(("已加入收藏", "Added to favorites.")),
                    Update::Favorite(false) => Some(("已取消收藏", "Removed from favorites.")),
                    Update::Bookmark(true) => Some(("已加入书签", "Added bookmark.")),
                    Update::Bookmark(false) => Some(("已取消书签", "Removed bookmark.")),
                    Update::Disconnect(folder) => {
                        self.gallery.lists.forget_folder(&folder);
                        if self.gallery.source.is_some()
                            && self
                                .inputs
                                .gallery_batch()
                                .items()
                                .first()
                                .and_then(|item| item.path())
                                == Some(folder.as_path())
                        {
                            self.gallery.invalid = true;
                            self.gallery.previews.clear(window);
                        }
                        view.scope = Scope::Missing;
                        Some((
                            "已标记目录失联，原文件保持不变",
                            "Folder marked offline. Files are unchanged.",
                        ))
                    }
                    Update::Relink => {
                        view.scope = Scope::All;
                        Some((
                            "已重新关联。播放前请先添加新目录",
                            "Relinked. Add the new folder before playing.",
                        ))
                    }
                    Update::Preview => Some(("请重新选择文件", "Select the file again.")),
                }
            }
        };
        view.project(pending.selected, anchor, cx);
        if was_focused {
            window.focus(view.active(), cx);
        }
        cx.notify();
    }
}

impl Desktop {
    fn collection_select(
        &mut self,
        mount: &Mount,
        index: usize,
        node: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.collection_live() {
            return;
        }
        let Some(view) = self.gallery.collection.as_mut() else {
            return;
        };
        if view.decision.is_some()
            || view.pending.is_some()
            || !view.mount.same(mount)
            || index >= view.visible.len()
            || node.is_some_and(|id| !mount.accepts_node(index, id))
        {
            return;
        }
        view.cursor = index;
        view.status = None;
        view.controls(cx);
        if node.is_none() {
            view.reveal();
        }
        window.focus(view.active(), cx);
        cx.notify();
    }

    fn collection_move(
        &mut self,
        mount: &Mount,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &self.gallery.collection else {
            return;
        };
        let height = view
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height
            .into();
        if let Some(index) =
            state::destination(view.cursor, view.visible.len(), height, ROW_HEIGHT, key)
        {
            self.collection_select(mount, index, None, window, cx);
        }
    }

    pub(super) fn collection_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = &self.gallery.collection else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "tab" || modifiers.control || modifiers.platform || modifiers.alt {
            return false;
        }
        if key == "f6" {
            if !event.is_held {
                if view.focused(window) {
                    self.restore_gallery_focus(
                        self.gallery
                            .panel
                            .as_ref()
                            .and_then(|p| p.previous.as_ref()),
                        window,
                        cx,
                    );
                } else {
                    window.focus(view.active(), cx);
                }
            }
        } else if !view.focused(window) {
            return self.gallery.trigger.is_focused(window) && matches!(key, "space" | "enter");
        } else if key == "escape" {
            if !event.is_held {
                self.collection_action(LibraryAction::Back, window, cx);
            }
        } else if !view.focus.is_focused(window) {
            return matches!(key, "enter" | "space" | "up" | "down" | "left" | "right");
        } else {
            match key {
                "up" | "down" | "home" | "end" | "pageup" | "pagedown" => {
                    self.collection_move(&view.mount.clone(), key, window, cx)
                }
                "space" | "enter" => {
                    if !event.is_held
                        && let Some(row) = view.selected()
                    {
                        let action = match (key, row.available, row.favorite) {
                            ("enter", true, _) => LibraryAction::Open,
                            ("enter", false, _) => LibraryAction::File,
                            (_, _, true) => LibraryAction::Unfavorite,
                            _ => LibraryAction::Favorite,
                        };
                        self.collection_action(action, window, cx);
                    }
                }
                "left" | "right" => {}
                _ => return false,
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }
}
