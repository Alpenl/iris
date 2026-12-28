//! Native catalog panels share the player's deck with plugin panels. The catalog
//! owns list data and keyboard navigation, while the deck owns placement and tabs.
use super::*;
use crate::ui::state::DirectoryPopup;
use iris_core::catalog::SidebarMode::{Browse, Playlist};

#[cfg(any(debug_assertions, feature = "devtools"))]
type RectProbe = Rc<std::cell::Cell<[f32; 4]>>;

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Default)]
pub(super) struct NativeBounds {
    pub(super) header: RectProbe,
    pub(super) tab: RectProbe,
    pub(super) detach: RectProbe,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) fn measure(element: gpui::Div, probe: &RectProbe) -> gpui::Div {
    let probe = probe.clone();
    element.relative().child(
        gpui::canvas(
            move |b, _, _| {
                probe.set([
                    b.origin.x.into(),
                    b.origin.y.into(),
                    b.size.width.into(),
                    b.size.height.into(),
                ])
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full(),
    )
}

impl PanelWorkspace {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn bounds(&self, mode: SidebarMode) -> &NativeBounds {
        &self.native_bounds[usize::from(mode == Playlist)]
    }

    pub(in crate::ui) fn resize_cursor(&self) -> Option<gpui::CursorStyle> {
        let drag = self.drag.as_ref().filter(|d| d.kind == DragKind::Resize)?;
        Some(if matches!(drag.initial.edge, Left | Right) {
            gpui::CursorStyle::ResizeLeftRight
        } else {
            gpui::CursorStyle::ResizeUpDown
        })
    }
    fn any_native(&self) -> bool {
        self.deck
            .entries
            .iter()
            .any(|(k, _)| matches!(k, Native(_)))
    }
}

impl WindowShell {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn debug_native_panels(&self) -> String {
        let deck = self.visible_deck();
        let mut panels = Vec::new();
        for (key, layout) in &deck.entries {
            let Native(mode) = key else { continue };
            let placement = match layout.mode {
                Placement::Docked => "dock",
                Placement::Floating { .. } => "float",
                Placement::Detached => "window",
            };
            let bounds = self.panels.bounds(*mode);
            panels.push(format!(
                r#"{{"panel":"{}","mode":"{placement}","edge":"{}","width":{},"height":{},"collapsed":{},"active":{},"header":{:?},"tab":{:?},"detach":{:?}}}"#,
                key.token(), edge_key(layout.edge), layout.width, layout.height,
                layout.collapsed, deck.active(*key), bounds.header.get(), bounds.tab.get(), bounds.detach.get()
            ));
        }
        panels.join(",")
    }

    pub(super) fn panel_title(&self, key: PanelKey) -> Option<String> {
        let loc = self.ui_locale();
        Some(match key {
            Native(Browse) => loc.pick("文件目录", "Files").into(),
            Native(Playlist) => {
                let label = loc.pick("播放列表", "Playlist");
                let count = self.catalog().queue().len();
                if count == 0 {
                    label.into()
                } else {
                    format!("{label} · {count}")
                }
            }
            Mounted(id) => self.panels.mounts.get(&id)?.spec.title.clone(),
        })
    }
    pub(super) fn layout_file(&self, key: PanelKey) -> Option<PathBuf> {
        match key {
            Mounted(id) => self.panels.mounts.get(&id)?.layout_file.clone(),
            Native(_) => Some(
                fs_util::data_dir()?
                    .join("panel-layout")
                    .join(format!("{}.tsv", key.token())),
            ),
        }
    }
    fn native_default(&self) -> PanelLayout {
        let edge = match self.settings().directory_side {
            Side::Left => Left,
            Side::Right => Right,
        };
        PanelLayout {
            width: self
                .effective_sidebar_width_for(self.chrome.last_viewport_w, false)
                .clamp(232., 1280.),
            height: 300.,
            ..PanelLayout::new(edge)
        }
    }
    fn default_layout(&self, key: PanelKey) -> Option<PanelLayout> {
        Some(match key {
            Native(_) => self.native_default(),
            Mounted(id) => PanelLayout::new(self.panels.mounts.get(&id)?.spec.default_edge),
        })
    }
    pub(super) fn reset_panel_layout(&mut self, key: PanelKey, cx: &mut Context<Self>) {
        if self.page_open()
            || !self
                .panels
                .can_resize(key, &self.visible_deck(), self.floating_sidebar_open())
        {
            return;
        }
        let Some(default) = self.default_layout(key) else {
            return;
        };
        self.place_panel(key, default, PanelChange::Reset, cx);
    }
    pub(super) fn initial_layout(&self, key: PanelKey) -> Option<PanelLayout> {
        let default = self.default_layout(key)?;
        Some(
            self.layout_file(key)
                .and_then(|path| preferences::load(&path))
                .unwrap_or(default),
        )
    }

    /// Open the two original tabs on first use. Closing one tab does not
    /// remount it on every redraw. The palette can explicitly reopen either.
    pub(in crate::ui) fn sync_native_panels(&mut self) {
        if self.app.active_custom_workbench().is_some() {
            return;
        }
        // Hiding the group in the player must not unmount an independent
        // window or lose a floating position. Only the close action removes a key.
        if !self.settings().directory_open && !self.overlays.dir_popup.is_open() {
            return;
        }
        if self.panels.drag.is_none() {
            let default = self.native_default();
            let deck = &mut self.panels.deck;
            let docked = |p: &PanelLayout| p.mode == Placement::Docked && p.edge == default.edge;
            // A default tab follows the explicit size of a shared frame.
            let width = deck
                .entries
                .iter()
                .find(|(_, p)| docked(p) && !p.follows_default)
                .map_or(default.width, |(_, p)| p.width);
            let mut follows = false;
            for (_, p) in deck
                .entries
                .iter_mut()
                .filter(|(k, p)| matches!(k, Native(_)) && p.follows_default)
            {
                p.edge = default.edge;
                p.width = default.width;
                follows |= docked(p);
            }
            if follows {
                for (_, p) in deck.entries.iter_mut().filter(|(_, p)| docked(p)) {
                    p.width = width;
                }
            }
        }
        if !self.panels.any_native() {
            let mode = self.catalog().sidebar_mode();
            for key in [Native(mode.cycled()), Native(mode)] {
                if let Some(layout) = self.initial_layout(key) {
                    self.panels.deck.restore(key, layout);
                }
            }
        }
    }
    pub(in crate::ui) fn focus_native_panel(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        self.sync_native_panels();
        if self.settings().directory_open || self.overlays.dir_popup.is_open() {
            self.activate_panel(Native(mode), cx);
        }
    }
    pub(super) fn dismiss_detached_menu(&mut self) {
        if self
            .overlays
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.child.is_some())
        {
            self.overlays.close_menus();
            self.chrome.pending_focus_reconcile = true;
        }
    }
    pub(super) fn close_panel_key(&mut self, key: PanelKey, cx: &mut Context<Self>) {
        if self.is_portrait_window()
            && !self.is_fullscreen()
            && self
                .panels
                .deck
                .get(key)
                .is_some_and(|p| p.mode != Placement::Detached)
        {
            self.panels.portrait_panel = None;
            self.overlays.dir_popup = crate::ui::state::DirectoryPopup::Hidden;
            self.on_sidebar_hidden(None, cx);
            self.notify_ui(cx);
            return;
        }
        let mode = match key {
            Mounted(id) => return self.request_panel_close(id, cx),
            Native(mode) => mode,
        };
        self.dismiss_detached_menu();
        self.cancel_panel_drag();
        if self
            .detached_window(key, cx)
            .is_some_and(|handle| self.text_inputs.clear_form_in_window(handle.window_id()))
        {
            self.chrome.pending_focus_reconcile = true;
        }
        self.panels.deck.entries.retain(|(k, _)| *k != key);
        self.panels.menu = None;
        if mode == Browse {
            self.on_sidebar_hidden(None, cx);
        }
        if self.panels.any_native() {
            self.app.catalog_mut().set_sidebar_mode(mode.cycled());
        } else {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            if let Some(wb) = self.app.workbench_mut().set_docked_directory_open(false) {
                self.apply_workbench_changes(wb, None, cx);
            }
            self.catalog_ui.sidebar_kb_active = false;
        }
        self.sync_view_timer(cx);
        self.broadcast_workspace_changed_now(None, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn native_panel_visible(&self, mode: SidebarMode) -> bool {
        let deck = self.visible_deck();
        deck.active(Native(mode))
    }
    /// Whether a dropped file can reach the playlist without leaving the player.
    pub(in crate::ui) fn playlist_drop_visible(&self) -> bool {
        self.visible_deck()
            .get(Native(Playlist))
            .is_some_and(|p| p.mode != Placement::Detached && !p.collapsed)
    }
    pub(in crate::ui) fn browse_panel_width(&self, w: f32) -> Option<f32> {
        let deck = self.visible_deck();
        if deck.get(Native(Browse))?.mode == Placement::Detached {
            return Some(w);
        }
        self.panel_rectangles(&deck, w, self.chrome.last_viewport_h)
            .iter()
            .find(|r| r.key == Native(Browse))
            .map(|r| r.width)
    }
    pub(super) fn visible_deck(&self) -> PanelDeck<PanelKey> {
        let deck = self.available_panels();
        if self.floating_sidebar_open() || self.is_portrait_window() {
            deck
        } else {
            deck.for_viewport(self.chrome.last_viewport_w, self.chrome.last_viewport_h)
        }
    }
    pub(super) fn available_panels(&self) -> PanelDeck<PanelKey> {
        let mut deck = self.panels.projected_deck();
        if self.page_open() {
            // The page covers every docked and floating panel. Separate windows stay open.
            deck.entries.retain(|(key, p)| {
                p.mode == Placement::Detached || self.panels.page.shows(*key) == Some(true)
            });
            for (_, p) in &mut deck.entries {
                if p.mode != Placement::Detached {
                    p.mode = Placement::Docked;
                    p.collapsed = false;
                }
            }
            return deck;
        }
        let portrait = self.is_portrait_window() && !self.is_fullscreen();
        let main =
            !portrait && !self.is_fullscreen() && self.app.active_custom_workbench().is_none();
        deck.entries.retain(|(key, p)| match key {
            Mounted(id) => {
                (main
                    || p.mode == Placement::Detached
                    || (portrait
                        && self.panels.portrait_panel == Some(*id)
                        && !self.overlays.dir_popup.is_open()))
                    && self.panels.mounts.get(id).is_some_and(|m| m.visible(self))
            }
            Native(_) => {
                p.mode == Placement::Detached
                    || (main && self.settings().directory_open)
                    || self.overlays.dir_popup.is_open()
            }
        });
        if portrait {
            for (key, layout) in &mut deck.entries {
                if layout.mode != Placement::Detached {
                    layout.mode = Placement::Docked;
                    layout.edge = Bottom;
                    layout.collapsed = false;
                    layout.height = self.chrome.last_viewport_h
                        * match key {
                            Mounted(_) => 0.4,
                            Native(_) => 0.6,
                        };
                }
            }
            return deck;
        }
        if self.floating_sidebar_open() {
            let edge = if self.sidebar_is_bottom_drawer() {
                Bottom
            } else {
                self.native_default().edge
            };
            for (key, p) in &mut deck.entries {
                if matches!(key, Native(_)) && p.mode == Placement::Docked {
                    p.edge = edge;
                }
            }
        }
        deck
    }
    pub(super) fn sidebar_overlays_video(&self) -> bool {
        self.floating_sidebar_open() && (!self.is_portrait_window() || self.is_fullscreen())
    }
    pub(super) fn panel_rectangles(
        &self,
        deck: &PanelDeck<PanelKey>,
        w: f32,
        h: f32,
    ) -> Vec<PanelRect<PanelKey>> {
        // Edge-hover and fullscreen requests are temporary. They never replace
        // the persistent edge or preferred size of either panel.
        if !self.sidebar_overlays_video() {
            return deck.rectangles(w, h);
        }
        let mut transient = deck.clone();
        transient.entries.retain(|(k, _)| matches!(k, Mounted(_)));
        let mut rects = transient.rectangles(w, h);
        for mut rect in deck
            .rectangles(w, h)
            .into_iter()
            .filter(|r| matches!(r.key, Native(_)))
        {
            if deck
                .get(rect.key)
                .is_some_and(|p| p.mode != Placement::Docked)
            {
                rects.push(rect);
                continue;
            }
            if self.sidebar_is_bottom_drawer() {
                rect.width = w;
                rect.height = iris_app::compute_bottom_drawer_height(h);
                rect.overlay = Some((0., h - rect.height));
            } else {
                rect.width = self.effective_sidebar_width_for(w, true).min(w);
                rect.height = h;
                rect.overlay = Some((
                    if self.settings().directory_side == Side::Left {
                        0.
                    } else {
                        w - rect.width
                    },
                    0.,
                ));
            }
            rects.push(rect);
        }
        rects
    }
    pub(in crate::ui) fn cancel_panel_drag(&mut self) -> bool {
        self.panels.cancel_drag()
    }
}
