//! Viewport: pure UI surface state (`VideoSurface`, `VideoRect` bounds probe,
//! `ImageView`, pointer zoom/pan & frameless drag origins), HUD overlays, and
//! floating chrome slots.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Context, CursorStyle, Div, Entity, InteractiveElement, IntoElement, KeyContext,
    MouseButton, MouseDownEvent, NavigationDirection, ParentElement, Pixels, Point, ScrollEvent,
    Styled, Window, canvas, div, prelude::FluentBuilder, px,
};
use iris_core::geometry::ImageView;
use iris_core::input::{self, InputContext, PointerCommand, PointerInput};
use iris_core::library::Kind;
use iris_core::settings::Side;

use super::chrome::FloatingDockGeometry;
use super::context_menu::{ContextMenu, ContextTarget};
use super::kit::ellipsis_text;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};
use crate::video::VideoSurface;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct VideoRect(pub(super) [f64; 4]);

impl VideoRect {
    pub(super) fn contains_point(self, point: Point<Pixels>) -> bool {
        let [x, y] = self.local_position(point);
        (0.0..self.0[2]).contains(&x) && (0.0..self.0[3]).contains(&y)
    }

    fn local_position(self, point: Point<Pixels>) -> [f64; 2] {
        [
            f64::from(f32::from(point.x)) - self.0[0],
            f64::from(f32::from(point.y)) - self.0[1],
        ]
    }

    // Window-level pinch events are handled globally on the root canvas so keyboard
    // shortcuts never suppress hit-testing, bypassing controls that stop wheel propagation.
    fn accepts_photo_pinch(
        self,
        point: Point<Pixels>,
        top_inset: f64,
        probes: &super::chrome::LayoutProbes,
    ) -> bool {
        let [x, y] = self.local_position(point);
        (0.0..self.0[2]).contains(&x)
            && (top_inset..self.0[3]).contains(&y)
            && ![
                probes.dock_bounds.get(),
                probes.filmstrip_bounds.get(),
                probes.info_bounds.get(),
            ]
            .into_iter()
            .flatten()
            .any(|bounds| bounds.contains(&point))
    }
}

fn format_photo_zoom(scale: Option<f64>) -> String {
    match scale {
        Some(s) if s < 0.01 => "<1%".into(),
        Some(s) if (s * 100.).round() == 100. && !ImageView::is_actual_scale(s) => "≈100%".into(),
        Some(s) => format!("{:.0}%", s * 100.),
        None => "—".into(),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct SurfaceProbeState {
    rect: Option<VideoRect>,
    window_size: Option<[f64; 2]>,
    scale: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SurfaceProbeDelta {
    rect_changed: bool,
    window_size_changed: bool,
    scale_changed: bool,
}

impl SurfaceProbeDelta {
    const fn frame_changed(self) -> bool {
        self.rect_changed || self.window_size_changed
    }

    const fn any(self) -> bool {
        self.frame_changed() || self.scale_changed
    }
}

/// Computes whether the native video surface needs a scale or frame update.
///
/// Tracks `window_size` alongside `VideoRect` so a window resize that leaves
/// GPUI's video rect unchanged (e.g. toggling a right-docked sidebar with
/// `fit_window_to_video` enabled, or changing bottom-bar height in non-flipped
/// AppKit coordinates) still re-applies `VideoSurface::set_frame`.
fn probe_surface_delta(
    prev: SurfaceProbeState,
    rect: VideoRect,
    window_size: [f64; 2],
    scale: f64,
) -> (SurfaceProbeState, SurfaceProbeDelta) {
    // GPUI normally supplies finite bounds, but a transient invalid layout must never reach
    // the native surface. Windows keeps the raw rectangle and would otherwise propagate NaN or
    // infinity into DComp geometry. Preserve the last accepted rectangle until a valid frame
    // arrives, while still allowing finite zero-sized bounds to hide the surface during layout.
    let rect_valid =
        rect.0.iter().all(|value| value.is_finite()) && rect.0[2] >= 0.0 && rect.0[3] >= 0.0;
    let rect_changed = rect_valid && prev.rect != Some(rect);
    let window_size_changed = window_size[0].is_finite()
        && window_size[1].is_finite()
        && window_size[0] >= 0.0
        && window_size[1] >= 0.0
        && prev.window_size != Some(window_size);
    let scale_changed = scale.is_finite() && scale > 0. && prev.scale != Some(scale);
    let next = SurfaceProbeState {
        rect: if rect_changed { Some(rect) } else { prev.rect },
        window_size: if window_size_changed {
            Some(window_size)
        } else {
            prev.window_size
        },
        scale: if scale_changed {
            Some(scale)
        } else {
            prev.scale
        },
    };
    (
        next,
        SurfaceProbeDelta {
            rect_changed,
            window_size_changed,
            scale_changed,
        },
    )
}

#[cfg(test)]
pub(in crate::ui) fn build_viewport_key_context(
    has_blocking_overlay: bool,
    dir_popup_open: bool,
    text_input_focused: bool,
    kind: Option<Kind>,
    zoomed: bool,
) -> KeyContext {
    build_viewport_key_context_with_sidebar_nav(
        has_blocking_overlay,
        dir_popup_open,
        false,
        text_input_focused,
        kind,
        zoomed,
    )
}

#[cfg(test)]
pub(in crate::ui) fn build_viewport_key_context_with_sidebar_nav(
    has_blocking_overlay: bool,
    dir_popup_open: bool,
    sidebar_nav_active: bool,
    text_input_focused: bool,
    kind: Option<Kind>,
    zoomed: bool,
) -> KeyContext {
    build_viewport_key_context_with_sidebar_modes(
        has_blocking_overlay,
        dir_popup_open,
        sidebar_nav_active,
        false,
        text_input_focused,
        kind,
        zoomed,
    )
}

pub(in crate::ui) fn build_viewport_key_context_with_sidebar_modes(
    has_blocking_overlay: bool,
    dir_popup_open: bool,
    sidebar_nav_active: bool,
    sidebar_grid_nav_active: bool,
    text_input_focused: bool,
    kind: Option<Kind>,
    zoomed: bool,
) -> KeyContext {
    let mut kc = KeyContext::default();
    if has_blocking_overlay || text_input_focused {
        kc.add("Overlay");
    } else if dir_popup_open {
        kc.add("Overlay");
        if sidebar_nav_active {
            kc.add("SidebarNav");
            if sidebar_grid_nav_active {
                kc.add("SidebarGridNav");
            }
        }
    } else {
        kc.add("Viewport");
        kc.set(
            "media",
            match kind {
                Some(Kind::Photo) => "image",
                Some(Kind::Video) => "video",
                Some(Kind::Audio) => "audio",
                None => "none",
            },
        );
        if zoomed {
            kc.add("zoomed");
        }
        if sidebar_nav_active {
            kc.add("SidebarNav");
            if sidebar_grid_nav_active {
                kc.add("SidebarGridNav");
            }
        }
    }
    kc
}

/// Window-owned native surface, pixel bounds probe, and pointer gesture origins.
///
/// Playback session state and `load_generation` belong exclusively to [`iris_app::PlaybackController`],
/// and native teardown order (`VideoSurface` dropped BEFORE `Session::shutdown()`) is enforced by
/// [`WindowShell::shutdown`].
pub(in crate::ui) struct Viewport {
    pub(super) video: Rc<RefCell<Option<VideoSurface>>>,
    pub(super) rect: Rc<Cell<Option<VideoRect>>>,
    /// Height of the `render_viewport` layout box, captured by its outer bounds probe.
    /// This is distinct from `Window::viewport_size()`, which includes a docked titlebar
    /// and therefore cannot anchor the floating dock in the correct coordinate space.
    pub(super) layout_height: Rc<Cell<Option<f32>>>,
    pub(super) window_size: Rc<Cell<Option<[f64; 2]>>>,
    pub(super) scale: Rc<Cell<Option<f64>>>,
    pub(super) workbench_hidden: Rc<Cell<bool>>,
    pub(super) image: ImageView,
    pub(super) drag_origin: Option<Point<Pixels>>,
    pub(super) pending_win_drag_origin: Option<Point<Pixels>>,
    pub(super) pending_click_origin: Option<Point<Pixels>>,
}

impl Viewport {
    pub(super) fn new(video: Option<VideoSurface>) -> Self {
        Self {
            video: Rc::new(RefCell::new(video)),
            rect: Rc::new(Cell::new(None)),
            layout_height: Rc::new(Cell::new(None)),
            window_size: Rc::new(Cell::new(None)),
            scale: Rc::new(Cell::new(None)),
            workbench_hidden: Rc::new(Cell::new(false)),
            image: ImageView::default(),
            drag_origin: None,
            pending_win_drag_origin: None,
            pending_click_origin: None,
        }
    }

    pub(in crate::ui) fn is_hidden_for_workbench(&self) -> bool {
        self.workbench_hidden.get()
    }

    /// Hides or reveals the window's single native video surface when a custom declarative
    /// workbench switches between non-player pages and player pages WITHOUT unloading media.
    pub(in crate::ui) fn set_hidden_for_workbench(&mut self, hidden: bool) {
        if self.workbench_hidden.get() == hidden {
            return;
        }
        self.workbench_hidden.set(hidden);
        self.rect.set(None);
        self.layout_height.set(None);
        if hidden && let Some(v) = self.video.borrow_mut().as_mut() {
            v.set_frame(0.0, 0.0, 0.0, 0.0);
        }
    }

    /// A rejected replacement may leave the current source playing. End its
    /// gesture, but keep the view while that source can still be displayed.
    pub(super) fn finish_failed_open(&mut self, keep_visual: bool) -> bool {
        self.drag_origin = None;
        self.pending_win_drag_origin = None;
        self.pending_click_origin = None;
        let had_transform = self.image.zoom != 0. || self.image.pan != [0., 0.];
        if !keep_visual {
            self.image.reset();
        }
        had_transform
    }

    pub(super) fn take_video_surface(&self) -> Option<VideoSurface> {
        self.video.borrow_mut().take()
    }
}

impl WindowShell {
    /// The surface focus handle carries the same bindings with or without a video slot.
    pub(super) fn surface_key_context(&self, window: &Window) -> KeyContext {
        let gallery = self.gallery_open();
        let mut context = build_viewport_key_context_with_sidebar_modes(
            self.has_blocking_overlay(),
            self.overlays.dir_popup.is_open() || gallery,
            self.sidebar_kb_nav_active(),
            self.sidebar_grid_nav_active(),
            self.text_inputs.is_any_focused(window),
            if self.photo_open_failed() && !self.media_load_pending() {
                Some(Kind::Photo)
            } else {
                self.playback_view().kind()
            },
            self.active().image.zoomed(),
        );
        if gallery {
            context.add("PhotoGallery");
        }
        context
    }

    pub(super) fn image_geometry(&self) -> ([f64; 2], [f64; 2]) {
        let rect = self.active().rect.get().map(|r| r.0).unwrap_or([0.; 4]);
        let (w, h) = self.playback_view().display_size();
        let width = if self.photos.comparing() {
            rect[2] * 0.5
        } else {
            rect[2]
        };
        ([width, rect[3]], [w as f64, h as f64])
    }

    pub(super) fn image_geometry_ready(&self) -> bool {
        let (viewport, media) = self.image_geometry();
        viewport
            .into_iter()
            .chain(media)
            .all(|v| v.is_finite() && v > 0.)
    }

    pub(super) fn photo_backing_scale(&self) -> f64 {
        // Use the same prepaint sample as the viewport rect while moving between displays.
        self.active()
            .scale
            .get()
            .unwrap_or_else(|| self.chrome.geometry.last_scale())
    }

    pub(super) fn photo_pixel_scale(&self, scale_factor: f64) -> Option<f64> {
        let (viewport, media) = self.image_geometry();
        let scale = self
            .active()
            .image
            .pixel_scale(viewport, media, scale_factor);
        (scale.is_finite() && scale > 0.).then_some(scale)
    }

    pub(super) fn photo_zoom_label(&self, scale_factor: f64) -> String {
        format_photo_zoom(self.photo_pixel_scale(scale_factor))
    }

    pub(super) fn photo_view_at_scale(&self, scale: f64) -> Option<ImageView> {
        if self.playback_view().kind() != Some(Kind::Photo) {
            return None;
        }
        let (viewport, media) = self.image_geometry();
        self.active()
            .image
            .with_photo_scale(scale, viewport, media, self.photo_backing_scale())
    }

    pub(super) fn photo_fits_window(&self) -> bool {
        !self.active().image.zoomed()
    }

    pub(super) fn photo_view_at_width(&self) -> Option<ImageView> {
        if self.gallery_open() || self.photo_open_failed() || !self.photo_ready() {
            return None;
        }
        let (viewport, media) = self.image_geometry();
        ImageView::fit_photo_width(viewport, media)
    }

    pub(super) fn photo_at_actual_size(&self, scale_factor: f64) -> bool {
        let (viewport, media) = self.image_geometry();
        !self.photo_fits_window()
            && !self.active().image.fits_width()
            && self
                .active()
                .image
                .is_actual_size(viewport, media, scale_factor)
    }

    pub(super) fn photo_zoom_edges(&self, scale_factor: f64) -> (bool, bool) {
        let (viewport, media) = self.image_geometry();
        let [min, max] = ImageView::photo_zoom_limits(viewport, media, scale_factor);
        let zoom = self.active().image.zoom;
        (zoom <= min, zoom >= max)
    }

    pub(super) fn photo_pinch_allowed(&self, point: Point<Pixels>, cx: &App) -> bool {
        let top = if self.show_overlay_titlebar() {
            f64::from(f32::from(ThemeTokens::of(cx).titlebar_h))
        } else {
            0.
        };
        self.active()
            .rect
            .get()
            .is_some_and(|rect| rect.accepts_photo_pinch(point, top, &self.chrome.probes))
    }

    pub(super) fn image_can_pan(&self) -> bool {
        let (viewport, media) = self.image_geometry();
        if !self.image_geometry_ready() {
            return false;
        }
        let [width, height] = self.active().image.displayed(viewport, media);
        width > viewport[0] + 0.5 || height > viewport[1] + 0.5
    }

    pub(super) fn apply_image_change(&mut self, previous: ImageView, cx: &mut Context<Self>) {
        let current = self.active().image;
        if (current.zoom, current.pan) != (previous.zoom, previous.pan) {
            self.apply_image_view(cx);
        } else if previous != current {
            // Fit and 1:1 can coincide, in which case only the selected control changes.
            self.notify_ui(cx);
        }
    }

    pub(super) fn apply_image_view(&mut self, cx: &mut Context<Self>) {
        self.sync_native_photo(cx);
        let (zoom, pan) = (self.active().image.zoom, self.active().image.pan);
        if let Err(e) = self.app.playback_mut().transform_view(zoom, pan) {
            log::warn!("image transform failed: {e:#}");
            let loc = self.ui_locale();
            self.show_error_toast(
                loc.pick("画面缩放或平移失败", "Failed to zoom or pan view"),
                cx,
            );
        }
        self.notify_ui(cx);
    }

    fn photo_pointer(&self, point: Point<Pixels>) -> Option<[f64; 2]> {
        let rect = self.active().rect.get()?;
        let mut local = rect.local_position(point);
        if self.photos.comparing() && local[0] >= rect.0[2] * 0.5 {
            local[0] -= rect.0[2] * 0.5;
        }
        Some(local)
    }

    pub(super) fn zoom_at(
        &mut self,
        delta: f64,
        point: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if !self.image_geometry_ready() {
            return;
        }
        let (viewport, media) = self.image_geometry();
        let pt = point
            .and_then(|p| self.photo_pointer(p))
            .unwrap_or([viewport[0] / 2., viewport[1] / 2.]);
        let previous = self.active().image;
        if self.playback_view().kind() == Some(Kind::Photo) {
            let scale = self.photo_backing_scale();
            self.active_mut()
                .image
                .zoom_photo_at(delta, pt, viewport, media, scale);
        } else {
            self.active_mut().image.zoom_at(delta, pt, viewport, media);
        }
        self.apply_image_change(previous, cx);
    }

    pub(super) fn toggle_image_size_at(
        &mut self,
        point: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.image_geometry_ready() {
            return;
        }
        let (viewport, media) = self.image_geometry();
        let pointer = point.and_then(|p| self.photo_pointer(p));
        let previous = self.active().image;
        self.active_mut().image.toggle_actual_size_at(
            pointer,
            viewport,
            media,
            f64::from(window.scale_factor()),
        );
        self.apply_image_change(previous, cx);
    }

    pub(super) fn input_context(&self) -> InputContext {
        let s = self.settings();
        InputContext {
            media: self.playback_view().kind(),
            zoomed: self.image_can_pan(),
            overlay: self.has_blocking_overlay() || self.overlays.dir_popup.is_open(),
            video_wheel: s.video_wheel,
            ctrl_wheel: s.ctrl_wheel,
            shift_wheel: s.shift_wheel,
            middle_click: s.middle_click,
            video_double_click: s.video_double_click,
            side_buttons: s.side_buttons,
            single_click_pause: s.single_click_pause,
            photo_double_click_actual: s.photo_double_click_actual,
        }
    }

    fn execute_pointer_command(
        &mut self,
        cmd: PointerCommand,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            PointerCommand::CloseOverlay => self.close_overlays(cx),
            PointerCommand::TogglePlayback => {
                self.dispatch_action_id("toggle_pause", window, cx);
            }
            PointerCommand::ToggleFullscreen => {
                self.dispatch_action_id("toggle_fullscreen", window, cx);
            }
            PointerCommand::ToggleMute => {
                self.dispatch_action_id("toggle_mute", window, cx);
            }
            PointerCommand::ToggleAlwaysOnTop => {
                self.dispatch_action_id("toggle_always_on_top", window, cx);
            }
            PointerCommand::OpenPalette => {
                self.dispatch_action_id("open_palette", window, cx);
            }
            PointerCommand::OpenFile => {
                self.dispatch_action_id("open_file", window, cx);
            }
            PointerCommand::OpenPrevMedia => self.step(-1, true, cx),
            PointerCommand::OpenNextMedia => self.step(1, true, cx),
            PointerCommand::ToggleActualAtCursor => {
                self.toggle_image_size_at(Some(pos), window, cx);
            }
            PointerCommand::SeekStep(dir) => {
                let out = self.app.seek_relative_step(dir >= 0.);
                self.apply_playback_action(out, cx);
            }
            PointerCommand::SpeedStep(dir) => {
                let out = self.app.playback_mut().step_speed(dir as isize);
                self.apply_playback_action(out, cx);
            }
            PointerCommand::VolumeBy(delta) => self.adjust_volume_by(delta, cx),
            PointerCommand::Zoom(delta) => self.zoom_at(delta, Some(pos), cx),
            PointerCommand::BeginPan => {
                self.active_mut().drag_origin = Some(pos);
                self.notify_ui(cx);
            }
        }
    }

    fn on_viewport_wheel(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let raw_y = f32::from(ev.delta.pixel_delta(px(20.)).y) as f64;
        if !raw_y.is_finite() || ev.touch_phase == gpui::TouchPhase::Cancelled {
            self.chrome.scrub.clear_wheel();
            return;
        }
        if raw_y == 0. {
            if ev.touch_phase != gpui::TouchPhase::Moved {
                self.chrome.scrub.clear_wheel();
            }
            return;
        }
        let ctrl = ev.modifiers.control || ev.modifiers.platform;
        let shift = ev.modifiers.shift;
        match input::resolve_pointer_input(
            PointerInput::Wheel {
                delta: raw_y / 240.,
                ctrl,
                shift,
            },
            self.input_context(),
        ) {
            // Only the plain photo wheel scrolls in width mode. Modified
            // wheel bindings, pinch gestures and ordinary fit keep zooming.
            Some(PointerCommand::Zoom(_))
                if !ctrl && !shift && self.active().image.fits_width() =>
            {
                self.chrome.scrub.clear_wheel();
                let (viewport, media) = self.image_geometry();
                let previous = self.active().image;
                self.active_mut().image.pan_by([0., raw_y], viewport, media);
                self.apply_image_change(previous, cx);
                cx.stop_propagation();
            }
            Some(PointerCommand::Zoom(delta)) => {
                self.chrome.scrub.clear_wheel();
                let scale = if ev.delta.precise() { 0.45 } else { 1.0 };
                self.zoom_at(delta * scale, Some(ev.position), cx);
                cx.stop_propagation();
            }
            Some(PointerCommand::VolumeBy(_)) => {
                let delta = self
                    .chrome
                    .scrub
                    .wheel_delta(ev, super::state::WheelTarget::Volume);
                if delta.abs() >= 0.5 {
                    self.adjust_volume_by(delta, cx);
                }
                cx.stop_propagation();
            }
            Some(PointerCommand::SeekStep(_)) => {
                let steps = self
                    .chrome
                    .scrub
                    .wheel_delta(ev, super::state::WheelTarget::Seek);
                if steps != 0. {
                    self.execute_pointer_command(
                        PointerCommand::SeekStep(steps),
                        ev.position,
                        window,
                        cx,
                    );
                }
                cx.stop_propagation();
            }
            Some(PointerCommand::SpeedStep(_)) => {
                let steps = self
                    .chrome
                    .scrub
                    .wheel_delta(ev, super::state::WheelTarget::Speed)
                    as i32;
                if steps != 0 {
                    self.execute_pointer_command(
                        PointerCommand::SpeedStep(steps),
                        ev.position,
                        window,
                        cx,
                    );
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn on_viewport_middle_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.catalog_ui.sidebar_kb_active {
            self.catalog_ui.sidebar_kb_active = false;
            self.notify_ui(cx);
        }
        if let Some(cmd) =
            input::resolve_pointer_input(PointerInput::MiddleClick, self.input_context())
        {
            self.execute_pointer_command(cmd, ev.position, window, cx);
            cx.stop_propagation();
        }
    }

    fn on_viewport_side_down(
        &mut self,
        back: bool,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inp = if back {
            PointerInput::SideBack
        } else {
            PointerInput::SideForward
        };
        if let Some(cmd) = input::resolve_pointer_input(inp, self.input_context()) {
            self.execute_pointer_command(cmd, ev.position, window, cx);
            cx.stop_propagation();
        }
    }

    fn on_viewport_right_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog_ui.sidebar_kb_active = false;
        self.overlays.open_context_menu(ContextMenu {
            pos: ev.position,
            target: ContextTarget::Viewport,
        });
        self.reconcile_input_focus(window, cx);
        cx.stop_propagation();
        self.notify_ui(cx);
    }

    fn on_viewport_left_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.catalog_ui.sidebar_kb_active {
            self.catalog_ui.sidebar_kb_active = false;
            self.notify_ui(cx);
        }
        if !self.is_fullscreen()
            && !self.has_blocking_overlay()
            && (ev.modifiers.alt || ev.modifiers.secondary(cx))
        {
            self.chrome.scrub.click_seq += 1;
            let vp = self.active_mut();
            vp.drag_origin = None;
            vp.pending_win_drag_origin = None;
            vp.pending_click_origin = None;
            platform::begin_window_drag(window);
            cx.stop_propagation();
            return;
        }
        let ctx = self.input_context();
        if ev.click_count >= 2 {
            self.chrome.scrub.click_seq += 1;
            self.active_mut().pending_win_drag_origin = None;
            self.active_mut().pending_click_origin = None;
            if let Some(cmd) = input::resolve_pointer_input(PointerInput::DoubleClick, ctx) {
                self.execute_pointer_command(cmd, ev.position, window, cx);
            }
            return;
        }
        if self.viewport_drag_window_active() && !ctx.zoomed && !ctx.overlay {
            self.active_mut().pending_win_drag_origin = Some(ev.position);
        }
        if let Some(PointerCommand::CloseOverlay) =
            input::resolve_pointer_input(PointerInput::BeginDrag, ctx)
        {
            self.close_overlays(cx);
        } else if let Some(PointerCommand::BeginPan) =
            input::resolve_pointer_input(PointerInput::BeginDrag, ctx)
        {
            self.active_mut().drag_origin = Some(ev.position);
            self.notify_ui(cx);
        } else if let Some(PointerCommand::TogglePlayback) =
            input::resolve_pointer_input(PointerInput::SingleClick, ctx)
        {
            self.active_mut().pending_click_origin = Some(ev.position);
        }
    }
}

/// Reports the viewport's pixel bounds to the native video surface.
fn bounds_probe(model: &Entity<WindowShell>, vp: &Viewport) -> impl IntoElement + use<> {
    let last_rect = vp.rect.clone();
    let last_layout_height = vp.layout_height.clone();
    let last_window_size = vp.window_size.clone();
    let last_scale = vp.scale.clone();
    let workbench_hidden = vp.workbench_hidden.clone();
    let video = vp.video.clone();
    let model_weak = model.downgrade();
    canvas(
        move |bounds, window, _| {
            if workbench_hidden.get() {
                return;
            }
            let layout_height = f32::from(bounds.size.height);
            let layout_height_changed = layout_height.is_finite()
                && layout_height > 0.
                && last_layout_height.get() != Some(layout_height);
            if layout_height_changed {
                last_layout_height.set(Some(layout_height));
            }
            let r = VideoRect([
                f32::from(bounds.origin.x) as f64,
                f32::from(bounds.origin.y) as f64,
                f32::from(bounds.size.width) as f64,
                f32::from(bounds.size.height) as f64,
            ]);
            let vp_size = window.viewport_size();
            let win_size = [
                f32::from(vp_size.width) as f64,
                f32::from(vp_size.height) as f64,
            ];
            let scale = window.scale_factor() as f64;
            let prev = SurfaceProbeState {
                rect: last_rect.get(),
                window_size: last_window_size.get(),
                scale: last_scale.get(),
            };
            let (next, delta) = probe_surface_delta(prev, r, win_size, scale);
            let underlay_needs_frame = platform::video_underlay_needs_frame(window);
            if !delta.any() && !layout_height_changed && !underlay_needs_frame {
                return;
            }
            if delta.rect_changed {
                last_rect.set(next.rect);
            }
            if delta.window_size_changed {
                last_window_size.set(next.window_size);
            }
            if delta.scale_changed {
                last_scale.set(next.scale);
            }
            if delta.any() || underlay_needs_frame {
                // The Windows video surface is an independent DComp target.
                // Cover it before waking the render worker so a logical layout
                // change cannot become visible before this shell frame is
                // presented. The cover is removed by the posted native sync
                // message scheduled below.
                platform::prepare_video_underlay_frame(window);
            }
            if let Some(v) = video.borrow_mut().as_mut() {
                if delta.scale_changed {
                    v.set_scale(scale);
                }
                if delta.frame_changed() {
                    // A window resize may require reapplying the last frame even when this
                    // probe delivered an invalid rectangle.  Never forward that transient
                    // NaN/Inf rectangle to the native compositor.  `next.rect` is either the
                    // newly accepted finite bounds or the previous finite bounds retained by
                    // `probe_surface_delta`.
                    if let Some(VideoRect([x, y, w, h])) = next.rect {
                        v.set_frame_deferred(x, y, w, h);
                    }
                }
            }
            let weak = model_weak.clone();
            window.on_next_frame(move |w, cx| {
                // The Windows video surface is a separate top-level DWM target.
                // Move it only after this GPUI frame has been presented so a
                // native resize cannot expose a new video rectangle alongside
                // the previous shell frame.
                platform::sync_video_underlay_after_frame(w);
                let _ = weak.update(cx, |this, cx| {
                    this.sync_window_and_viewport(w, cx);
                    // The dock was rendered before this frame's bounds probe.
                    if layout_height_changed
                        || ((delta.rect_changed || delta.scale_changed)
                            && this.playback_view().kind() == Some(Kind::Photo))
                    {
                        this.notify_ui(cx);
                    }
                });
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Fullscreen file-name chip, pinned to the side opposite the directory panel.
fn fullscreen_name_chip(
    name: String,
    info: Option<String>,
    dir_side: Side,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let mono_font = ThemeFonts::of(cx).mono;
    let chip = div()
        .max_w_full()
        .min_w(px(0.))
        .h(t.control_h_md)
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(t.radius_lg)
        .bg(t.overlay)
        .border_1()
        .border_color(t.line)
        .child(ellipsis_text(name).flex_1().text_size(t.text_md))
        .when_some(info, |d, info| {
            d.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono_font)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(info),
            )
        });
    let wrap = div().max_w(px(520.)).min_w(px(0.)).flex().child(chip);
    let container = div()
        .absolute()
        .top(px(FLOAT_GAP))
        .left(px(FLOAT_GAP))
        .right(px(FLOAT_GAP))
        .flex();
    if dir_side == Side::Left {
        container.justify_end().child(wrap)
    } else {
        container.justify_start().child(wrap)
    }
}

/// Floating / bottom-hover dock bar overlaid on the media, honoring `dock_margin`
/// (`0` = edge-flush) and `floating_dock_max_width` (`None` = full-width).
/// Floors an absolute top edge to the device-pixel grid. GPUI rounds layout
/// origins and sizes independently. A bottom-anchored dock can therefore gain
/// one physical pixel at fractional DPI and report a lower edge just outside
/// the viewport. Flooring the top edge absorbs that rounding carry while
/// keeping the dock flush with the viewport in device pixels.
fn device_floor(value: f32, scale: f32) -> f32 {
    if !value.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return value;
    }
    (value * scale).floor() / scale
}

fn floating_dock_bar(
    geom: FloatingDockGeometry,
    dock_h: f32,
    viewport_h: f32,
    scale: f32,
    dock: impl IntoElement,
) -> Div {
    let mut inner = div()
        .relative()
        .w_full()
        .h(px(dock_h))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(dock);
    if let Some(max_w) = geom.max_width {
        inner = inner.max_w(px(max_w));
    }
    let top = device_floor(viewport_h - geom.margin_bottom - dock_h, scale);
    div()
        .absolute()
        .left(px(geom.margin_x))
        .right(px(geom.margin_x))
        .top(px(top))
        .flex()
        .justify_center()
        .child(inner)
}

/// Floating directory drawer (fullscreen, or a narrow window) on the configured side.
fn side_dir_drawer(
    model: &Entity<WindowShell>,
    dir_side: Side,
    dock_h: f32,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> Div {
    let popup = div()
        .absolute()
        .top(
            if model.read(cx).shell_presentation().titlebar
                == super::chrome::TitlebarState::OverlayHover
            {
                ThemeTokens::of(cx).titlebar_h
            } else {
                px(0.)
            },
        )
        .bottom(px(dock_h))
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(super::sidebar::render_sidebar(
            model, true, false, window, cx,
        ));
    if dir_side == Side::Left {
        popup.left_0()
    } else {
        popup.right_0()
    }
}

/// Available viewport height below the titlebar so the drawer never clips its top handle or
/// loses clickable scrim clearance at minimum window height (`480x300`).
pub(in crate::ui) fn available_viewport_height_for_bottom_drawer(
    window_h: f32,
    docked_titlebar: bool,
    titlebar_h: f32,
) -> f32 {
    if !window_h.is_finite() || window_h <= 0.0 {
        return 0.0;
    }
    let mut avail = window_h;
    if docked_titlebar && titlebar_h.is_finite() && titlebar_h > 0.0 {
        avail -= titlebar_h;
    }
    avail.max(0.0)
}

/// Full-width bottom drawer for portrait (`vp_h > vp_w * 1.25`) or narrow (`vp_w < 560`) windows.
fn bottom_dir_drawer(
    model: &Entity<WindowShell>,
    drawer_h: f32,
    t: ThemeTokens,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(drawer_h))
        .rounded_t(t.radius_lg)
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(super::sidebar::render_sidebar(
            model, true, true, window, cx,
        ))
}

pub(in crate::ui) fn render_viewport(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let t = ThemeTokens::of(cx);
    let m = model.read(cx);
    let vp = m.active();
    let probe = bounds_probe(model, vp);

    let session = m.playback_view();
    let kind = session.kind();
    let fullscreen = m.is_fullscreen();
    let dock_kind = if m.app.active_custom_workbench().is_some() {
        None
    } else {
        m.visible_dock_kind()
    };
    let cursor_shown = m.cursor_shown();
    let pres = m.shell_presentation();
    let floating_geom = pres.floating_dock;
    let dock_h = m.effective_dock_height(t);
    // The probe captures the actual player layout box, which also covers
    // custom viewport placements. Before the first prepaint, derive the
    // normal player height from the shell's docked titlebar state.
    let titlebar_height = if pres.titlebar == super::chrome::TitlebarState::Docked {
        f32::from(t.titlebar_h)
    } else {
        0.0
    };
    let fallback_viewport_h = f32::from(window.viewport_size().height) - titlebar_height;
    let viewport_h = vp
        .layout_height
        .get()
        .filter(|height| height.is_finite() && *height > 0.0)
        .unwrap_or(fallback_viewport_h.max(0.0));
    let layout_scale = window.scale_factor().max(0.5);
    let has_media = session.current().is_some() || session.current_uri().is_some();
    let media_failed = has_media && session.is_failed() && !m.media_load_pending();
    let has_visual_surface = has_media
        && !media_failed
        && session.state().loaded
        && matches!(kind, Some(Kind::Video | Kind::Photo));
    let handing_off =
        has_visual_surface
            && kind == Some(Kind::Photo)
            && session.native_photo_rotation().is_none()
            && (!m.photo_ready()
                || vp.video.borrow().as_ref().is_some_and(|video| {
                    video.awaiting_photo_present(m.playback().load_generation())
                }));
    if handing_off {
        window.request_animation_frame();
    }
    let has_visual_surface = has_visual_surface && !handing_off;
    #[cfg(any(debug_assertions, feature = "devtools"))]
    m.chrome
        .render
        .viewport_scene
        .set(Some((m.playback().load_generation(), has_visual_surface)));
    // macOS owns its loading cover in the media layer tree. A stale Metal
    // drawable must never hide an already committed still indefinitely.
    let native_cover =
        vp.video.borrow_mut().as_mut().is_some_and(|video| {
            video.set_loading_cover((!has_visual_surface).then_some(t.window_bg))
        });
    // A same-size mpv still can finish under the previous CA transaction.
    // After GPUI exposes this load, let the render worker present the retained
    // frame once more. A later selection must not wake video or native photos.
    if native_cover
        && has_visual_surface
        && kind == Some(Kind::Photo)
        && session.native_photo_rotation().is_none()
        && m.photo_ready()
        && m.chrome.render.claim_still_redraw()
    {
        let generation = m.playback().load_generation();
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let Some(model) = weak.upgrade() else { return };
            let m = model.read(cx);
            if generation == m.playback().load_generation()
                && m.photo_ready()
                && m.playback_view().native_photo_rotation().is_none()
                && let Some(video) = m.active().video.borrow().as_ref()
            {
                video.request_redraw();
            }
        });
    }
    let is_visual_zoomed =
        !media_failed && matches!(kind, Some(Kind::Photo | Kind::Video)) && m.image_can_pan();
    let panning = vp.drag_origin.is_some();
    let show_empty =
        !has_media && m.playback().pending_path().is_none() && !m.playback().loading_visible();
    let failed_photo = m.photo_open_failed() && !m.media_load_pending();
    let gallery = m.gallery_open();
    let show_filmstrip = m.photo_filmstrip_visible();
    let dir_side = m.settings().directory_side;
    let info_open = m.overlays.info_open;
    let dir_popup_open = m.overlays.dir_popup.is_open();
    let sidebar_layout = m.sidebar_layout_mode();
    let sidebar_floats = sidebar_layout.is_floating();
    let bottom_drawer_open = m.bottom_drawer_open();
    let focus = m.focus.clone();

    let fs_chip_data = m
        .fullscreen_name_chip_visible()
        .then(|| {
            let name = session
                .current()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .or_else(|| session.current_title().map(str::to_string))?;
            Some((name, m.playback().media_info()))
        })
        .flatten();
    let mut card_bottom_clearance = if dock_kind.is_some() {
        dock_h + floating_geom.margin_bottom + 8.
    } else {
        0.
    };
    if show_filmstrip {
        card_bottom_clearance += 56.;
    }
    let audio_card = (kind == Some(Kind::Audio) && !media_failed)
        .then(|| super::viewport_cards::render_audio_card(m, card_bottom_clearance, t, cx));

    div()
        .id("video")
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_hidden()
        .when(!has_visual_surface && !native_cover, |d| d.bg(t.window_bg))
        .when(cursor_shown && is_visual_zoomed && panning, |d| {
            d.cursor(CursorStyle::ClosedHand)
        })
        .when(cursor_shown && is_visual_zoomed && !panning, |d| {
            d.cursor(CursorStyle::OpenHand)
        })
        .child(probe)
        .when(m.app.active_custom_workbench().is_none(), |d| {
            d.key_context(m.surface_key_context(window))
        })
        .track_focus(&focus)
        .on_scroll(model_listener(model, WindowShell::on_viewport_wheel))
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, WindowShell::on_viewport_right_down),
        )
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, WindowShell::on_viewport_left_down),
        )
        .on_mouse_down(
            MouseButton::Middle,
            model_listener(model, WindowShell::on_viewport_middle_down),
        )
        .on_mouse_down(
            MouseButton::Navigate(NavigationDirection::Back),
            model_listener(model, |this, ev, w, cx| {
                this.on_viewport_side_down(true, ev, w, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Navigate(NavigationDirection::Forward),
            model_listener(model, |this, ev, w, cx| {
                this.on_viewport_side_down(false, ev, w, cx);
            }),
        )
        // Layer 0: media surface fallbacks (audio card / error card / empty state)
        .children(audio_card)
        .when(media_failed, |d| {
            d.child(super::viewport_cards::render_media_error_card(
                model,
                card_bottom_clearance,
                t,
                cx,
            ))
        })
        .when(show_empty, |d| {
            d.child(super::viewport_cards::render_empty_state(model, t, cx))
        })
        .when_some(m.photo_preview_label(), |d, label| {
            d.child(
                div()
                    .absolute()
                    .left(px(12.))
                    .top(px(pres.inspector_top(m.is_fullscreen(), &t)))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(t.radius_md)
                    .bg(t.overlay)
                    .text_color(t.text)
                    .text_size(t.text_sm)
                    .child(label),
            )
        })
        .when_some(m.photos.labels(), |d, names| {
            let top = pres.inspector_top(m.is_fullscreen(), &t);
            d.child(
                div()
                    .absolute()
                    .left(gpui::relative(0.5))
                    .top_0()
                    .h_full()
                    .w(px(1.))
                    .bg(t.overlay),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(top))
                    .w_full()
                    .flex()
                    .children(names.into_iter().enumerate().map(|(i, name)| {
                        let mark = if i == 0 { "A" } else { "B" };
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(12.))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .flex()
                                    .max_w_full()
                                    .min_w_0()
                                    .gap(px(8.))
                                    .items_center()
                                    .bg(t.overlay)
                                    .rounded(t.radius_md)
                                    .px(px(10.))
                                    .h(t.control_h_md)
                                    .child(
                                        div()
                                            .text_color(if i == 0 { t.text_dim } else { t.accent })
                                            .text_size(t.text_sm)
                                            .child(mark),
                                    )
                                    .child(ellipsis_text(name).text_size(t.text_sm)),
                            )
                    })),
            )
        })
        // Layer 1: viewport overlays & floating chrome (media-normalized coords)
        .children(super::plugin_ui::overlay::render_plugin_overlay(model, cx))
        .children(super::plugin_runtime::overlay::render_timed_overlay(
            model, window, cx,
        ))
        .when(failed_photo && !gallery, |d| {
            d.children(super::viewport_cards::photo_failure(model, t, cx))
        })
        .when(gallery, |d| {
            d.child(super::photo_gallery::render(model, window, t, cx))
        })
        .when_some(fs_chip_data, |d, (name, info)| {
            d.child(fullscreen_name_chip(name, info, dir_side, t, cx))
        })
        .when(info_open && has_media && !gallery && !failed_photo, |d| {
            d.child(super::info::render_info_overlay(
                model, fullscreen, window, cx,
            ))
        })
        .when(show_filmstrip, |d| {
            d.children(super::viewport_cards::render_photo_filmstrip(
                model, window, t, cx,
            ))
        })
        .when(
            sidebar_floats && dir_popup_open && (!fullscreen || bottom_drawer_open),
            |d| {
                // Both drawers own clicks and scrolling above the video. A fullscreen
                // edge drawer remains non-modal so moving away can dismiss it.
                let dismiss = |this: &mut WindowShell,
                               _: &MouseDownEvent,
                               _: &mut Window,
                               cx: &mut Context<WindowShell>| {
                    this.dismiss_floating_sidebar_if_open(cx);
                    cx.stop_propagation();
                };
                d.child(
                    div()
                        .id("sidebar-drawer-scrim")
                        .absolute()
                        .inset_0()
                        .bg(t.scrim)
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, model_listener(model, dismiss))
                        .on_mouse_down(MouseButton::Right, model_listener(model, dismiss)),
                )
            },
        )
        .when(
            sidebar_floats && dir_popup_open && !bottom_drawer_open,
            |d| {
                let bottom = if dock_kind.is_some() {
                    dock_h + floating_geom.margin_bottom
                } else {
                    0.
                };
                d.child(side_dir_drawer(model, dir_side, bottom, window, cx))
            },
        )
        .when_some(dock_kind, |d, kind| {
            d.child(floating_dock_bar(
                floating_geom,
                dock_h,
                viewport_h,
                layout_scale,
                super::controls::render_dock(model, kind, window, cx),
            ))
        })
        .when(bottom_drawer_open, |d| {
            let avail_h = available_viewport_height_for_bottom_drawer(
                f32::from(window.viewport_size().height),
                pres.titlebar == super::chrome::TitlebarState::Docked,
                f32::from(t.titlebar_h),
            );
            let drawer_h = iris_app::compute_bottom_drawer_height(avail_h);
            d.child(bottom_dir_drawer(model, drawer_h, t, window, cx))
        })
}

#[cfg(test)]
mod tests {
    use super::{SurfaceProbeState, VideoRect, probe_surface_delta};

    #[test]
    fn floating_dock_top_floors_fractional_dpi_rounding_carry() {
        // At 175% one logical point is 1/1.75 device pixels. Rounding the
        // bottom-anchored origin upward would otherwise make 1515 + 61 =
        // 1576 physical pixels for a 1575-pixel viewport.
        let top = super::device_floor(900.0 - 34.857_143, 1.75);
        assert!((top - 865.142_9).abs() < 0.001);
        assert!(top + 34.857_143 <= 900.0);
        // A docked titlebar consumes layout height above the player. The
        // floating dock must remain inside that reduced player rectangle.
        let player_h = 900.0 - 30.285_714;
        let player_top = super::device_floor(player_h - 34.857_143, 1.75);
        assert!(player_top + 34.857_143 <= player_h);
        assert!((top - player_top) > 30.0);
        assert_eq!(super::device_floor(100.0, 1.0), 100.0);
        assert!(super::device_floor(f32::NAN, 1.75).is_nan());
    }

    #[test]
    fn rejected_open_preserves_the_current_photo_but_clears_stale_drag_and_lost_source() {
        let mut vp = super::Viewport::new(None);
        let (bounds, media) = ([800., 600.], [3200., 2400.]);
        vp.image.toggle_actual_size(bounds, media, 2.);
        vp.image.pan_by([50., -75.], bounds, media);
        let previous = vp.image;
        vp.drag_origin = Some(gpui::point(gpui::px(230.), gpui::px(80.)));
        assert!(vp.finish_failed_open(true));
        assert_eq!(vp.image, previous);
        assert!(vp.drag_origin.is_none());
        vp.image.sync_photo_viewport([600., 600.], media, 2.);
        assert!(vp.image.is_actual_size([600., 600.], media, 2.));
        assert_eq!(vp.image.pan, previous.pan);

        assert!(vp.finish_failed_open(false));
        assert_eq!(vp.image, super::ImageView::default());
        assert!(!vp.finish_failed_open(false));
    }

    #[test]
    fn photo_zoom_never_rounds_a_visible_image_to_zero() {
        assert_eq!(super::format_photo_zoom(None), "—");
        assert_eq!(super::format_photo_zoom(Some(0.002)), "<1%");
        assert_eq!(super::format_photo_zoom(Some(0.01)), "1%");
        assert_eq!(super::format_photo_zoom(Some(0.9901)), "99%");
        assert_eq!(super::format_photo_zoom(Some(0.998)), "≈100%");
        assert_eq!(super::format_photo_zoom(Some(1.)), "100%");
    }

    #[test]
    fn native_photo_pinch_uses_viewport_coordinates_and_avoids_visible_controls() {
        use gpui::{Bounds, point, px, size};
        let rect = VideoRect([260., 36., 800., 600.]);
        let probes = crate::ui::chrome::LayoutProbes::default();
        let accepts = |x, y| rect.accepts_photo_pinch(point(px(x), px(y)), 0., &probes);
        assert_eq!(rect.local_position(point(px(310.), px(80.))), [50., 44.]);
        assert!(accepts(260., 36.));
        assert!(!accepts(259., 200.));
        assert!(!accepts(340., 35.));
        assert!(!accepts(1060., 200.));
        assert!(!accepts(400., 636.));
        assert!(!accepts(f32::NAN, 200.));
        assert!(!rect.accepts_photo_pinch(point(px(500.), px(60.)), 36., &probes));
        for slot in [
            &probes.dock_bounds,
            &probes.info_bounds,
            &probes.filmstrip_bounds,
        ] {
            slot.set(Some(Bounds::new(
                point(px(600.), px(500.)),
                size(px(300.), px(80.)),
            )));
            assert!(!accepts(700., 540.));
            assert!(accepts(500., 540.));
            probes.reset_frame_anchors();
            assert!(accepts(700., 540.));
        }
    }

    #[test]
    fn surface_probe_rejects_negative_frames_and_window_sizes() {
        let previous = SurfaceProbeState {
            rect: Some(VideoRect([1., 2., 800., 600.])),
            window_size: Some([800., 600.]),
            scale: Some(1.),
        };
        let (next, delta) =
            probe_surface_delta(previous, VideoRect([1., 2., -1., 600.]), [-1., 600.], 1.);
        assert_eq!(next, previous);
        assert!(!delta.any());
    }

    #[test]
    fn bounds_probe_reapplies_frame_on_window_size_change_and_deduplicates_steady_frames() {
        let video_rect = VideoRect([0., 0., 852., 480.]);

        // Initial layout reports both scale and frame.
        let (state, first) =
            probe_surface_delta(SurfaceProbeState::default(), video_rect, [852., 480.], 2.0);
        assert!(first.scale_changed);
        assert!(first.frame_changed());
        assert!(first.any());

        // Steady-state repaint with unchanged rect, window size, and scale deduplicates cleanly.
        let (state, steady) = probe_surface_delta(state, video_rect, [852., 480.], 2.0);
        assert!(!steady.any());
        assert!(!steady.frame_changed());
        assert!(!steady.scale_changed);

        // Opening a 420pt right sidebar with fit-to-video widens the window to 1272x480 while
        // keeping the video rect at [0, 0, 852, 480]: frame sync must still fire.
        let (state, opened) = probe_surface_delta(state, video_rect, [1272., 480.], 2.0);
        assert!(!opened.rect_changed);
        assert!(opened.window_size_changed);
        assert!(opened.frame_changed());
        assert!(!opened.scale_changed);

        // Closing the right sidebar narrows the window back to 852x480 with the same video rect:
        // frame sync must fire again so the native surface never stays at 852 - 420 = 432.
        let (state, closed) = probe_surface_delta(state, video_rect, [852., 480.], 2.0);
        assert!(!closed.rect_changed);
        assert!(closed.window_size_changed);
        assert!(closed.frame_changed());
        assert!(!closed.scale_changed);

        // Changing bottom chrome height while keeping (x, y, w, h) identical still changes
        // non-flipped AppKit `ay = bounds.height - (y + h)`, so window height changes must sync.
        let docked_rect = VideoRect([0., 36., 852., 480.]);
        let (state, _) = probe_surface_delta(state, docked_rect, [852., 560.], 2.0);
        let (state, dock_hidden) = probe_surface_delta(state, docked_rect, [852., 516.], 2.0);
        assert!(!dock_hidden.rect_changed);
        assert!(dock_hidden.window_size_changed);
        assert!(dock_hidden.frame_changed());

        // Display scale change alone updates scale without calling set_frame.
        let (state, dpi) = probe_surface_delta(state, docked_rect, [852., 516.], 1.0);
        assert!(dpi.scale_changed);
        assert!(!dpi.frame_changed());

        // Non-finite scale or window size never churns or overwrites cached geometry.
        let (next, invalid) =
            probe_surface_delta(state, docked_rect, [f64::NAN, 516.], f64::INFINITY);
        assert!(!invalid.any());
        assert_eq!(next, state);

        // A transient invalid bounds rectangle must likewise preserve the last valid frame.
        let (next, invalid_rect) = probe_surface_delta(
            state,
            VideoRect([0.0, f64::NAN, 852.0, 480.0]),
            [852.0, 516.0],
            1.0,
        );
        assert!(!invalid_rect.rect_changed);
        assert!(!invalid_rect.any());
        assert_eq!(next, state);

        // A resize can coincide with a transient invalid probe.  Keep the resize signal so
        // the backend re-applies its frame, but retain the previous finite rectangle for that
        // call instead of forwarding the invalid sample.
        let (next, invalid_resize) = probe_surface_delta(
            state,
            VideoRect([0.0, f64::NAN, 852.0, 480.0]),
            [900.0, 516.0],
            1.0,
        );
        assert!(!invalid_resize.rect_changed);
        assert!(invalid_resize.window_size_changed);
        assert!(invalid_resize.frame_changed());
        assert_eq!(next.rect, state.rect);
        assert_eq!(next.window_size, Some([900.0, 516.0]));
    }

    #[test]
    fn viewport_key_context_activates_sidebar_grid_nav_only_when_unblocked() {
        let kc_grid = super::build_viewport_key_context_with_sidebar_modes(
            false,
            false,
            true,
            true,
            false,
            Some(iris_core::library::Kind::Video),
            false,
        );
        assert!(kc_grid.contains("SidebarNav"));
        assert!(kc_grid.contains("SidebarGridNav"));

        let kc_list = super::build_viewport_key_context_with_sidebar_modes(
            false,
            false,
            true,
            false,
            false,
            Some(iris_core::library::Kind::Video),
            false,
        );
        assert!(kc_list.contains("SidebarNav"));
        assert!(!kc_list.contains("SidebarGridNav"));

        let kc_blocked = super::build_viewport_key_context_with_sidebar_modes(
            true,
            false,
            true,
            true,
            false,
            Some(iris_core::library::Kind::Video),
            false,
        );
        assert!(!kc_blocked.contains("SidebarGridNav"));
    }

    #[test]
    fn bottom_drawer_height_subtracts_docked_chrome_and_keeps_scrim_at_min_window_size() {
        // At MIN_WINDOW_SIZE (480x300) with docked titlebar (36px),
        // the video container is 264px tall; drawer must fit inside and leave 64px top scrim.
        let avail = super::available_viewport_height_for_bottom_drawer(300.0, true, 36.0);
        assert_eq!(avail, 264.0);
        let drawer_h = iris_app::compute_bottom_drawer_height(avail);
        assert!(drawer_h < avail, "drawer must not clip inside container");
        assert!(
            avail - drawer_h >= iris_app::BOTTOM_DRAWER_TOP_CLEARANCE - 0.5,
            "clickable top scrim clearance must remain visible (avail={avail}, drawer_h={drawer_h})"
        );

        // Fullscreen / floating chrome uses full window height.
        let avail_fs = super::available_viewport_height_for_bottom_drawer(800.0, false, 36.0);
        assert_eq!(avail_fs, 800.0);
        assert_eq!(iris_app::compute_bottom_drawer_height(avail_fs), 496.0);
    }

    #[test]
    fn workbench_hide_toggles_visibility_and_invalidates_cached_rect_without_resetting_image() {
        let mut vp = super::Viewport::new(None);
        vp.rect.set(Some(VideoRect([0., 0., 640., 360.])));
        vp.image
            .toggle_actual_size([640., 360.], [1920., 1080.], 2.0);
        let saved_image = vp.image;

        assert!(!vp.is_hidden_for_workbench());
        vp.set_hidden_for_workbench(true);
        assert!(vp.is_hidden_for_workbench());
        assert!(vp.rect.get().is_none());
        assert_eq!(vp.image, saved_image);

        // Idempotent second call leaves state unchanged.
        vp.rect.set(Some(VideoRect([1., 1., 10., 10.])));
        vp.set_hidden_for_workbench(true);
        assert!(vp.rect.get().is_some());

        // Revealing clears cached rect so the next bounds probe restores native bounds.
        vp.set_hidden_for_workbench(false);
        assert!(!vp.is_hidden_for_workbench());
        assert!(vp.rect.get().is_none());
        assert_eq!(vp.image, saved_image);
    }
}
