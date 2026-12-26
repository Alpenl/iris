//! Native presentations of the same panel mount. Changing placement never creates
//! a second plugin window, document or editor.
pub(in crate::ui) mod documents;
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use crate::ui::kit::{Button, icon_px, tip};
use crate::ui::sidebar;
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
            Native(SidebarMode::Browse) => (0, 0),
            Native(SidebarMode::Playlist) => (1, 0),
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
    menu: Option<PanelKey>,
    page: page::Page,
    confirm: Option<Id>,
    closing: Option<Id>,
}
pub(in crate::ui) struct Drag {
    id: PanelKey,
    resize: bool,
    origin: Point<Pixels>,
    initial: PanelLayout,
    preview: Option<DockEdge>,
}
fn edge_key(edge: DockEdge) -> &'static str {
    match edge {
        Left => "left",
        Right => "right",
        Top => "top",
        Bottom => "bottom",
    }
}
fn preferences(file: PathBuf, default: PanelLayout) -> Option<(PathBuf, PanelLayout)> {
    let Some(raw) = fs_util::read_regular_utf8_bounded(&file, 256).ok()? else {
        return Some((file, default));
    };
    let mut parts = raw.trim_end_matches('\n').split('\t');
    let name = parts.next()?;
    let edge = EDGES.into_iter().find(|e| edge_key(*e) == name)?;
    let width: f32 = parts.next()?.parse().ok()?;
    let height: f32 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(232.0..=1280.).contains(&width)
        || !(156.0..=960.).contains(&height)
    {
        return None;
    }
    Some((
        file,
        PanelLayout {
            width,
            height,
            follows_default: false,
            ..PanelLayout::new(edge)
        },
    ))
}
fn persist(file: Option<PathBuf>, p: PanelLayout) -> bool {
    let Some((path, _)) = file.and_then(|file| preferences(file, p)) else {
        return false;
    };
    fs_util::create_parent(&path)
        .and_then(|()| {
            fs_util::atomic_write_private(
                &path,
                format!("{}\t{}\t{}\n", edge_key(p.edge), p.width, p.height),
            )
        })
        .is_ok()
}

impl WindowShell {
    pub(in crate::ui) fn open_panel(&mut self, plugin: &str, panel: &str, cx: &mut Context<Self>) {
        if self.plugins().is_safe_mode()
            || self.plugins().window().open_panel(plugin, panel).is_err()
        {
            self.show_error_toast("无法打开面板", cx);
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
        self.place_panel(id, p, false, cx);
    }
    fn place_panel(
        &mut self,
        id: PanelKey,
        mut p: PanelLayout,
        save: bool,
        cx: &mut Context<Self>,
    ) {
        if let Native(mode) = id {
            self.app.catalog_mut().set_sidebar_mode(mode);
        } else if let Mounted(mount) = id
            && !self.panels.mounts.contains_key(&mount)
        {
            return;
        }
        if save {
            p.follows_default = false;
        }
        self.panels.deck.put(id, p);
        // Joining an edge adopts the size of the frame already there.
        let p = self.panels.deck.get(id).unwrap_or(p);
        let ok = !save || persist(self.layout_file(id), p);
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
        if !ok {
            self.show_error_toast("无法保存面板布局，已保留原文件", cx);
        }
        self.drop_hidden_field();
        self.reconcile_note_jobs(cx);
        self.resume_changes(cx);
        self.notify_ui(cx);
    }
    fn drop_hidden_field(&mut self) {
        if let Some(key) = self.text_inputs.active_form_key.as_deref()
            && (key.starts_with("doc:") || key.starts_with("dock:"))
            && !self.panel_key_visible(key)
        {
            self.text_inputs.clear_active_form();
            self.chrome.pending_focus_reconcile = true;
        }
    }
    /// Keep saved siblings in step after their shared frame changed size.
    fn save_frame(&mut self, id: PanelKey, cx: &mut Context<Self>) {
        let mut ok = true;
        for key in self.panels.deck.siblings(id) {
            if let Some(p) = self.panels.deck.get(key).filter(|p| !p.follows_default) {
                ok &= persist(self.layout_file(key), p);
            }
        }
        if !ok {
            self.show_error_toast("无法保存面板布局，已保留原文件", cx);
        }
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
    pub(in crate::ui) fn pointer_in_floating_panel(
        &self,
        pointer: Point<Pixels>,
        window: &Window,
        cx: &App,
    ) -> bool {
        if self.app.active_custom_workbench().is_some() || self.page_open() {
            return false;
        }
        let w = f32::from(window.viewport_size().width);
        let h = f32::from(window.viewport_size().height);
        let t = ThemeTokens::of(cx);
        let docked_tb =
            self.shell_presentation().titlebar == crate::ui::chrome::TitlebarState::Docked;
        let tb_h = f32::from(t.titlebar_h);
        let top_offset = if docked_tb { tb_h } else { 0.0 };
        let available = panel_area_height(h, docked_tb, tb_h);
        let px_x = f32::from(pointer.x);
        let px_y = f32::from(pointer.y);
        self.panel_rectangles(&self.visible_deck(), w, available)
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

    pub(in crate::ui) fn inline_form_tabs_here(&self, window: &Window) -> bool {
        use crate::ui::state::{FormKeyScope, classify_form_key};
        if window.window_handle() == self.window_handle {
            return self.detached_owner(Native(SidebarMode::Browse)).is_none();
        }
        // In a child, Tab comes from the focused field. Only a detached
        // Browse panel can host the inline modal.
        self.text_inputs.form_focused_here(window)
            && self
                .text_inputs
                .active_form_key
                .as_deref()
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
        resize: bool,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.panels.deck.get(id) else {
            return;
        };
        if p.mode == Placement::Detached {
            return;
        }
        self.cancel_all_pointer_drags(cx);
        self.panels.drag = Some(Drag {
            id,
            resize,
            initial: p,
            origin: pos,
            preview: None,
        });
    }
    pub(in crate::ui) fn move_panel_drag(
        &mut self,
        pos: Point<Pixels>,
        window: &Window,
        end: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.panels.drag.take() else {
            return;
        };
        let mut p = drag.initial;
        let delta = pos - drag.origin;
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        let w = f32::from(window.viewport_size().width);
        let h = f32::from(window.viewport_size().height);
        let x = f32::from(pos.x);
        let y = f32::from(pos.y);
        if drag.resize {
            p.resize(dx, dy);
        } else if dx.abs() + dy.abs() > 8. {
            drag.preview = snap_edge(x, y, w, h);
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
            if end && let Some(edge) = drag.preview {
                p.mode = Placement::Docked;
                p.edge = edge;
            }
        }
        if end {
            let changed = p != drag.initial;
            if changed && drag.resize {
                for key in self.panels.deck.siblings(drag.id) {
                    if let Some((_, p)) =
                        self.panels.deck.entries.iter_mut().find(|(k, _)| *k == key)
                    {
                        p.follows_default = false;
                    }
                }
            }
            self.place_panel(drag.id, p, changed, cx);
            if changed && drag.resize {
                self.save_frame(drag.id, cx);
            }
        } else {
            self.panels.deck.put(drag.id, p);
            self.panels.drag = Some(drag);
            self.notify_ui(cx);
        }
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
        p.mode = Placement::Detached;
        p.collapsed = false;
        self.place_panel(id, p, false, cx);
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
                        shell.show_error_toast("无法创建独立窗口", cx);
                    }
                },
            },
            cx,
        );
    }
    fn reattach_panel(&mut self, id: PanelKey, cx: &mut Context<Self>) {
        self.dismiss_detached_menu();
        if self
            .detached_window(id, cx)
            .is_some_and(|handle| self.text_inputs.form_window == Some(handle.window_id()))
        {
            self.text_inputs.form_window = None;
            self.chrome.pending_focus_reconcile = true;
        }
        if let Some(mut p) = self.panels.deck.get(id)
            && p.mode == Placement::Detached
        {
            p.mode = Placement::Docked;
            self.place_panel(id, p, false, cx);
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
            .when(matches!(id, Native(_)), |d| {
                d.track_focus(&focus)
                    .child(div().absolute().size(px(0.)).track_focus(&overlay))
                    .on_key_down(model_listener(
                        model,
                        move |s, e: &gpui::KeyDownEvent, w, cx| {
                            let Native(mode) = id else {
                                return;
                            };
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
            .children(child_menu)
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
    let w = f32::from(window.viewport_size().width);
    let h = f32::from(window.viewport_size().height);
    let t = ThemeTokens::of(cx);
    let title = shell.shell_presentation().titlebar == crate::ui::chrome::TitlebarState::Docked;
    let available = panel_area_height(h, title, t.titlebar_h.into());
    let deck = shell.visible_deck();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    for mode in [SidebarMode::Browse, SidebarMode::Playlist] {
        let bounds = shell.panels.bounds(mode);
        if !deck
            .get(Native(mode))
            .is_some_and(|p| p.mode == Placement::Detached)
        {
            bounds.header.set([0.; 4]);
            bounds.tab.set([0.; 4]);
        }
        bounds.detach.set([0.; 4]);
    }
    for rect in shell.panel_rectangles(&deck, w, available) {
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
    if let Some(edge) = shell.panels.drag.as_ref().and_then(|d| d.preview) {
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
    frames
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
    let collapse = Button::compact_icon(
        id.element("collapse"),
        if p.collapsed { Icon::Plus } else { Icon::Minus },
        t,
    )
    .tooltip(tip(if p.collapsed { "展开" } else { "收起" }, None))
    .on_click(model_listener(model, move |s, _, _, cx| {
        s.place_panel(
            id,
            PanelLayout {
                collapsed: !p.collapsed,
                ..p
            },
            false,
            cx,
        );
    }));
    if p.collapsed {
        let frame = dock_panel(div().child(collapse).into_any_element(), None, None, t);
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
    // Tabs name every panel in the frame, so they replace the title and are its drag handles.
    let heading = if tabbed {
        let mut tabs = hstack(4.).flex_wrap().py(px(5.)).pl(px(2.));
        for k in same {
            let Some(name) = shell.panel_title(k) else {
                continue;
            };
            let tab = div()
                .flex_none()
                // The button keeps the press for its click, so start the drag before it.
                .capture_any_mouse_down(model_listener(
                    model,
                    move |s, e: &MouseDownEvent, window, cx| {
                        if e.button == MouseButton::Left {
                            s.leave_directory_search(window, cx);
                            s.begin_panel_drag(k, false, e.position, cx);
                        }
                    },
                ))
                .child(chip_button(k.element("select"), name, k == id, t).on_click(
                    model_listener(model, move |s, _, _, cx| s.activate_panel(k, cx)),
                ));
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
    let mut header = hstack(3.)
        .min_h(px(34.))
        .flex_none()
        .px(px(4.))
        .text_color(t.text)
        .text_size(t.text_sm)
        .child(heading.flex_1().min_w_0().cursor_pointer().on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |s, e: &MouseDownEvent, window, cx| {
                s.leave_directory_search(window, cx);
                s.begin_panel_drag(id, false, e.position, cx);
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
    if detached {
        header = header.child(
            Button::compact_icon(id.element("attach"), Icon::PanelRight, t)
                .w(px(42.))
                .tooltip(tip("停靠", None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.reattach_panel(id, cx)
                })),
        );
    } else {
        if let Mounted(mount) = id
            && documents::fills_panel(&shell.panels.mounts[&mount])
        {
            header = header.child(page::expand_button(model, mount, t));
        }
        header = header
            .child(
                Button::compact_icon(id.element("place"), Icon::More, t)
                    .w(px(42.))
                    .selected(shell.panels.menu == Some(id))
                    .tooltip(tip("布局", None))
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.panels.menu = if s.panels.menu == Some(id) {
                            None
                        } else {
                            Some(id)
                        };
                        s.notify_ui(cx);
                    })),
            )
            .child(collapse);
    }
    let mut controls = vstack(0.).flex_none().child(
        header.child(
            Button::compact_icon(id.element("close"), Icon::Close, t)
                .tooltip(tip("关闭", None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.close_panel_key(id, cx)
                })),
        ),
    );
    controls = controls.children(actions);
    if shell.panels.menu == Some(id) && !detached {
        let mut bar = hstack(4.).flex_wrap().p(px(6.));
        for (edge, label) in [(Left, "左"), (Right, "右"), (Top, "上"), (Bottom, "下")] {
            bar = bar.child(
                chip_button(
                    format!("edge-{}-{label}", id.token()),
                    label,
                    p.mode == Placement::Docked && p.edge == edge,
                    t,
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.place_panel(
                        id,
                        PanelLayout {
                            edge,
                            mode: Placement::Docked,
                            ..p
                        },
                        true,
                        cx,
                    )
                })),
            );
        }
        let detach =
            chip_button(id.element("detach"), "独立窗口", false, t)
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
            Mounted(_) => detach.into_any_element(),
        };
        controls =
            controls.child(
                bar.child(chip_button(id.element("float"), "浮动", false, t).on_click(
                    model_listener(model, move |s, _, _, cx| {
                        s.place_panel(
                            id,
                            PanelLayout {
                                mode: Placement::Floating { x: 42., y: 32. },
                                ..p
                            },
                            false,
                            cx,
                        )
                    }),
                ))
                .child(detach),
            );
    }
    let content = match id {
        Native(mode) => sidebar::render_panel(model, mode, width, height, window, cx),
        Mounted(mount) => {
            plugin_ui::render_panel_contents(model, &shell.panels.mounts[&mount], width, window, cx)
        }
    };
    let handle = (!detached && displayed == p).then(|| {
        let resize_id = id.element("resize");
        let resize_group = id.element("resize-grip");
        let resizing_this = shell
            .panels
            .drag
            .as_ref()
            .is_some_and(|d| d.resize && d.id == id);
        let mut hover_accent = t.accent;
        hover_accent.a *= 0.85;
        let el = div()
            .id(resize_id)
            .group(resize_group.clone())
            .absolute()
            .on_mouse_down(
                MouseButton::Left,
                model_listener(model, move |s, e: &MouseDownEvent, _, cx| {
                    if e.click_count >= 2 {
                        s.reset_panel_layout(id, cx);
                    } else {
                        s.begin_panel_drag(id, true, e.position, cx);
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
                s.queue_dropped_paths(paths, None, cx);
            } else {
                s.open_dropped_paths(paths, w, cx);
            }
        },
    ))
}
