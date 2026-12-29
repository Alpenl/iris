//! Native presentations of the same panel mount. Changing placement never creates
//! a second plugin window, document or editor.
pub(in crate::ui) mod documents;
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use crate::ui::kit::{Button, icon_px, tip};
use crate::ui::sidebar::{
    self,
    menu::{self, Menu},
};
use crate::ui::state::PopoverKind;
use crate::ui::strings::feedback;
use crate::ui::{
    WindowShell,
    kit::{dock_panel::*, ellipsis_text, form::chip_button, hstack, vstack},
    plugin_ui,
    views::model_listener,
};
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_api::{
    DockEdge::{self, *},
    Widget,
    v2::{Id, WireU64},
};
use iris_base::fs_util;
use iris_core::{catalog::SidebarMode, settings::Side};
mod native;
pub(in crate::ui) mod page;
mod preferences;
use PanelKey::{Mounted, Native};
/// A rendered panel can belong to the player or to a Wasm instance.
/// Host bindings and event capabilities stay in the plugin host.
pub(super) struct PanelMount {
    pub mount_id: Id,
    pub spec: iris_api::DockPanelSpec,
    pub revision: WireU64,
    pub widgets: std::sync::Arc<[Widget]>,
    layout_file: Option<PathBuf>,
    pub plugin: Option<String>,
}
impl PanelMount {
    fn visible(&self, shell: &WindowShell) -> bool {
        self.plugin
            .as_deref()
            .is_none_or(|pid| shell.app.plugin_surface_visible(pid))
    }
}
impl From<iris_plugin_host::PanelMount> for PanelMount {
    fn from(m: iris_plugin_host::PanelMount) -> Self {
        Self {
            plugin: Some(m.plugin().to_owned()),
            mount_id: m.mount_id,
            spec: m.spec,
            revision: m.revision,
            widgets: m.widgets,
            layout_file: m.layout_file,
        }
    }
}
use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

/// Native identities are scoped to their player, independent of Wasm mount ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum PanelKey {
    Native(SidebarMode),
    Mounted(Id),
}

impl PanelKey {
    fn token(self) -> String {
        match self {
            Native(SidebarMode::Browse) => "files".into(),
            Native(SidebarMode::Playlist) => "playlist".into(),
            Mounted(id) => id.0.to_string(),
        }
    }
    /// Tabs keep this order. Activating one only changes the selection.
    fn tab_order(self) -> (u8, u64) {
        match self {
            Native(SidebarMode::Playlist) => (0, 0),
            Native(SidebarMode::Browse) => (1, 0),
            Mounted(id) => (2, id.0),
        }
    }
    fn element(self, action: &str) -> gpui::SharedString {
        format!("panel-{action}-{}", self.token()).into()
    }
}

#[derive(Default)]
pub(in crate::ui) struct PanelWorkspace {
    deck: PanelDeck<PanelKey>,
    mounts: BTreeMap<Id, PanelMount>,
    docs: BTreeMap<Id, documents::Document>,
    pub(in crate::ui) drag: Option<Drag>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    native_bounds: [native::NativeBounds; 2],
    pub(in crate::ui) files_confirm: Option<Rc<sidebar::FileConfirmation>>,
    pub(in crate::ui) menu: Option<Menu>,
    pub(in crate::ui) menu_height: f32,
    pub(in crate::ui) removed_bookmark: Option<(u64, Rc<iris_core::bookmarks::PinnedBookmark>)>,
    pub(in crate::ui) all_recent: bool,
    failed_detach: Option<PanelKey>,
    failed_open: Option<(String, String)>,
    page: page::Page,
    confirm: Option<Rc<documents::CloseRequest>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Press,
    Move,
    Resize,
    Click,
}

pub(in crate::ui) struct Drag {
    id: PanelKey,
    kind: DragKind,
    origin: Point<Pixels>,
    initial: PanelLayout,
    viewport: gpui::Size<Pixels>,
    scale_factor: f32,
    draft: Option<PanelLayout>,
    snap: Option<DockEdge>,
}
impl Drag {
    fn new(
        id: PanelKey,
        layout: PanelLayout,
        origin: Point<Pixels>,
        resize_from: Option<(f32, f32)>,
        viewport: gpui::Size<Pixels>,
        scale_factor: f32,
    ) -> Self {
        Self {
            id,
            kind: if resize_from.is_some() {
                DragKind::Resize
            } else {
                DragKind::Press
            },
            origin,
            viewport,
            scale_factor,
            initial: resize_from.map_or(layout, |(w, h)| layout.with_visible_size(w, h)),
            draft: None,
            snap: None,
        }
    }

    fn drag_to(&mut self, pos: Point<Pixels>) {
        let mut p = self.initial;
        let delta = pos - self.origin;
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        self.snap = None;
        if self.kind == DragKind::Resize {
            p.resize(dx, dy);
        } else if dx.abs() + dy.abs() > 8. {
            // Returning to the press point cancels the move without turning
            // it back into a click on a previously inactive tab.
            self.kind = DragKind::Move;
            let x = f32::from(pos.x);
            let y = f32::from(pos.y);
            self.snap = snap_edge(
                x,
                y,
                self.viewport.width.into(),
                self.viewport.height.into(),
            );
            p.collapsed = false;
            p.mode = match p.mode {
                Placement::Floating { x, y } => Placement::Floating {
                    x: x + dx,
                    y: y + dy,
                },
                _ => Placement::Floating {
                    x: x - p.width * 0.4,
                    y: y - 48.,
                },
            };
        }
        self.draft = (p != self.initial).then_some(p);
    }
}

impl PanelWorkspace {
    /// A selected tab takes the place of its frame's previous tab. Raising
    /// the whole frame would also steal space from a constrained opposite edge.
    fn select_tab(&mut self, id: PanelKey, visible: &PanelDeck<PanelKey>) -> bool {
        let Some(p) = visible.get(id).filter(|p| p.mode == Placement::Docked) else {
            return false;
        };
        if visible.siblings(id).is_empty() {
            return false;
        }
        let Some((active, _)) = visible
            .entries
            .iter()
            .rev()
            .find(|(_, l)| l.mode == Placement::Docked && l.edge == p.edge)
        else {
            return false;
        };
        let entries = &mut self.deck.entries;
        let Some(previous) = entries.iter().position(|(k, _)| k == active) else {
            return false;
        };
        let Some(next) = entries.iter().position(|(k, _)| *k == id) else {
            return false;
        };
        entries.swap(previous, next);
        true
    }

    /// Merging frames for a compact viewport does not give one tab permission
    /// to resize or reset the others. A temporary drawer has no saved grip.
    fn can_resize(&self, id: PanelKey, visible: &PanelDeck<PanelKey>, drawer: bool) -> bool {
        let Some(p) = self.deck.get(id) else {
            return false;
        };
        if p.mode == Placement::Detached || visible.get(id) != Some(p) || !visible.active(id) {
            return false;
        }
        if p.mode == Placement::Docked {
            if drawer && matches!(id, Native(_)) {
                return false;
            }
            return visible.siblings(id).into_iter().all(|tab| {
                self.deck
                    .get(tab)
                    .is_some_and(|t| t.mode == Placement::Docked && t.edge == p.edge)
            });
        }
        true
    }

    fn prune_unmounted(&mut self) {
        let count = self.deck.entries.len();
        self.deck.entries.retain(|(key, _)| match key {
            Native(_) => true,
            Mounted(id) => self.mounts.contains_key(id),
        });
        if self.deck.entries.len() != count {
            self.cancel_drag();
        }
    }

    fn update_drag(&mut self, pos: Point<Pixels>, viewport: gpui::Size<Pixels>, scale_factor: f32) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        // The captured splitter is meaningful only in the original coordinate space.
        if drag.viewport != viewport
            || drag.scale_factor != scale_factor
            || self.deck.get(drag.id).is_none()
        {
            self.cancel_drag();
            return;
        }
        drag.drag_to(pos);
    }

    fn release_click(&mut self) -> bool {
        let Some(drag) = self.drag.as_mut().filter(|d| d.kind == DragKind::Press) else {
            return false;
        };
        drag.kind = DragKind::Click;
        true
    }

    fn pending_click(&self) -> Option<PanelKey> {
        self.drag
            .as_ref()
            .filter(|d| d.kind == DragKind::Click)
            .map(|d| d.id)
    }

    /// Use the space the frame actually obtained. A drag into a limit can
    /// have zero net movement. Never commit a target that is no longer drawn.
    fn finish_drag(
        &mut self,
        rects: &[PanelRect<PanelKey>],
    ) -> Option<(PanelKey, PanelLayout, bool)> {
        let drag = self.drag.take()?;
        let mut p = drag.draft?;
        let rect = rects.iter().find(|rect| rect.key == drag.id)?;
        let resize = drag.kind == DragKind::Resize;
        if resize {
            p = p.with_visible_size(rect.width, rect.height);
            if p == drag.initial {
                return None;
            }
            // A constrained floating panel can grow on one axis while the
            // other is clipped. Only remember the extent that actually moved.
            let saved = self.deck.get(drag.id)?;
            if p.width == drag.initial.width {
                p.width = saved.width;
            }
            if p.height == drag.initial.height {
                p.height = saved.height;
            }
        } else if let Some(edge) = drag.snap {
            p.mode = Placement::Docked;
            p.edge = edge;
        }
        (p != drag.initial).then_some((drag.id, p, resize))
    }

    /// A preview may temporarily claim space from the opposite side. Keep the
    /// real deck, including tab order and shared preferences, untouched until release.
    fn projected_deck(&self) -> PanelDeck<PanelKey> {
        let mut deck = self.deck.clone();
        if let Some(drag) = &self.drag
            && let Some(p) = drag.draft
            && deck.get(drag.id).is_some()
        {
            deck.put(drag.id, p);
        }
        deck
    }

    fn cancel_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }
}
fn edge_key(edge: DockEdge) -> &'static str {
    match edge {
        Left => "left",
        Right => "right",
        Top => "top",
        Bottom => "bottom",
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelChange {
    Activate,
    Session,
    Arrange,
    Resize,
    Reset,
}

impl PanelWorkspace {
    /// Resolve the entire frame before touching its files. A real group shares
    /// one axis; a reset removes only the requested preference and, for native
    /// panels, its native siblings. Other explicit tabs keep their own records.
    fn arrange(
        &self,
        next: &mut PanelDeck<PanelKey>,
        id: PanelKey,
        mut p: PanelLayout,
        change: PanelChange,
    ) -> Vec<(PanelKey, Option<PanelLayout>)> {
        let mut edits = Vec::new();
        if change == PanelChange::Reset && matches!(id, Native(_)) {
            for key in self
                .deck
                .siblings(id)
                .into_iter()
                .filter(|k| matches!(k, Native(_)))
            {
                next.put(key, p);
                edits.push((key, None));
            }
        }
        if matches!(change, PanelChange::Arrange | PanelChange::Resize) {
            p.follows_default = false;
        }
        if change == PanelChange::Activate && self.deck.get(id).is_none() {
            next.restore(id, p);
        } else {
            next.put(id, p);
        }
        match change {
            PanelChange::Activate | PanelChange::Session => return edits,
            PanelChange::Reset => edits.push((id, None)),
            // A new tab adopts the target frame's actual preference.
            PanelChange::Arrange | PanelChange::Resize => {
                edits.push((id, Some(next.get(id).unwrap_or(p))))
            }
        }
        if matches!(change, PanelChange::Resize | PanelChange::Reset) {
            let siblings = next.siblings(id);
            for (key, sibling) in &mut next.entries {
                if !siblings.contains(key) {
                    continue;
                }
                if change == PanelChange::Resize {
                    sibling.follows_default = false;
                }
                if !sibling.follows_default && self.deck.get(*key) != Some(*sibling) {
                    edits.push((*key, Some(*sibling)));
                }
            }
        }
        edits
    }
}

impl WindowShell {
    pub(in crate::ui) fn open_panel(&mut self, plugin: &str, panel: &str, cx: &mut Context<Self>) {
        self.panels.failed_open = None;
        if self.plugins().is_safe_mode()
            || self.plugins().window().open_panel(plugin, panel).is_err()
        {
            self.panels.failed_open = Some((plugin.to_owned(), panel.to_owned()));
            self.notify_ui(cx);
            return;
        }
        self.sync_panels(cx);
    }
    fn activate_panel(&mut self, id: PanelKey, cx: &mut Context<Self>) {
        let Some(mut p) = self.panels.deck.get(id).or_else(|| self.initial_layout(id)) else {
            return;
        };
        p.collapsed = false;
        if p.mode == Placement::Detached
            && let Some(h) = self.detached_window(id, cx)
        {
            let pinned = self.native_always_on_top;
            let _ = h.update(cx, |view, window, cx| {
                view.apply_always_on_top(window, pinned, pinned);
                window.activate_window();
                cx.activate(true);
            });
            return;
        }
        // Another panel was asked for, so make room for it beside the player.
        if self.page_open() && self.panels.page.shows(id) == Some(false) {
            self.collapse_page(cx);
        }
        self.place_panel(id, p, PanelChange::Activate, cx);
    }
    fn place_panel(
        &mut self,
        id: PanelKey,
        p: PanelLayout,
        change: PanelChange,
        cx: &mut Context<Self>,
    ) {
        if let Mounted(mount) = id
            && !self.panels.mounts.contains_key(&mount)
        {
            return;
        }
        self.cancel_panel_drag();
        let save = matches!(change, PanelChange::Arrange | PanelChange::Resize);
        let selected = change == PanelChange::Activate
            && self.panels.deck.get(id) == Some(p)
            && self.panels.select_tab(id, &self.visible_deck());
        let mut saved = true;
        if !selected {
            let mut next = self.panels.deck.clone();
            let edits = self.panels.arrange(&mut next, id, p, change);
            let batch = preferences::Batch::prepare(
                edits
                    .into_iter()
                    .map(|(key, layout)| (self.layout_file(key), layout)),
            );
            if change == PanelChange::Reset && batch.is_err() {
                self.show_error_toast(feedback::layout_reset_failed(self.ui_locale()), cx);
                return;
            }
            self.panels.deck = next;
            saved = batch.and_then(preferences::Batch::commit).is_ok();
        }
        if let Native(mode) = id {
            self.app.catalog_mut().set_sidebar_mode(mode);
        }
        self.panels.menu = None;
        self.cancel_all_pointer_drags(cx);
        if matches!(id, Native(_))
            && !self.is_fullscreen()
            && !self.settings().directory_open
            && (save
                || matches!(p.mode, Placement::Floating { .. })
                || !self.overlays.dir_popup.is_open())
            && p.mode != Placement::Detached
            && let Some(wb) = self.app.workbench_mut().set_docked_directory_open(true)
        {
            self.apply_workbench_changes(wb, None, cx);
        }
        self.schedule_sync_window_fit(cx);
        if !saved {
            self.show_error_toast(feedback::layout_partly_saved(self.ui_locale()), cx);
        }
        self.drop_hidden_field();
        self.reconcile_note_jobs(cx);
        self.resume_changes(cx);
        self.notify_ui(cx);
    }
    fn drop_hidden_field(&mut self) {
        if let Some(key) = self.text_inputs.active_form_key()
            && (key.starts_with("doc:") || key.starts_with("dock:"))
            && !self.panel_key_visible(key)
        {
            self.text_inputs.clear_active_form();
            self.chrome.pending_focus_reconcile = true;
        }
    }
    pub(super) fn panel_widget_current(&self, id: Id, revision: iris_api::v2::WireU64) -> bool {
        self.panel_visible(id)
            && self
                .panels
                .mounts
                .get(&id)
                .is_some_and(|m| m.revision == revision)
    }
    fn panel_visible(&self, id: Id) -> bool {
        self.visible_deck().active(Mounted(id))
            && self.panels.mounts.get(&id).is_some_and(|m| m.visible(self))
            && (self
                .panels
                .deck
                .get(Mounted(id))
                .is_some_and(|p| p.mode == Placement::Detached)
                || (!self.is_fullscreen() && self.app.active_custom_workbench().is_none()))
    }
    pub(in crate::ui) fn panels_reserve_space(&self) -> bool {
        self.page_open()
            || self.panel_insets(self.chrome.last_viewport_w, self.chrome.last_viewport_h)
                != PanelInsets::default()
    }
    pub(in crate::ui) fn panel_insets_resolver(&self) -> impl Fn(f32, f32) -> PanelInsets + use<> {
        let mut deck = self.available_panels();
        if self.page_open() {
            // The page is the whole player area, not a frame around the picture.
            deck.entries.clear();
        } else if self.floating_sidebar_open() {
            deck.entries.retain(|(k, _)| matches!(k, Mounted(_)));
        }
        move |w, h| PanelInsets::from_rects(&deck.clone().for_viewport(w, h).rectangles(w, h))
    }
    pub(in crate::ui) fn panel_insets(&self, w: f32, h: f32) -> PanelInsets {
        if self.page_open() {
            return PanelInsets::default();
        }
        PanelInsets::from_rects(&self.panel_rectangles(&self.visible_deck(), w, h))
    }
    /// Rendering, hit testing and release must all use the same viewport and titlebar.
    fn panel_geometry(&self, window: &Window, cx: &App) -> (f32, Vec<PanelRect<PanelKey>>) {
        let viewport = window.viewport_size();
        let title = self.shell_presentation().titlebar == crate::ui::chrome::TitlebarState::Docked;
        let title_h = f32::from(ThemeTokens::of(cx).titlebar_h);
        let available = panel_area_height(viewport.height.into(), title, title_h);
        let rects = self.panel_rectangles(&self.visible_deck(), viewport.width.into(), available);
        (if title { title_h } else { 0. }, rects)
    }
    pub(in crate::ui) fn pointer_in_floating_panel(
        &self,
        pointer: Point<Pixels>,
        window: &Window,
        cx: &App,
    ) -> bool {
        if self.app.active_custom_workbench().is_some() || self.page_open() {
            return false;
        }
        let (top_offset, rects) = self.panel_geometry(window, cx);
        let px_x = f32::from(pointer.x);
        let px_y = f32::from(pointer.y);
        rects
            .into_iter()
            .filter_map(|r| {
                r.overlay
                    .map(|(x, y)| (x, top_offset + y, r.width, r.height))
            })
            .any(|(x, y, rw, rh)| (x..x + rw).contains(&px_x) && (y..y + rh).contains(&px_y))
    }
    // All docked and floating panels share the player. Each detached
    // panel has its own GPUI dispatch tree, even when both are visible.
    fn detached_owner(&self, panel: PanelKey) -> Option<PanelKey> {
        self.panels
            .deck
            .get(panel)
            .filter(|p| p.mode == Placement::Detached)
            .map(|_| panel)
    }

    pub(in crate::ui) fn dismiss_docked_sidebar_menus(&mut self) {
        if let Some(menu) = self.panels.menu {
            let owner = match menu {
                Menu::More(panel) => panel,
                _ => Native(SidebarMode::Browse),
            };
            if self.detached_owner(owner).is_none() {
                self.panels.menu = None;
            }
        }
        if !self.browse_panel_detached() {
            self.panels.files_confirm = None;
        }
        if !self.playlist_panel_detached() {
            self.catalog_ui.playlist_segment_menu = None;
            if self.overlays.popover == Some(PopoverKind::PlaybackMode) {
                self.overlays.close_menus();
            }
        }
    }

    pub(in crate::ui) fn browse_panel_detached(&self) -> bool {
        self.detached_owner(Native(SidebarMode::Browse)).is_some()
    }

    pub(in crate::ui) fn inline_form_tabs_here(&self, window: &Window) -> bool {
        use crate::ui::state::{FormKeyScope, classify_form_key};
        if window.window_handle() == self.window_handle {
            return !self.browse_panel_detached();
        }
        // In a child, Tab comes from the focused field. Only a detached
        // Browse panel can host the inline modal.
        self.text_inputs.form_focused_here(window)
            && self
                .text_inputs
                .active_form_key()
                .is_some_and(|key| matches!(classify_form_key(key), FormKeyScope::PluginModal(_)))
    }

    pub(in crate::ui) fn panel_tab_targets(&self, key: &str) -> Vec<(String, Option<usize>)> {
        let Some(origin) = self.visible_field_panel(key) else {
            return Vec::new();
        };
        let window = self.detached_owner(origin);
        let mut keys = self
            .text_inputs
            .form_fields
            .keys()
            .filter(|k| {
                self.visible_field_panel(k)
                    .is_some_and(|panel| self.detached_owner(panel) == window)
            })
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys.into_iter().map(|k| (k, None)).collect()
    }
    fn begin_panel_drag(
        &mut self,
        id: PanelKey,
        resize_from: Option<(f32, f32)>,
        pos: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.panels.deck.get(id) else {
            return;
        };
        if p.mode == Placement::Detached
            || window.window_handle() != self.window_handle
            || self.page_open()
        {
            return;
        }
        self.cancel_all_pointer_drags(cx);
        if resize_from.is_some()
            && !self
                .panels
                .can_resize(id, &self.visible_deck(), self.floating_sidebar_open())
        {
            return;
        }
        self.panels.drag = Some(Drag::new(
            id,
            p,
            pos,
            resize_from,
            window.viewport_size(),
            window.scale_factor(),
        ));
    }
    pub(in crate::ui) fn move_panel_drag(
        &mut self,
        pos: Point<Pixels>,
        window: &Window,
        end: bool,
        cx: &mut Context<Self>,
    ) {
        if self.page_open()
            || self.app.active_custom_workbench().is_some()
            || window.is_fullscreen() != self.is_fullscreen()
        {
            self.cancel_panel_drag();
            cx.stop_propagation();
            self.notify_ui(cx);
            return;
        }
        self.panels
            .update_drag(pos, window.viewport_size(), window.scale_factor());
        if end && self.panels.release_click() {
            // The window sees MouseUp during capture. Let GPUI perform the
            // tab's hit test and click during bubble. A release off the tab
            // gets no click, so discard its press after this dispatch too.
            let shell = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = shell.update(cx, |shell, _| {
                    if shell.panels.pending_click().is_some() {
                        shell.cancel_panel_drag();
                    }
                });
            });
            return;
        }
        cx.stop_propagation();
        if !end || self.panels.drag.is_none() {
            self.notify_ui(cx);
            return;
        }
        let (_, rects) = self.panel_geometry(window, cx);
        let Some((id, p, resize)) = self.panels.finish_drag(&rects) else {
            self.notify_ui(cx);
            return;
        };
        let change = if resize {
            PanelChange::Resize
        } else {
            PanelChange::Arrange
        };
        self.place_panel(id, p, change, cx);
    }
    pub(in crate::ui) fn detached_windows(&self, cx: &App) -> Vec<gpui::WindowHandle<PanelWindow>> {
        let owner = self.root_view.as_ref().map(|r| r.entity_id());
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<PanelWindow>())
            .filter(|h| h.read(cx).is_ok_and(|v| v.owner_root == owner))
            .collect()
    }
    fn detached_window(&self, id: PanelKey, cx: &App) -> Option<gpui::WindowHandle<PanelWindow>> {
        self.detached_windows(cx)
            .into_iter()
            .find(|h| h.read(cx).is_ok_and(|v| v.id == id))
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn panel_window_handle(
        &self,
        token: &str,
        cx: &App,
    ) -> Option<gpui::AnyWindowHandle> {
        let id = self
            .panels
            .deck
            .entries
            .iter()
            .find(|(k, _)| k.token() == token)?
            .0;
        self.detached_window(id, cx).map(Into::into)
    }
    fn detach_panel(&mut self, id: PanelKey, cx: &mut Context<Self>) {
        let Some(mut p) = self.panels.deck.get(id) else {
            return;
        };
        let Some(title) = self.panel_title(id) else {
            return;
        };
        let root = self.root_view.clone();
        self.panels.failed_detach = None;
        p.mode = Placement::Detached;
        p.collapsed = false;
        self.place_panel(id, p, PanelChange::Session, cx);
        PanelWindow::open(
            id,
            title,
            p,
            root,
            DetachedPanelHooks {
                content: detached_content,
                is_pinned: |shell, cx| shell.read(cx).is_native_always_on_top(),
                reattach: |shell, id, failed, cx| {
                    shell.reattach_panel(id, cx);
                    if failed {
                        shell.panels.failed_detach = Some(id);
                        shell.notify_ui(cx);
                    }
                },
            },
            cx,
        );
    }
    fn reattach_panel(&mut self, id: PanelKey, cx: &mut Context<Self>) {
        if id == Native(SidebarMode::Browse) {
            self.panels.files_confirm = None;
        }
        if id == Native(SidebarMode::Playlist)
            && self.overlays.popover == Some(PopoverKind::PlaybackMode)
        {
            self.dismiss_popover(cx);
        }
        self.dismiss_detached_menu();
        if self
            .detached_window(id, cx)
            .is_some_and(|handle| self.text_inputs.clear_form_in_window(handle.window_id()))
        {
            self.chrome.pending_focus_reconcile = true;
        }
        if let Some(mut p) = self.panels.deck.get(id)
            && p.mode == Placement::Detached
        {
            p.mode = Placement::Docked;
            self.place_panel(id, p, PanelChange::Session, cx);
        }
    }
}

pub(in crate::ui) type PanelWindow = DetachedPanel<WindowShell, PanelKey>;

fn detached_content(
    model: &Entity<WindowShell>,
    id: PanelKey,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    if !shell
        .panels
        .deck
        .get(id)
        .is_some_and(|p| p.mode == Placement::Detached)
    {
        return None;
    }
    let width = f32::from(window.viewport_size().width);
    let body = panel_body(
        model,
        id,
        width,
        f32::from(window.viewport_size().height),
        window,
        cx,
    );
    let child_menu = WindowShell::child_context_menu(model, window, cx);
    let shell = model.read(cx);
    let ui_font = shell.window_theme_fonts().ui;
    let overlay = shell.text_inputs.overlay_focus.clone();
    let focus = shell.focus.clone();
    let show_mode = id == Native(SidebarMode::Playlist)
        && shell.overlays.popover == Some(PopoverKind::PlaybackMode);
    if matches!(id, Native(_)) && window.focused(cx).is_none() {
        focus.focus(window, cx);
    }
    Some(
        div()
            .relative()
            .size_full()
            .bg(ThemeTokens::of(cx).panel)
            .font_family(ui_font)
            .text_color(ThemeTokens::of(cx).text)
            .capture_key_down(model_listener(model, |shell, event, window, cx| {
                shell.capture_document_prompt_key(event, window, cx);
            }))
            .when(matches!(id, Native(_)), |d| {
                d.track_focus(&focus)
                    .child(div().absolute().size(px(0.)).track_focus(&overlay))
                    .on_key_down(model_listener(
                        model,
                        move |s, e: &gpui::KeyDownEvent, w, cx| {
                            let Native(mode) = id else {
                                return;
                            };
                            if s.dismiss_sidebar_menu_key(&e.keystroke.key, w, cx) {
                                cx.stop_propagation();
                                return;
                            }
                            if mode == SidebarMode::Playlist
                                && s.playlist_panel_detached()
                                && s.overlays.popover == Some(PopoverKind::PlaybackMode)
                            {
                                if e.keystroke.key == "escape" {
                                    s.dismiss_popover(cx);
                                    s.reconcile_input_focus(w, cx);
                                    s.notify_ui(cx);
                                } else {
                                    s.handle_popover_key(&e.keystroke.key, w, cx);
                                }
                                cx.stop_propagation();
                                return;
                            }
                            if s.overlays.context_menu.as_ref().is_some_and(|menu| {
                                menu.child == Some(w.window_handle().window_id())
                            }) {
                                if e.keystroke.key == "escape" {
                                    s.overlays.close_menus();
                                    s.reconcile_input_focus(w, cx);
                                    s.notify_ui(cx);
                                } else {
                                    s.handle_context_menu_key(&e.keystroke.key, w, cx);
                                }
                                cx.stop_propagation();
                                return;
                            }
                            if s.text_inputs.is_any_focused(w)
                                || s.has_blocking_overlay()
                                || e.keystroke.modifiers.modified()
                            {
                                return;
                            }
                            s.app.catalog_mut().set_sidebar_mode(mode);
                            s.catalog_ui.sidebar_kb_active = true;
                            if s.handle_sidebar_workspace_key(&e.keystroke.key, w, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
            })
            .on_mouse_move(model_listener(model, |s, e, w, cx| {
                s.handle_text_field_drag_move(e, w, cx);
                s.handle_scrollbar_drag_move(e, cx);
                s.handle_plugin_slider_drag_move(
                    e.position,
                    e.pressed_button == Some(MouseButton::Left),
                    w,
                    cx,
                );
            }))
            .on_mouse_up(
                MouseButton::Left,
                model_listener(model, |s, e: &gpui::MouseUpEvent, w, cx| {
                    if s.handle_text_field_drag_up(e.position, w, cx) {
                        s.notify_ui(cx);
                    }
                    s.finish_scrollbar_drag(cx);
                    s.finish_plugin_slider_drag(Some(e.position), w, cx);
                }),
            )
            .child(body)
            .when(show_mode, |d| {
                d.child(crate::ui::popover::render_popover(
                    model,
                    PopoverKind::PlaybackMode,
                    false,
                    window,
                    cx,
                ))
            })
            .children(child_menu)
            .children(sidebar::files_confirmation(model, window, cx))
            .children(documents::confirmation(model, cx))
            .into_any_element(),
    )
}

pub(in crate::ui) struct Frames {
    pub top: Option<AnyElement>,
    pub bottom: Option<AnyElement>,
    pub left: Option<AnyElement>,
    pub right: Option<AnyElement>,
    pub floating: Vec<AnyElement>,
}
pub(in crate::ui) fn frames(model: &Entity<WindowShell>, window: &Window, cx: &App) -> Frames {
    let shell = model.read(cx);
    let mut frames = Frames {
        top: None,
        bottom: None,
        left: None,
        right: None,
        floating: vec![],
    };
    let t = ThemeTokens::of(cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    for mode in [SidebarMode::Browse, SidebarMode::Playlist] {
        let bounds = shell.panels.bounds(mode);
        if !shell
            .panels
            .deck
            .get(Native(mode))
            .is_some_and(|p| p.mode == Placement::Detached)
        {
            bounds.header.set([0.; 4]);
            bounds.tab.set([0.; 4]);
        }
        bounds.more.set([0.; 4]);
        bounds.detach.set([0.; 4]);
    }
    let (_, rects) = shell.panel_geometry(window, cx);
    for rect in rects {
        let id = rect.key;
        let inner = panel_body(model, id, rect.width, rect.height, window, cx);
        let el = div()
            .relative()
            .flex_none()
            .id(id.element("panel"))
            .child(inner);
        if let Some((x, y)) = rect.overlay {
            frames.floating.push(
                el.absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(rect.width))
                    .h(px(rect.height))
                    .rounded(t.radius_md)
                    .shadow_lg()
                    .into_any_element(),
            );
        } else {
            let side = matches!(rect.edge, Left | Right);
            let el = if side {
                el.w(px(rect.width)).h_full()
            } else {
                el.h(px(rect.height)).w_full()
            };
            *match rect.edge {
                Left => &mut frames.left,
                Right => &mut frames.right,
                Top => &mut frames.top,
                Bottom => &mut frames.bottom,
            } = Some(el.into_any_element());
        }
    }
    if let Some(edge) = shell.panels.drag.as_ref().and_then(|d| d.snap) {
        frames.floating.push(
            div()
                .absolute()
                .bg(gpui::Rgba { a: 0.3, ..t.accent })
                .when(matches!(edge, Left | Right), |d| d.h_full().w(px(110.)))
                .when(matches!(edge, Top | Bottom), |d| d.w_full().h(px(80.)))
                .when(edge == Right, |d| d.right_0())
                .when(edge == Bottom, |d| d.bottom_0())
                .into_any_element(),
        );
    }
    if let Some((plugin, panel)) = &shell.panels.failed_open {
        // An open can fail before the host assigns a mount. Use the manifest
        // position in that case, never invent an id or a plugin-owned widget.
        let spec = shell
            .plugins()
            .list()
            .iter()
            .find(|p| p.id == *plugin)
            .and_then(|p| p.manifest.as_ref())
            .and_then(|manifest| manifest.dock_panels.iter().find(|p| p.id == *panel));
        let edge = spec.map(|p| p.default_edge).unwrap_or_default();
        let loc = shell.ui_locale();
        let label = loc.pick("没能打开面板", "Could not open panel");
        let caption = spec.map_or_else(|| label.to_owned(), |p| format!("{label} · {}", p.title));
        let (pid, name) = (plugin.clone(), panel.clone());
        let retry_id = crate::ui::kit::stable_element_id("panel-retry-open", (&pid, &name));
        frames.floating.push(
            hstack(5.)
                .absolute()
                .occlude()
                .p(px(8.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .max_w_full()
                .border_1()
                .border_color(t.danger)
                .when(edge == Left, |d| d.left(px(6.)))
                .when(edge != Left, |d| d.right(px(6.)))
                .when(edge == Bottom, |d| d.bottom(px(6.)))
                .when(edge != Bottom, |d| d.top(px(6.)))
                .child(
                    ellipsis_text(caption)
                        .text_size(t.text_sm)
                        .text_color(t.text),
                )
                .child(
                    chip_button(retry_id, loc.pick("重试", "Retry"), false, t).on_click(
                        model_listener(model, move |s, _, _, cx| {
                            if s.panels
                                .failed_open
                                .as_ref()
                                .is_some_and(|(p, n)| *p == pid && *n == name)
                            {
                                s.open_panel(&pid, &name, cx);
                            }
                        }),
                    ),
                )
                .child(
                    Button::compact_icon("panel-dismiss-open-error", Icon::Close, t)
                        .tooltip(tip(loc.pick("关闭", "Close"), None))
                        .on_click(model_listener(model, |s, _, _, cx| {
                            s.panels.failed_open = None;
                            s.notify_ui(cx);
                        })),
                )
                .into_any_element(),
        );
    }
    frames
        .floating
        .extend(sidebar::files_confirmation(model, window, cx));
    frames
}

fn split_tabs(tabs: &mut Vec<PanelKey>, selected: PanelKey, budget: f32) -> Vec<PanelKey> {
    let capacity = ((budget / 60.) as usize).max(1);
    let mut overflow = Vec::new();
    let mut remaining = capacity - 1;
    tabs.retain(|&key| {
        if key == selected {
            return true;
        }
        if remaining > 0 {
            remaining -= 1;
            true
        } else {
            overflow.push(key);
            false
        }
    });
    overflow
}

fn panel_body(
    model: &Entity<WindowShell>,
    id: PanelKey,
    width: f32,
    height: f32,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let Some(title) = shell.panel_title(id) else {
        return div().into_any_element();
    };
    let Some(p) = shell.panels.deck.get(id) else {
        return div().into_any_element();
    };
    let detached = p.mode == Placement::Detached;
    let loc = shell.ui_locale();
    if p.collapsed {
        let vertical = width < height && matches!(p.edge, Left | Right);
        let expand = Button::surface(
            id.element("expand"),
            Some(gpui::StyleRefinement::default().bg(t.hover)),
            None,
            t,
        )
        .size_full()
        .flex()
        .items_center()
        .gap(px(6.))
        .p(px(7.))
        .when(vertical, |d| d.flex_col())
        .tooltip(tip(loc.pick("展开侧栏", "Expand Sidebar"), None))
        .child(icon_px(Icon::PanelRight, px(16.), t.text_dim))
        .when(matches!(id, Mounted(_)), |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(if vertical {
                        title
                            .chars()
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        title
                    }),
            )
        })
        .on_click(model_listener(model, move |s, _, _, cx| {
            s.activate_panel(id, cx)
        }));
        let frame = dock_panel(expand, None, None, t);
        return drop_target(frame, model, id).into_any_element();
    }
    let visible = shell.visible_deck();
    let displayed = visible.get(id).unwrap_or(p);
    let mut same = visible
        .entries
        .iter()
        .filter(|(_, l)| l.mode == Placement::Docked && l.edge == displayed.edge)
        .map(|(k, _)| *k)
        .collect::<Vec<_>>();
    same.sort_by_key(|k| k.tab_order());
    let tabbed = same.len() > 1 && displayed.mode == Placement::Docked;
    // One line at every width. Keep the selected tab in the frame, put
    // the other titles in the same menu as the placement actions.
    let budget = (width / t.ui_scale
        - if id == Native(SidebarMode::Playlist) && width >= 276. * t.ui_scale {
            160.
        } else {
            120.
        })
    .max(0.);
    let overflow = if tabbed {
        split_tabs(&mut same, id, budget)
    } else {
        Vec::new()
    };
    let heading = if tabbed {
        let mut tabs = hstack(9.).pl(px(6.)).overflow_hidden();
        for k in same {
            let Some(name) = shell.panel_title(k) else {
                continue;
            };
            let tab = div()
                .min_w_0()
                // The button keeps the press for its click, so start the drag before it.
                .capture_any_mouse_down(model_listener(
                    model,
                    move |s, e: &MouseDownEvent, window, cx| {
                        if e.button == MouseButton::Left {
                            s.leave_directory_search(window, cx);
                            s.begin_panel_drag(k, None, e.position, window, cx);
                        }
                    },
                ))
                .child(
                    Button::surface(
                        k.element("select"),
                        Some(gpui::StyleRefinement::default().bg(t.hover)),
                        None,
                        t,
                    )
                    .h(t.control_h_md + px(8.))
                    .px(px(3.))
                    .min_w_0()
                    .flex()
                    .items_center()
                    .border_b_2()
                    .border_color(if k == id {
                        t.accent
                    } else {
                        gpui::transparent_black().into()
                    })
                    .text_color(if k == id { t.text } else { t.text_dim })
                    .text_size(t.text_sm)
                    .tooltip(tip(name.clone(), None))
                    .stop_mouse_down(MouseButton::Left)
                    .child(ellipsis_text(name))
                    .on_click(model_listener(model, move |s, event, _, cx| {
                        if !matches!(event, gpui::ClickEvent::Mouse(_))
                            || s.panels.pending_click() == Some(k)
                        {
                            s.activate_panel(k, cx);
                        }
                        cx.stop_propagation();
                    })),
                );
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let tab = match k {
                Native(mode) => native::measure(tab, &shell.panels.bounds(mode).tab),
                Mounted(_) => tab,
            };
            let tab = tab.id(k.element("tab"));
            tabs = tabs.child(if k == Native(SidebarMode::Playlist) {
                sidebar::queue_drop_zone(tab, model, t)
            } else {
                drop_target(tab, model, k)
            });
        }
        tabs
    } else {
        div()
            .pl(px(9.))
            .text_color(t.text_dim)
            .child(ellipsis_text(title))
    };
    let mut header = hstack(2.)
        .min_h(t.control_h_md + px(8.))
        .border_b_1()
        .border_color(t.line)
        .flex_none()
        .px(px(4.))
        .text_color(t.text)
        .text_size(t.text_sm)
        .child(heading.flex_1().min_w_0().cursor_pointer().on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |s, e: &MouseDownEvent, window, cx| {
                s.leave_directory_search(window, cx);
                s.begin_panel_drag(id, None, e.position, window, cx);
                cx.stop_propagation();
            }),
        ));
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if let Native(mode) = id {
        header = native::measure(header, &shell.panels.bounds(mode).header);
    }
    // Beside several tabs, document actions get their own row.
    let mut actions = None;
    if let Mounted(mount) = id
        && let Some(doc) = documents::primary(shell, mount)
    {
        let width = (width - 24.).max(1.);
        if tabbed {
            let row = hstack(3.).h(px(30.)).flex_none().px(px(4.)).justify_end();
            actions = Some(documents::document_actions(row, model, doc, width, cx));
        } else {
            header = documents::document_actions(header, model, doc, width, cx);
        }
    }
    match id {
        Native(SidebarMode::Playlist) => {
            header = header.child(sidebar::playlist::mode_control(model, width, cx))
        }
        Native(SidebarMode::Browse) => header = header.children(sidebar::files_controls(model, cx)),
        Mounted(mount) if !detached && documents::fills_panel(&shell.panels.mounts[&mount]) => {
            header = header.child(page::expand_button(model, mount, t));
        }
        _ => {}
    }
    let more = menu::popup(
        model,
        Menu::More(id),
        Button::compact_icon(id.element("place"), Icon::More, t)
            .tooltip(tip(loc.pick("更多", "More"), None)),
        cx,
        || {
            let mut options = vstack(0.);
            for key in overflow {
                if let Some(name) = shell.panel_title(key) {
                    options = options.child(menu::item(key.element("overflow"), name, t).on_click(
                        model_listener(model, move |s, _, _, cx| {
                            s.activate_panel(key, cx);
                        }),
                    ));
                }
            }
            options = match id {
                Native(SidebarMode::Playlist) => {
                    options.child(sidebar::playlist::playlist_options(model, cx))
                }
                Native(SidebarMode::Browse) => options.child(sidebar::files_options(model, cx)),
                Mounted(_) => options,
            };
            let mut bar = hstack(2.)
                .flex_none()
                .p(px(5.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    ellipsis_text(loc.pick("停靠", "Dock"))
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim),
                );
            for (edge, label) in [
                (Left, loc.pick("左", "Left")),
                (Right, loc.pick("右", "Right")),
                (Top, loc.pick("上", "Top")),
                (Bottom, loc.pick("下", "Bottom")),
            ] {
                bar = bar.child(
                    chip_button(
                        format!("edge-{}-{}", id.token(), edge_key(edge)),
                        label,
                        p.mode == Placement::Docked && p.edge == edge,
                        t,
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if detached {
                            s.reattach_panel(id, cx);
                        }
                        s.place_panel(
                            id,
                            PanelLayout {
                                edge,
                                mode: Placement::Docked,
                                ..p
                            },
                            PanelChange::Arrange,
                            cx,
                        );
                    })),
                );
            }
            options = options.child(bar).child(
                menu::item(id.element("float"), loc.pick("浮动", "Float"), t).on_click(
                    model_listener(model, move |s, _, _, cx| {
                        if detached {
                            s.reattach_panel(id, cx);
                        }
                        s.place_panel(
                            id,
                            PanelLayout {
                                mode: Placement::Floating { x: 42., y: 32. },
                                ..p
                            },
                            PanelChange::Session,
                            cx,
                        );
                    }),
                ),
            );
            if !detached {
                let detach = menu::item(
                    id.element("detach"),
                    loc.pick("拆成窗口", "Detach Window"),
                    t,
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.detach_panel(id, cx)
                }));
                #[cfg(any(debug_assertions, feature = "devtools"))]
                let detach = match id {
                    Native(mode) => native::measure(
                        div().flex_none().child(detach),
                        &shell.panels.bounds(mode).detach,
                    )
                    .into_any_element(),
                    Mounted(_) => detach,
                };
                options = options.child(detach).child(
                    menu::item(
                        id.element("collapse"),
                        loc.pick("折叠到边上", "Collapse to Edge"),
                        t,
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.place_panel(
                            id,
                            PanelLayout {
                                mode: Placement::Docked,
                                collapsed: true,
                                ..p
                            },
                            PanelChange::Session,
                            cx,
                        );
                    })),
                );
            }
            options
        },
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let more = match id {
        Native(mode) => native::measure(more, &shell.panels.bounds(mode).more),
        Mounted(_) => more,
    };
    header = header.child(more);
    header = if detached {
        header.child(
            Button::compact_icon(id.element("attach"), Icon::PanelRight, t)
                .tooltip(tip(loc.pick("放回侧栏", "Return to Sidebar"), None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.reattach_panel(id, cx)
                })),
        )
    } else {
        header.child(
            Button::compact_icon(id.element("close"), Icon::Close, t)
                .tooltip(tip(loc.pick("关闭", "Close"), None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.close_panel_key(id, cx)
                })),
        )
    };
    let controls = vstack(0.).flex_none().child(header).children(actions).when(
        shell.panels.failed_detach == Some(id),
        |d| {
            d.child(
                hstack(4.)
                    .px(px(8.))
                    .child(
                        ellipsis_text(loc.pick("没能拆成窗口", "Could not detach panel"))
                            .flex_1()
                            .text_color(t.danger),
                    )
                    .child(
                        chip_button(id.element("retry"), loc.pick("重试", "Retry"), false, t)
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.detach_panel(id, cx)
                            })),
                    ),
            )
        },
    );
    let content = match id {
        Native(mode) => sidebar::render_panel(model, mode, width, height, window, cx),
        Mounted(mount) => {
            plugin_ui::render_panel_contents(model, &shell.panels.mounts[&mount], width, window, cx)
        }
    };
    let resizing_this = shell
        .panels
        .drag
        .as_ref()
        .is_some_and(|d| d.kind == DragKind::Resize && d.id == id);
    let handle = (resizing_this
        || shell
            .panels
            .can_resize(id, &visible, shell.floating_sidebar_open()))
    .then(|| {
        let resize_id = id.element("resize");
        let resize_group = id.element("resize-grip");
        let mut hover_accent = t.accent;
        hover_accent.a *= 0.85;
        let el = div()
            .id(resize_id)
            .group(resize_group.clone())
            .absolute()
            .on_mouse_down(
                MouseButton::Left,
                model_listener(model, move |s, e: &MouseDownEvent, window, cx| {
                    if e.click_count >= 2 {
                        s.reset_panel_layout(id, cx);
                    } else {
                        s.begin_panel_drag(id, Some((width, height)), e.position, window, cx);
                    }
                    cx.stop_propagation();
                }),
            );
        if matches!(p.mode, Placement::Floating { .. }) {
            let corner = div()
                .absolute()
                .bottom(px(1.))
                .right(px(1.))
                .size(px(7.))
                .border_r_1()
                .border_b_1()
                .when(resizing_this, |d| d.border_color(t.accent))
                .when(!resizing_this, |d| {
                    d.border_color(gpui::transparent_black())
                        .group_hover(resize_group, |s| s.border_color(hover_accent))
                });
            el.bottom_0()
                .right_0()
                .size(px(12.))
                .cursor_pointer()
                .child(corner)
        } else {
            let line = div()
                .absolute()
                .when(resizing_this, |d| d.bg(t.accent))
                .when(!resizing_this, |d| {
                    d.group_hover(resize_group, |s| s.bg(hover_accent))
                });
            match p.edge {
                Left => el
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(5.))
                    .cursor_col_resize()
                    .child(line.right_0().top_0().h_full().w(px(1.))),
                Right => el
                    .left_0()
                    .top_0()
                    .h_full()
                    .w(px(5.))
                    .cursor_col_resize()
                    .child(line.left_0().top_0().h_full().w(px(1.))),
                Top => el
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(5.))
                    .cursor_row_resize()
                    .child(line.bottom_0().left_0().w_full().h(px(1.))),
                Bottom => el
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(px(5.))
                    .cursor_row_resize()
                    .child(line.top_0().left_0().w_full().h(px(1.))),
            }
        }
        .into_any_element()
    });
    let frame = dock_panel(controls.into_any_element(), Some(content), handle, t);
    drop_target(frame, model, id).into_any_element()
}

/// Panels occlude the player's own drop target. Files dropped on the playlist join the
/// queue; on any other panel they open like a drop on the picture.
fn drop_target<E: InteractiveElement>(target: E, model: &Entity<WindowShell>, id: PanelKey) -> E {
    let playlist = id == Native(SidebarMode::Playlist);
    target.on_drop(model_listener(
        model,
        move |s, paths: &gpui::ExternalPaths, w, cx| {
            cx.stop_propagation();
            if playlist {
                s.queue_dropped_paths(paths, iris_app::sidebar_pages::QueueDrop::Append, cx);
            } else {
                s.open_dropped_paths(paths, w, cx);
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};
    use iris_core::catalog::SidebarMode::{Browse, Playlist};

    #[test]
    fn compact_tabs_keep_the_active_panel_and_stable_native_order() {
        let active = Mounted(Id(7));
        let mut tabs = vec![
            Native(SidebarMode::Browse),
            active,
            Native(SidebarMode::Playlist),
        ];
        tabs.sort_by_key(|k| k.tab_order());
        assert_eq!(tabs[0], Native(SidebarMode::Playlist));
        assert_eq!(
            split_tabs(&mut tabs, active, 120.),
            [Native(SidebarMode::Browse)]
        );
        assert_eq!(tabs, [Native(SidebarMode::Playlist), active]);
        assert_eq!(
            split_tabs(&mut tabs, active, 40.),
            [Native(SidebarMode::Playlist)]
        );
        assert_eq!(tabs, [active]);
    }

    fn rects(panels: &PanelWorkspace, width: f32) -> Vec<PanelRect<PanelKey>> {
        panels
            .projected_deck()
            .for_viewport(width, 640.)
            .rectangles(width, 604.)
    }

    fn widths(panels: &PanelWorkspace, width: f32) -> [f32; 3] {
        let insets = PanelInsets::from_rects(&rects(panels, width));
        [
            insets.left,
            width - insets.left - insets.right,
            insets.right,
        ]
    }

    fn start_resize(panels: &mut PanelWorkspace, id: PanelKey) {
        let frame = rects(panels, 900.)
            .into_iter()
            .find(|r| r.key == id)
            .unwrap();
        let x = if frame.edge == Left {
            frame.width - 2.
        } else {
            902. - frame.width
        };
        panels.drag = Some(Drag::new(
            id,
            panels.deck.get(id).unwrap(),
            point(px(x), px(180.)),
            Some((frame.width, frame.height)),
            size(px(900.), px(640.)),
            2.,
        ));
    }

    fn move_splitter(panels: &mut PanelWorkspace, dx: f32) {
        let origin = panels.drag.as_ref().unwrap().origin;
        panels.update_drag(
            point(origin.x + px(dx), origin.y),
            size(px(900.), px(640.)),
            2.,
        );
    }

    #[test]
    fn constrained_panel_shrink_then_cancel_keeps_priority_and_preferences() {
        for (id, other, side, dx, initial, preview) in [
            (
                Native(Browse),
                Native(Playlist),
                Left,
                -1.,
                [258., 300., 342.],
                [257., 301., 342.],
            ),
            (
                Native(Playlist),
                Native(Browse),
                Right,
                1.,
                [342., 300., 258.],
                [342., 301., 257.],
            ),
        ] {
            let mut panels = PanelWorkspace::default();
            let opposite = if side == Left { Right } else { Left };
            panels.deck.put(id, PanelLayout::new(side));
            panels.deck.put(other, PanelLayout::new(opposite));
            let committed = panels.deck.entries.clone();
            assert_eq!(widths(&panels, 900.), initial);

            start_resize(&mut panels, id);
            move_splitter(&mut panels, dx);
            let during = widths(&panels, 900.);
            assert_eq!(panels.deck.entries, committed);
            assert!(panels.cancel_drag());
            assert_eq!([during, widths(&panels, 900.)], [preview, initial]);
            assert_eq!(panels.deck.entries, committed);
            assert_eq!(widths(&panels, 1200.), [342., 516., 342.]);

            start_resize(&mut panels, id);
            move_splitter(&mut panels, dx * 20.);
            move_splitter(&mut panels, 0.);
            let visible = rects(&panels, 900.);
            assert!(panels.finish_drag(&visible).is_none());
            assert_eq!(panels.deck.entries, committed);
            assert_eq!(widths(&panels, 1200.), [342., 516., 342.]);
        }
    }

    #[test]
    fn panel_resize_ignores_limits_lost_targets_and_changed_viewports() {
        let mut panels = PanelWorkspace::default();
        let id = Native(Browse);
        panels.deck.put(
            id,
            PanelLayout {
                width: 700.,
                ..PanelLayout::new(Left)
            },
        );
        let committed = panels.deck.entries.clone();

        start_resize(&mut panels, id);
        move_splitter(&mut panels, 30.);
        let visible = rects(&panels, 900.);
        assert_eq!(widths(&panels, 900.), [600., 300., 0.]);
        assert!(panels.finish_drag(&visible).is_none());
        assert_eq!(widths(&panels, 1200.), [700., 500., 0.]);

        for (width, scale) in [(901., 2.), (900., 1.)] {
            start_resize(&mut panels, id);
            move_splitter(&mut panels, -25.);
            panels.update_drag(point(px(500.), px(180.)), size(px(width), px(640.)), scale);
            assert!(panels.drag.is_none());
            assert_eq!(panels.deck.entries, committed);
        }
        start_resize(&mut panels, id);
        move_splitter(&mut panels, -25.);
        panels.deck.entries.clear();
        assert!(rects(&panels, 900.).is_empty());
        assert!(panels.finish_drag(&[]).is_none());
        assert!(panels.deck.entries.is_empty());
    }

    #[test]
    fn floating_resize_preserves_the_preferred_size_on_the_clipped_axis() {
        let id = Native(Browse);
        let mut panels = PanelWorkspace::default();
        for (width, height, dx, dy) in [(1100., 248., 0., 20.), (342., 760., 10., 0.)] {
            let layout = PanelLayout {
                mode: Placement::Floating { x: 0., y: 0. },
                width,
                height,
                ..PanelLayout::new(Left)
            };
            panels.deck.put(id, layout);
            start_resize(&mut panels, id);
            let drag = panels.drag.as_mut().unwrap();
            drag.drag_to(drag.origin + point(px(dx), px(dy)));
            let visible = rects(&panels, 900.);
            let (_, resized, _) = panels.finish_drag(&visible).unwrap();
            assert_eq!((resized.width, resized.height), (width + dx, height + dy));
        }
    }

    #[test]
    fn panel_resize_release_uses_last_pointer_once_for_the_shared_axis() {
        let mut panels = PanelWorkspace::default();
        let id = Native(Browse);
        let tab = Native(Playlist);
        panels.deck.put(tab, PanelLayout::new(Left));
        panels.deck.put(id, PanelLayout::new(Left));
        start_resize(&mut panels, id);
        move_splitter(&mut panels, 20.);
        move_splitter(&mut panels, 12.);
        let visible = rects(&panels, 900.);
        let (key, layout, resize) = panels.finish_drag(&visible).unwrap();
        assert!(resize);
        assert_eq!(key, id);
        assert_eq!((layout.width, layout.height), (354., 248.));
        assert!(panels.finish_drag(&visible).is_none());
        panels.deck.put(key, layout);
        assert!(panels.deck.active(id));
        assert_eq!(panels.deck.get(tab).unwrap().width, 354.);
    }

    #[test]
    fn releasing_a_constrained_splitter_keeps_the_visible_extent_on_either_side() {
        for (edge, opposite, sign, after) in [
            (Left, Right, 1., [257., 601., 342.]),
            (Right, Left, -1., [342., 601., 257.]),
        ] {
            let mut panels = PanelWorkspace::default();
            let id = Native(Browse);
            let opposite_id = Native(Playlist);
            panels.deck.put(id, PanelLayout::new(edge));
            panels.deck.put(opposite_id, PanelLayout::new(opposite));
            let committed = panels.deck.entries.clone();
            let extent = |panels: &PanelWorkspace| {
                rects(panels, 900.)
                    .into_iter()
                    .find(|r| r.key == id)
                    .unwrap()
                    .width
            };
            start_resize(&mut panels, id);
            for (delta, width) in [
                (0., 258.),
                (10., 268.),
                (110., 368.),
                (200., 368.),
                (0., 258.),
            ] {
                move_splitter(&mut panels, sign * delta);
                assert_eq!(extent(&panels), width);
            }
            let visible = rects(&panels, 900.);
            assert!(panels.finish_drag(&visible).is_none());
            assert_eq!(panels.deck.entries, committed);

            start_resize(&mut panels, id);
            move_splitter(&mut panels, -sign);
            assert_eq!(extent(&panels), 257.);
            let visible = rects(&panels, 900.);
            let (key, layout, _) = panels.finish_drag(&visible).unwrap();
            assert_eq!((key, layout.width, layout.height), (id, 257., 248.));
            panels.deck.put(id, layout);
            assert_eq!(extent(&panels), 257.);
            assert_eq!(widths(&panels, 1200.), after);
        }
    }

    #[test]
    fn single_side_and_vertical_splits_follow_the_final_delta_without_axis_leaks() {
        let id = Native(Browse);
        for (edge, w, h, start, delta, expected) in [
            (Left, 600., 640., (300., 640.), (-20., 33.), (280., 400.)),
            (Right, 600., 640., (300., 640.), (20., 33.), (280., 400.)),
            (Top, 900., 520., (900., 348.), (33., -20.), (400., 328.)),
            (Bottom, 900., 520., (900., 348.), (33., 20.), (400., 328.)),
        ] {
            let mut panels = PanelWorkspace::default();
            let p = PanelLayout {
                width: 400.,
                height: 400.,
                ..PanelLayout::new(edge)
            };
            panels.deck.put(id, p);
            let r = panels.deck.rectangles(w, h)[0];
            assert_eq!((r.width, r.height), start);
            let viewport = size(px(w), px(h));
            let origin = point(px(200.), px(200.));
            for steps in [1, 20] {
                panels.drag = Some(Drag::new(id, p, origin, Some(start), viewport, 2.));
                for i in 1..=steps {
                    let t = i as f32 / steps as f32;
                    let pos = origin + point(px(delta.0 * t), px(delta.1 * t));
                    panels.update_drag(pos, viewport, 2.);
                }
                let visible = panels.projected_deck().rectangles(w, h);
                let (_, resized, _) = panels.finish_drag(&visible).unwrap();
                assert_eq!((resized.width, resized.height), expected);
                assert_eq!(panels.deck.get(id), Some(p));
            }
        }
    }

    #[test]
    fn tab_activation_keeps_priority_and_temporary_groups_have_no_resize_target() {
        let mut panels = PanelWorkspace::default();
        let files = Native(Browse);
        let list = Native(Playlist);
        let other = Mounted(Id(5));
        panels.deck.put(files, PanelLayout::new(Left));
        panels.deck.put(list, PanelLayout::new(Left));
        panels.deck.put(other, PanelLayout::new(Right));
        for id in [files, list, files] {
            let visible = panels.projected_deck();
            assert!(panels.select_tab(id, &visible));
            assert!(panels.deck.active(id));
            assert_eq!(widths(&panels, 900.), [258., 300., 342.]);
            assert!(panels.can_resize(id, &panels.deck, false));
            assert!(!panels.can_resize(id, &panels.deck, true));
        }
        let compact = panels.projected_deck().for_viewport(700., 640.);
        assert!(panels.select_tab(files, &compact));
        let switched = panels.projected_deck().for_viewport(700., 640.);
        assert!(switched.active(files));
        assert!(!panels.can_resize(files, &switched, false));
        assert_eq!(panels.deck.get(other), Some(PanelLayout::new(Right)));
        assert_eq!(panels.deck.siblings(files), [list]);
    }

    #[test]
    fn tab_click_survives_root_capture_only_for_the_original_unmoved_press() {
        for (width, height, files, playlist) in [
            (
                480.,
                320.,
                PanelLayout {
                    mode: Placement::Floating { x: 42., y: 32. },
                    ..PanelLayout::new(Left)
                },
                PanelLayout::new(Right),
            ),
            (
                1160.,
                740.,
                PanelLayout::new(Bottom),
                PanelLayout::new(Bottom),
            ),
        ] {
            let mut panels = PanelWorkspace::default();
            let a = Native(Browse);
            let b = Native(Playlist);
            panels.deck.put(b, playlist);
            panels.deck.put(a, files);
            let origin = point(px(90.), px(180.));
            let viewport = size(px(width), px(height));
            let press = || Drag::new(b, playlist, origin, None, viewport, 2.);
            for drift in [0., 8.] {
                panels.drag = Some(press());
                panels.update_drag(origin + point(px(drift), px(0.)), viewport, 2.);
                assert!(panels.release_click());
                assert_eq!(panels.pending_click(), Some(b));
                assert!(!panels.release_click());
                panels.cancel_drag();
                let visible = panels.projected_deck().for_viewport(width, height);
                assert!(panels.select_tab(b, &visible));
                let switched = panels.projected_deck().for_viewport(width, height);
                assert!(switched.active(b));
                assert!(panels.select_tab(a, &switched));
                assert_eq!(panels.deck.entries, [(b, playlist), (a, files)]);
            }
            panels.drag = Some(press());
            panels.update_drag(origin + point(px(9.), px(0.)), viewport, 2.);
            panels.update_drag(origin, viewport, 2.);
            assert!(!panels.release_click());
            assert!(panels.finish_drag(&[]).is_none());
            panels.drag = Some(press());
            panels.cancel_drag();
            assert!(!panels.release_click());
            assert!(panels.pending_click().is_none());
            assert_eq!(panels.deck.entries, [(b, playlist), (a, files)]);
        }
    }

    #[test]
    fn unmount_discards_the_preview_before_any_replacement_receives_input() {
        let mut panels = PanelWorkspace::default();
        let old = Mounted(Id(5));
        let new = Mounted(Id(6));
        panels.deck.put(old, PanelLayout::new(Left));
        panels.deck.put(Native(Browse), PanelLayout::new(Right));
        start_resize(&mut panels, old);
        move_splitter(&mut panels, -10.);
        panels.prune_unmounted();
        assert!(panels.drag.is_none());
        panels.deck.put(new, PanelLayout::new(Left));
        let visible = rects(&panels, 900.);
        assert!(panels.finish_drag(&visible).is_none());
        assert!(panels.deck.get(old).is_none());
        assert_eq!(panels.deck.get(new), Some(PanelLayout::new(Left)));
    }

    #[test]
    fn resizing_and_resetting_a_shared_frame_only_changes_its_own_records() {
        let mut panels = PanelWorkspace::default();
        let files = Native(Browse);
        let list = Native(Playlist);
        let notes = Mounted(Id(7));
        let other = Mounted(Id(8));
        panels.deck.put(files, PanelLayout::new(Left));
        panels.deck.put(list, PanelLayout::new(Left));
        panels.deck.put(
            notes,
            PanelLayout {
                height: 190.,
                ..PanelLayout::new(Left)
            },
        );
        panels.deck.put(other, PanelLayout::new(Right));
        let mut next = panels.deck.clone();
        let edit = PanelLayout {
            width: 257.,
            ..PanelLayout::new(Left)
        };
        let changes = panels.arrange(&mut next, files, edit, PanelChange::Resize);
        assert_eq!(changes.len(), 3);
        for id in [files, list, notes] {
            let saved = next.get(id).unwrap();
            assert!(!saved.follows_default);
            assert_eq!(saved.width, 257.);
            assert_eq!(saved.height, if id == notes { 190. } else { 248. });
            assert!(changes.contains(&(id, Some(saved))));
        }
        assert_eq!(next.get(other), panels.deck.get(other));
        panels.deck = next.clone();
        let default = PanelLayout::new(Left);
        let changes = panels.arrange(&mut next, list, default, PanelChange::Reset);
        assert_eq!(changes.len(), 3);
        for id in [files, list] {
            assert!(changes.contains(&(id, None)));
            assert_eq!(next.get(id), Some(default));
        }
        let note = next.get(notes).unwrap();
        assert!(changes.contains(&(notes, Some(note))));
        assert_eq!(
            (note.width, note.height, note.follows_default),
            (342., 190., false)
        );
        assert_eq!(next.get(other), panels.deck.get(other));
        assert_eq!(panels.deck.get(files).unwrap().width, 257.);
        next = panels.deck.clone();
        let changes = panels.arrange(
            &mut next,
            notes,
            PanelLayout::new(Right),
            PanelChange::Reset,
        );
        assert_eq!(changes, [(notes, None)]);
        for id in [files, list, other] {
            assert_eq!(next.get(id), panels.deck.get(id));
        }
    }
}
