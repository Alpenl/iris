//! Viewport: pure UI surface state (`VideoSurface`, `VideoRect` bounds probe,
//! `ImageView`, pointer zoom/pan & frameless drag origins), HUD overlays, and
//! floating chrome slots.

mod swipe;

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
use iris_core::player::SubtitleSlot;
use iris_core::settings::{FullscreenClock, Side};

use super::chrome::FloatingDockGeometry;
use super::context_menu::ContextTarget;
use super::kit::ellipsis_text;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};
use crate::video::VideoSurface;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct VideoRect(pub(super) [f64; 4]);

impl VideoRect {
    /// Same rect with the part hidden by a top-anchored overlay removed.
    pub(super) fn below_overlay_top(self, top: f32) -> Option<Self> {
        let hidden = (f64::from(top.max(0.0)) - self.0[1]).clamp(0.0, self.0[3]);
        let height = self.0[3] - hidden;
        (height > 0.0).then(|| Self([self.0[0], self.0[1] + hidden, self.0[2], height]))
    }

    fn bottom(self) -> f64 {
        self.0[1] + self.0[3]
    }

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

/// Geometry shared by subtitle drop hit-testing and rendering: the video content
/// below any overlaid titlebar, split at its vertical midpoint into two equal
/// halves. The upper half targets the secondary slot, the lower the primary.
/// Subtitle positions and gaps never participate in drop geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DropSurface {
    video: VideoRect,
    content: VideoRect,
}

impl DropSurface {
    pub(super) fn new(video: VideoRect, overlay_titlebar_height: f32) -> Option<Self> {
        let content = video.below_overlay_top(overlay_titlebar_height)?;
        Some(Self { video, content })
    }

    fn half_height(self) -> f64 {
        self.content.0[3] * 0.5
    }

    pub(super) fn contains_content_point(self, point: Point<Pixels>) -> bool {
        self.content.contains_point(point)
    }

    pub(super) fn target_at(self, point: Point<Pixels>) -> Option<SubtitleSlot> {
        if !self.content.contains_point(point) {
            return None;
        }
        let y = f64::from(f32::from(point.y));
        if y < self.content.0[1] + self.half_height() {
            Some(SubtitleSlot::Secondary)
        } else {
            Some(SubtitleSlot::Primary)
        }
    }

    pub(super) fn target(self, slot: SubtitleSlot) -> VideoRect {
        let height = self.half_height();
        let top = match slot {
            SubtitleSlot::Primary => self.content.0[1] + height,
            SubtitleSlot::Secondary => self.content.0[1],
        };
        VideoRect([self.content.0[0], top, self.content.0[2], height])
    }

    fn local(self, rect: VideoRect) -> [f32; 4] {
        [
            (rect.0[0] - self.video.0[0]) as f32,
            (rect.0[1] - self.video.0[1]) as f32,
            rect.0[2] as f32,
            rect.0[3] as f32,
        ]
    }

    pub(super) fn content_local(self) -> [f32; 4] {
        self.local(self.content)
    }

    pub(super) fn target_local(self, slot: SubtitleSlot) -> [f32; 4] {
        self.local(self.target(slot))
    }
}

fn subtitle_anchor_y(video: VideoRect, pos: i64) -> f64 {
    video.0[1] + video.0[3] * pos as f64 / 100.0
}

/// Percent points the independent secondary slot needs to move down so its
/// rendered top edge clears an active overlay titlebar. Both `sid` and
/// `secondary-sid` are bottom-anchored in libass (`top_y = anchor_y - line_h`),
/// so when an overlay titlebar actually covers the top of `#video`, clearance
/// reserves one rendered subtitle line (`~8.5%` of viewport height at `1.0×`
/// `sub_scale`) plus `4px` breathing room below `bar_bottom`. `nominal_pos`
/// must not include transient clearance.
pub(super) fn secondary_subtitle_titlebar_clearance(
    video: VideoRect,
    overlay_titlebar_height: f32,
    nominal_pos: i64,
    sub_scale: f64,
    follows_primary: bool,
    max_pos: i64,
) -> i64 {
    let top = f64::from(overlay_titlebar_height);
    if follows_primary || video.0[3] <= 0.0 || !top.is_finite() || top <= video.0[1] {
        return 0;
    }
    let bar_bottom = top.min(video.bottom());
    let scale = if sub_scale.is_finite() {
        sub_scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    let line_h = video.0[3] * 0.085 * scale;
    let required_anchor = (bar_bottom + 4.0 + line_h).min(video.bottom());
    let anchor = subtitle_anchor_y(video, nominal_pos);
    if required_anchor <= anchor {
        return 0;
    }
    let clearance = ((required_anchor - anchor) / video.0[3] * 100.0).ceil();
    if !clearance.is_finite() || clearance <= 0.0 {
        0
    } else {
        (clearance as i64).min(max_pos)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ViewportWheelOutcome {
    Ignored,
    Consumed,
    PanWidth(f64),
    Zoom(f64),
    VolumeBy(f64),
    SeekStep(f64),
    SpeedStep(i32),
}

fn resolve_viewport_wheel(
    ev: &ScrollEvent,
    context: InputContext,
    fits_width: bool,
    scrub: &mut super::state::ScrubState,
) -> ViewportWheelOutcome {
    let Some(raw) = super::state::scroll_axis_delta(ev, false) else {
        scrub.clear_wheel();
        return ViewportWheelOutcome::Ignored;
    };
    if ev.touch_phase == gpui::TouchPhase::Cancelled {
        scrub.clear_wheel();
        return ViewportWheelOutcome::Ignored;
    }
    if raw == 0. {
        if ev.touch_phase != gpui::TouchPhase::Moved {
            scrub.clear_wheel();
        }
        return ViewportWheelOutcome::Ignored;
    }
    let ctrl = ev.modifiers.control || ev.modifiers.platform;
    let shift = ev.modifiers.shift;
    match input::resolve_pointer_input(
        PointerInput::Wheel {
            delta: raw / 240.,
            ctrl,
            shift,
        },
        context,
    ) {
        // Only the plain photo wheel scrolls in width mode. Modified
        // wheel bindings, pinch gestures and ordinary fit keep zooming.
        Some(PointerCommand::Zoom(_)) if !ctrl && !shift && fits_width => {
            scrub.clear_wheel();
            ViewportWheelOutcome::PanWidth(raw)
        }
        Some(PointerCommand::Zoom(delta)) => {
            scrub.clear_wheel();
            let scale = if ev.delta.precise() { 0.45 } else { 1.0 };
            ViewportWheelOutcome::Zoom(delta * scale)
        }
        Some(PointerCommand::VolumeBy(_)) => {
            let delta = scrub.wheel_delta(ev, super::state::WheelTarget::Volume);
            if delta.abs() >= 0.5 {
                ViewportWheelOutcome::VolumeBy(delta)
            } else {
                ViewportWheelOutcome::Consumed
            }
        }
        Some(PointerCommand::SeekStep(_)) => {
            let steps = scrub.wheel_delta(ev, super::state::WheelTarget::Seek);
            if steps != 0. {
                ViewportWheelOutcome::SeekStep(steps)
            } else {
                ViewportWheelOutcome::Consumed
            }
        }
        Some(PointerCommand::SpeedStep(_)) => {
            let steps = scrub.wheel_delta(ev, super::state::WheelTarget::Speed) as i32;
            if steps != 0 {
                ViewportWheelOutcome::SpeedStep(steps)
            } else {
                ViewportWheelOutcome::Consumed
            }
        }
        _ => {
            scrub.clear_wheel();
            ViewportWheelOutcome::Ignored
        }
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
pub(super) struct SurfaceProbeState {
    pub(super) rect: Option<VideoRect>,
    window_size: Option<[f64; 2]>,
    scale: Option<f64>,
    video_size: Option<(f32, f32)>,
}

impl SurfaceProbeState {
    /// Retain the most recent valid measurement for each part of the layout.
    /// Window size matters even if the video rect stays fixed (AppKit flips
    /// coordinates). Rotation and aspect changes can leave both unchanged.
    fn sample(
        mut self,
        rect: VideoRect,
        window_size: [f64; 2],
        scale: f64,
        video_size: Option<(f32, f32)>,
    ) -> Self {
        if rect.0.iter().all(|value| value.is_finite()) && rect.0[2] >= 0. && rect.0[3] >= 0. {
            self.rect = Some(rect);
        }
        if window_size.iter().all(|n| n.is_finite() && *n >= 0.) {
            self.window_size = Some(window_size);
        }
        if scale.is_finite() && scale > 0. {
            self.scale = Some(scale);
        }
        self.video_size = video_size;
        self
    }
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
    swipe: Option<swipe::Swipe>,
    pub(super) video: Rc<RefCell<Option<VideoSurface>>>,
    pub(super) probe: Rc<Cell<SurfaceProbeState>>,
    pub(super) workbench_hidden: Rc<Cell<bool>>,
    pub(super) image: ImageView,
    pub(super) drag_origin: Option<Point<Pixels>>,
    pub(super) pending_win_drag_origin: Option<Point<Pixels>>,
    pub(super) pending_click_origin: Option<Point<Pixels>>,
}

impl Viewport {
    pub(super) fn new(video: Option<VideoSurface>) -> Self {
        Self {
            swipe: None,
            video: Rc::new(RefCell::new(video)),
            probe: Rc::default(),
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

    /// Clears all transient viewport pointer-gesture origins (`drag_origin`,
    /// `pending_win_drag_origin`, `pending_click_origin`). Returns `true` if
    /// an active pan drag was cleared so callers can refresh cursor styling.
    pub(super) fn clear_viewport_gestures(&mut self) -> bool {
        let was_dragging = self.drag_origin.take().is_some();
        self.pending_win_drag_origin = None;
        self.pending_click_origin = None;
        was_dragging
    }

    /// Hides or reveals the window's single native video surface when a custom declarative
    /// workbench switches between non-player pages and player pages WITHOUT unloading media.
    pub(in crate::ui) fn set_hidden_for_workbench(&mut self, hidden: bool) {
        if self.workbench_hidden.get() == hidden {
            return;
        }
        self.workbench_hidden.set(hidden);
        self.probe.set(SurfaceProbeState {
            rect: None,
            video_size: None,
            ..self.probe.get()
        });
        if hidden {
            self.clear_viewport_gestures();
            if let Some(v) = self.video.borrow_mut().as_mut() {
                v.set_frame([0.; 4], None, None);
            }
        }
    }

    /// A rejected replacement may leave the current source playing. End its
    /// gesture, but keep the view while that source can still be displayed.
    pub(super) fn finish_failed_open(&mut self, keep_visual: bool) -> bool {
        self.clear_viewport_gestures();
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
    pub(in crate::ui) fn surface_key_context(&self, window: &Window) -> KeyContext {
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
        let rect = self
            .active()
            .probe
            .get()
            .rect
            .map(|r| r.0)
            .unwrap_or([0.; 4]);
        let (w, h) = self.playback_view().display_size();
        let width = if self.photo_comparing_active() {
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
            .probe
            .get()
            .scale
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
        if !self.photo_interactive() {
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
        if !self.photo_interactive() {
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
        if !self.photo_interactive() {
            return false;
        }
        let top = if self.show_overlay_titlebar() {
            f64::from(f32::from(ThemeTokens::of(cx).titlebar_h))
        } else {
            0.
        };
        self.active()
            .probe
            .get()
            .rect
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
        self.reconcile_photo_peek();
        let current = self.active().image;
        if (current.zoom, current.pan) != (previous.zoom, previous.pan) {
            self.apply_image_view(cx);
        } else if previous != current {
            // Fit and 1:1 can coincide, in which case only the selected control changes.
            self.notify_ui(cx);
        }
    }

    pub(super) fn apply_image_view(&mut self, cx: &mut Context<Self>) {
        self.reconcile_photo_peek();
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
        let rect = self.active().probe.get().rect?;
        let mut local = rect.local_position(point);
        if self.photo_comparing_active() && local[0] >= rect.0[2] * 0.5 {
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
        self.photos.discard_peek();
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
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.image_geometry_ready() {
            return;
        }
        self.photos.discard_peek();
        let (viewport, media) = self.image_geometry();
        let pointer = point.and_then(|p| self.photo_pointer(p));
        let previous = self.active().image;
        let scale = self.photo_backing_scale();
        self.active_mut()
            .image
            .toggle_actual_size_at(pointer, viewport, media, scale);
        self.apply_image_change(previous, cx);
    }

    pub(super) fn input_context(&self) -> InputContext {
        let s = self.settings();
        InputContext {
            media: self.playback_view().kind(),
            zoomed: self.image_can_pan(),
            overlay: self.has_blocking_overlay()
                || self.overlays.dir_popup.is_open()
                || self.gallery_open()
                || self.overlays.info_dismissible_on_viewport_press(),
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
                let (out, wb) = self.app.step_speed(dir as isize);
                self.apply_remembered_playback_action(out, wb, cx);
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
        let context = self.input_context();
        let fits_width = self.active().image.fits_width();
        if self.handle_swipe(ev, window, cx) {
            self.chrome.scrub.clear_wheel();
            cx.stop_propagation();
            return;
        }
        match resolve_viewport_wheel(ev, context, fits_width, &mut self.chrome.scrub) {
            ViewportWheelOutcome::Ignored => {}
            ViewportWheelOutcome::Consumed => cx.stop_propagation(),
            ViewportWheelOutcome::PanWidth(raw) => {
                let (viewport, media) = self.image_geometry();
                let previous = self.active().image;
                self.active_mut().image.pan_by([0., raw], viewport, media);
                self.apply_image_change(previous, cx);
                cx.stop_propagation();
            }
            ViewportWheelOutcome::Zoom(delta) => {
                self.zoom_at(delta, Some(ev.position), cx);
                cx.stop_propagation();
            }
            ViewportWheelOutcome::VolumeBy(delta) => {
                self.adjust_volume_by(delta, cx);
                cx.stop_propagation();
            }
            ViewportWheelOutcome::SeekStep(steps) => {
                self.execute_pointer_command(
                    PointerCommand::SeekStep(steps),
                    ev.position,
                    window,
                    cx,
                );
                cx.stop_propagation();
            }
            ViewportWheelOutcome::SpeedStep(steps) => {
                self.execute_pointer_command(
                    PointerCommand::SpeedStep(steps),
                    ev.position,
                    window,
                    cx,
                );
                cx.stop_propagation();
            }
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
        self.open_context_menu_at(ev.position, ContextTarget::Viewport, window, cx);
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
            self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
            if self.active_mut().clear_viewport_gestures() {
                self.notify_ui(cx);
            }
            platform::begin_window_drag(window);
            cx.stop_propagation();
            return;
        }
        let ctx = self.input_context();
        if ev.click_count >= 2 {
            self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
            if self.active_mut().clear_viewport_gestures() {
                self.notify_ui(cx);
            }
            if ev.click_count == 2
                && !ev.modifiers.modified()
                && let Some((owner, id)) =
                    self.gesture_command(iris_api::v2::ViewportGesture::DoubleClick)
            {
                self.invoke_plugin_command(&owner, &id, window, cx);
            } else if let Some(cmd) = input::resolve_pointer_input(PointerInput::DoubleClick, ctx) {
                self.execute_pointer_command(cmd, ev.position, window, cx);
            }
            cx.stop_propagation();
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
fn bounds_probe(
    model: &Entity<WindowShell>,
    vp: &Viewport,
    video_size: Option<(f32, f32)>,
) -> impl IntoElement + use<> {
    let probe = vp.probe.clone();
    let workbench_hidden = vp.workbench_hidden.clone();
    let video = vp.video.clone();
    let model_weak = model.downgrade();
    canvas(
        move |bounds, window, _| {
            if workbench_hidden.get() {
                return;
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
            let prev = probe.get();
            let next = prev.sample(r, win_size, scale, video_size);
            if next == prev {
                return;
            }
            probe.set(next);
            if let Some(VideoRect(rect)) = next.rect
                && let Some(v) = video.borrow_mut().as_mut()
            {
                // Publish one complete layout. A transient invalid probe retains the
                // previous finite bounds, even when the window size or DPI changes.
                v.set_frame(rect, next.scale, next.video_size);
            }
            let weak = model_weak.clone();
            window.on_next_frame(move |w, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.sync_window_and_viewport(w, cx);
                    // Photos and illustrated cards lay out against the measured media
                    // area. Invalidate them after the first probe and on size changes.
                    let uses_bounds = match this.playback_view().kind() {
                        Some(Kind::Photo) => true,
                        Some(Kind::Audio) => this.theme_illustration.is_some(),
                        None => this.theme_illustration.is_some() || this.theme_home_art.is_some(),
                        _ => false,
                    };
                    if uses_bounds && (prev.rect != next.rect || prev.scale != next.scale) {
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

impl WindowShell {
    pub(super) fn fullscreen_clock(&self, window: &Window) -> Option<FullscreenClock> {
        let mode = self.settings().fullscreen_clock;
        (mode != FullscreenClock::Off
            && self.is_fullscreen()
            && window.is_visible()
            && (self.playback_view().kind().is_some() || self.document_viewer.is_open()))
        .then_some(mode)
    }
}

fn clock_text(mode: FullscreenClock, (h, m, s): (u32, u32, u32)) -> String {
    match mode {
        FullscreenClock::Seconds => format!("{h:02}:{m:02}:{s:02}"),
        FullscreenClock::Minutes => format!("{h:02}:{m:02}"),
        FullscreenClock::Off => String::new(),
    }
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

/// Flex-docked playback bar mounted as a sibling below `#video` when `DockStyle::Standard`
/// and `TimelineVisibility::Always` are active.
///
/// Uses fixed in-flow height (`flex_none().h(px(dock_h))`) inside the player flex column so
/// GPUI 0.3's device-pixel Taffy engine gives `#video` the exact remaining physical rows
/// `client_h - titlebar_dp - dock_h_dp` and closes the bar's bottom edge onto exact `client_h`
/// across all fractional DPIs. Keeps an opaque `window_bg` backing so translucent plugin
/// `dock_bg` tokens never leak the desktop behind the bar on macOS, and omits `overflow_hidden`
/// so the timeline hover preview bubble paints cleanly above the bar.
pub(in crate::ui) fn docked_dock_bar(dock_h: f32, t: ThemeTokens, dock: impl IntoElement) -> Div {
    div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(dock_h))
        .bg(t.window_bg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(dock)
}

/// Floating / bottom-hover dock bar overlaid on the media, honoring `dock_margin`
/// (`0` = edge-flush) and `floating_dock_max_width` (`None` = full-width).
///
/// Anchored directly with `.bottom(px(geom.margin_bottom))` so GPUI 0.3's device-pixel
/// Taffy layout engine closes the dock's far edge against the viewport bottom across all
/// fractional DPI scales without losing a physical pixel to mismatched top-floor vs
/// half-toward-zero height snapping (see #301 / #303).
fn floating_dock_bar(geom: FloatingDockGeometry, dock_h: f32, dock: impl IntoElement) -> Div {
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
    div()
        .absolute()
        .left(px(geom.margin_x))
        .right(px(geom.margin_x))
        .bottom(px(geom.margin_bottom))
        .flex()
        .justify_center()
        .child(inner)
}

pub(in crate::ui) fn render_viewport(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let t = ThemeTokens::of(cx);
    let m = model.read(cx);
    let vp = m.active();
    let session = m.playback_view();
    // Only a complete, centered image can be re-fitted from the old buffer.
    // For cropped or panned video the missing pixels must come from mpv.
    let video_size = if session.state().aspect == iris_core::player::AspectMode::Original
        && !vp.image.zoomed()
    {
        m.active_video_display_size()
    } else {
        None
    };
    let probe = bounds_probe(model, vp, video_size);
    // Snapshot the read-guard values the drop overlay needs before element
    // closures borrow `cx` mutably.
    let drop_surface = m.drop_surface(cx);
    let subtitle_drag_active = m.subtitle_drag_pointer.is_some();
    let subtitle_drop_visible = subtitle_drag_active && m.video_dual_subtitle_drop_active(cx);
    let subtitle_drop_target = if subtitle_drop_visible {
        m.subtitle_drag_pointer
            .and_then(|pointer| m.video_subtitle_drop_target_at(pointer, window, cx))
    } else {
        None
    };
    let has_active_drag = cx.has_active_drag();
    let generic_active_drag = has_active_drag && !subtitle_drop_visible;
    let url_drop_hover = m.url_drop_hover;
    let show_generic_drop = (generic_active_drag || url_drop_hover) && !m.has_active_modal();
    let drop_label = super::drop_overlay_label(
        m.ui_locale(),
        generic_active_drag && m.playlist_drop_visible(),
        m.window_occupancy(),
        m.settings().single_window,
    );
    let subtitle_drop_secondary_label = m
        .ui_locale()
        .pick("松开以打开副字幕", "Drop to open secondary subtitle");
    let subtitle_drop_primary_label = m
        .ui_locale()
        .pick("松开以打开主字幕", "Drop to open primary subtitle");
    let kind = session.kind();
    let fullscreen = m.is_fullscreen();
    let overlay_dock_kind = m.overlay_dock_kind();
    let cursor_shown = m.cursor_shown();
    let pres = m.shell_presentation();
    let floating_geom = pres.floating_dock;
    let dock_h = m.effective_dock_height(t);
    let has_media = session.current().is_some() || session.current_uri().is_some();
    let media_failed = has_media && session.is_failed() && !m.media_load_pending();
    let has_visual_surface = has_media
        && !media_failed
        && session.is_loaded()
        && matches!(kind, Some(Kind::Video | Kind::Photo));
    let mpv_photo = has_visual_surface
        && kind == Some(Kind::Photo)
        && session.native_photo_rotation().is_none();
    let photo_ready = m.photo_ready();
    let awaiting_present = mpv_photo
        && photo_ready
        && vp
            .video
            .borrow()
            .as_ref()
            .is_some_and(|video| video.awaiting_photo_present(m.playback().load_generation()));
    let handing_off = mpv_photo && (!photo_ready || awaiting_present);
    // Only poll via animation frame while D3D11 is actively fencing an already-ready
    // mpv still. While `!photo_ready`, mpv's own SessionUpdate drives UI notification.
    if awaiting_present {
        window.request_animation_frame();
    }
    if m.catalog_ui.gallery.is_mounted_or_viewing() && !m.can_open_gallery() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| this.refresh_gallery(cx));
        });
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
    // The page places both over the note, where they fit.
    let info_open = m.overlays.info_open && !m.page_open();
    let stats_hud_open = m.overlays.stats_hud_open && !m.page_open();
    let dir_popup = m.overlays.dir_popup;
    let floating_sidebar_open = m.floating_sidebar_open();
    let bottom_drawer_open = m.bottom_drawer_open();
    let focus = m.focus.clone();

    let document = m.document_viewer.is_open().then(|| {
        super::document_viewer::render_overlay(
            model,
            &m.document_viewer,
            t,
            m.ui_locale(),
            window,
            cx,
        )
        .into_any_element()
    });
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
    let clock = m.fullscreen_clock(window).map(|mode| {
        let right = stats_hud_open || info_open;
        let below_chip = fs_chip_data.is_some() && right == (dir_side == Side::Left);
        div()
            .absolute()
            .top(if below_chip {
                t.control_h_md + px(2. * FLOAT_GAP)
            } else {
                px(FLOAT_GAP)
            })
            .when(right, |d| d.right(px(FLOAT_GAP)))
            .when(!right, |d| d.left(px(FLOAT_GAP)))
            .px(px(10.))
            .h(t.control_h_md)
            .flex()
            .items_center()
            .rounded(t.radius_lg)
            .bg(t.overlay)
            .text_color(t.text)
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_md)
            .child(clock_text(mode, crate::platform::local_time()))
    });
    // Reserve the controls while they are hidden too, so the card keeps still.
    let mut card_bottom_clearance = if pres.dock == super::chrome::DockState::Overlay {
        dock_h + floating_geom.margin_bottom + 8.
    } else {
        0.
    };
    if show_filmstrip {
        card_bottom_clearance += 56.;
    }
    let audio_card = (kind == Some(Kind::Audio) && !media_failed).then(|| {
        super::audio_card::render_audio_card(model, m, card_bottom_clearance, window, t, cx)
    });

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
        .children(m.swipe_preview(t))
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
        .when_some(m.photo_compare_labels(), |d, names| {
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
        .children(document)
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
        .children(clock)
        .when_some(fs_chip_data, |d, (name, info)| {
            d.child(fullscreen_name_chip(name, info, dir_side, t, cx))
        })
        .when(info_open && has_media && !gallery && !failed_photo, |d| {
            d.child(super::info::render_info_overlay(
                model, fullscreen, window, cx,
            ))
        })
        .when(
            stats_hud_open && has_media && !gallery && !failed_photo,
            |d| {
                d.children(super::info::render_stats_hud_overlay(
                    model, fullscreen, window, cx,
                ))
            },
        )
        .when(show_filmstrip, |d| {
            d.children(super::viewport_cards::render_photo_filmstrip(
                model, window, t, cx,
            ))
        })
        // Drag feedback belongs to the playback content plane, below floating
        // chrome and outside the overlay titlebar's measured band.
        .when_some(drop_surface, |d, surface| {
            d.when(subtitle_drop_visible, |d| {
                d.child(subtitle_drop_half(
                    surface,
                    SubtitleSlot::Secondary,
                    subtitle_drop_target == Some(SubtitleSlot::Secondary),
                    subtitle_drop_secondary_label,
                    t,
                ))
                .child(subtitle_drop_half(
                    surface,
                    SubtitleSlot::Primary,
                    subtitle_drop_target == Some(SubtitleSlot::Primary),
                    subtitle_drop_primary_label,
                    t,
                ))
            })
            .when(show_generic_drop, |d| {
                let [left, top, width, height] = surface.content_local();
                let mut tint = t.accent;
                tint.a = 0.12;
                d.child(
                    div()
                        .id("drop-target-overlay")
                        .group("drop-target-overlay")
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_2()
                        .border_color(t.accent)
                        .bg(tint)
                        .opacity(if url_drop_hover { 1. } else { 0. })
                        .drag_over::<gpui::ExternalPaths>(|style, _, _, _| style.opacity(1.))
                        .child(
                            div()
                                .px(px(14.))
                                .py(px(8.))
                                .rounded(t.radius_lg)
                                .bg(t.overlay)
                                .border_1()
                                .border_color(t.accent)
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(drop_label),
                        ),
                )
            })
        })
        .when(
            floating_sidebar_open
                && (bottom_drawer_open
                    || (!fullscreen && dir_popup == super::chrome::DirectoryPopup::Manual)),
            |d| {
                // Both manual drawers own clicks and scrolling above the video. Edge-hover
                // drawers remain non-modal so moving away can dismiss them smoothly.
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
        .when_some(overlay_dock_kind, |d, kind| {
            d.child(floating_dock_bar(
                floating_geom,
                dock_h,
                super::controls::render_dock(model, kind, window, cx),
            ))
        })
}

/// One half of the subtitle drop overlay. Both halves stay visible for the whole
/// drag session; only the half under the pointer takes the accent style.
fn subtitle_drop_half(
    surface: DropSurface,
    slot: SubtitleSlot,
    active: bool,
    label: &'static str,
    t: ThemeTokens,
) -> gpui::Stateful<Div> {
    let [left, top, width, height] = surface.target_local(slot);
    let mut tint = t.accent;
    tint.a = 0.12;
    div()
        .id(match slot {
            SubtitleSlot::Primary => "subtitle-drop-primary",
            SubtitleSlot::Secondary => "subtitle-drop-secondary",
        })
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .when(active, |d| d.border_2().border_color(t.accent).bg(tint))
        .child(
            div()
                .px(px(14.))
                .py(px(8.))
                .rounded(t.radius_lg)
                .bg(t.overlay)
                .when(active, |d| {
                    d.border_1().border_color(t.accent).text_color(t.accent)
                })
                .when(!active, |d| d.text_color(t.text_dim))
                .text_size(t.text_md)
                .child(label),
        )
}

#[cfg(test)]
mod tests {
    use super::{SurfaceProbeState, VideoRect};
    #[test]
    fn fullscreen_clock_formats_midnight_and_late_evening() {
        use super::{FullscreenClock, clock_text};
        assert_eq!(clock_text(FullscreenClock::Minutes, (0, 4, 9)), "00:04");
        assert_eq!(clock_text(FullscreenClock::Seconds, (23, 9, 2)), "23:09:02");
        assert!(clock_text(FullscreenClock::Off, (12, 0, 0)).is_empty());
    }

    #[test]
    fn subtitle_drop_halves_split_content_at_vertical_midpoint() {
        use super::DropSurface;
        use gpui::{point, px};
        use iris_core::player::SubtitleSlot;

        let rect = VideoRect([0., 0., 1600., 900.]);

        let surface = DropSurface::new(rect, 36.).unwrap();
        assert_eq!(surface.content_local(), [0., 36., 1600., 864.]);
        assert_eq!(
            surface.target_local(SubtitleSlot::Secondary),
            [0., 36., 1600., 432.]
        );
        assert_eq!(
            surface.target_local(SubtitleSlot::Primary),
            [0., 468., 1600., 432.]
        );

        assert_eq!(surface.target_at(point(px(800.), px(35.))), None);
        assert_eq!(
            surface.target_at(point(px(800.), px(36.))),
            Some(SubtitleSlot::Secondary)
        );
        assert_eq!(
            surface.target_at(point(px(800.), px(467.))),
            Some(SubtitleSlot::Secondary)
        );
        assert_eq!(
            surface.target_at(point(px(800.), px(468.))),
            Some(SubtitleSlot::Primary)
        );
        assert_eq!(
            surface.target_at(point(px(800.), px(899.))),
            Some(SubtitleSlot::Primary)
        );
        assert_eq!(surface.target_at(point(px(800.), px(900.))), None);
        assert_eq!(surface.target_at(point(px(-1.), px(200.))), None);
        assert_eq!(surface.target_at(point(px(1600.), px(200.))), None);
        assert_eq!(surface.target_at(point(px(800.), px(1936.))), None);

        // Without an overlaid titlebar the content starts at the video top and
        // the split moves to its midpoint.
        let full = DropSurface::new(rect, 0.).unwrap();
        assert_eq!(full.content_local(), [0., 0., 1600., 900.]);
        assert_eq!(
            full.target_local(SubtitleSlot::Secondary),
            [0., 0., 1600., 450.]
        );
        assert_eq!(
            full.target_local(SubtitleSlot::Primary),
            [0., 450., 1600., 450.]
        );
        assert_eq!(
            full.target_at(point(px(800.), px(449.))),
            Some(SubtitleSlot::Secondary)
        );
        assert_eq!(
            full.target_at(point(px(800.), px(450.))),
            Some(SubtitleSlot::Primary)
        );
    }

    #[test]
    fn overlay_geometry_only_removes_the_part_that_actually_covers_video() {
        use super::{VideoRect, secondary_subtitle_titlebar_clearance};

        let video = VideoRect([0., 0., 1600., 900.]);
        assert_eq!(
            video.below_overlay_top(36.).unwrap().0,
            [0., 36., 1600., 864.]
        );
        assert_eq!(video.below_overlay_top(900.), None);
        assert_eq!(video.below_overlay_top(1200.), None);
        assert_eq!(video.below_overlay_top(0.).unwrap().0, video.0);
        assert_eq!(
            VideoRect([0., 100., 1600., 800.])
                .below_overlay_top(36.)
                .unwrap()
                .0,
            [0., 100., 1600., 800.]
        );
        assert_eq!(
            VideoRect([0., 20., 1600., 800.])
                .below_overlay_top(36.)
                .unwrap()
                .0,
            [0., 36., 1600., 784.]
        );

        // Hidden or non-overlapping overlay titlebar always yields zero clearance
        // so the 0% top-edge default sits flush at the top edge.
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 0., 0, 1.0, false, 150),
            0
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(
                VideoRect([0., 100., 1600., 800.]),
                36.,
                0,
                1.0,
                false,
                150
            ),
            0
        );
        // Active 36px overlay titlebar on 900px video at 1.0× reserves bar (36px) +
        // 4px gap + 1 bottom-anchored line (76.5px) = 116.5px -> 13% anchor.
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 0, 1.0, false, 150),
            13
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 8, 1.0, false, 150),
            5
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 20, 1.0, false, 150),
            0
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 0, 2.0, false, 150),
            22
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 0, 1.0, false, 3),
            3
        );
        assert_eq!(
            secondary_subtitle_titlebar_clearance(video, 36., 0, 1.0, true, 150),
            0
        );
    }

    #[test]
    fn floating_dock_bar_anchors_via_bottom_inset_for_standard_and_floating_styles() {
        use gpui::{Length, Position, Styled, div, px};

        for geom in [
            super::FloatingDockGeometry {
                margin_bottom: 0.0,
                margin_x: 0.0,
                max_width: None,
                capsule: false,
            },
            super::FloatingDockGeometry {
                margin_bottom: 8.0,
                margin_x: 12.0,
                max_width: Some(760.0),
                capsule: true,
            },
        ] {
            let mut bar = super::floating_dock_bar(geom, 58.0, div());
            let style = bar.style();
            assert_eq!(style.position, Some(Position::Absolute));
            assert_eq!(
                style.inset.top, None,
                "dock must anchor via bottom inset, not top floor"
            );
            assert_eq!(
                style.inset.bottom,
                Some(Length::Definite(px(geom.margin_bottom).into()))
            );
            assert_eq!(
                style.inset.left,
                Some(Length::Definite(px(geom.margin_x).into()))
            );
            assert_eq!(
                style.inset.right,
                Some(Length::Definite(px(geom.margin_x).into()))
            );
        }
    }

    #[test]
    fn docked_dock_bar_uses_non_shrinking_in_flow_layout_with_opaque_backing() {
        use gpui::{Length, Overflow, Position, Styled, div, px};

        let tokens = crate::theme::ThemeTokens::default();
        let mut bar = super::docked_dock_bar(58.0, tokens, div());
        let style = bar.style();
        assert_eq!(style.position, Some(Position::Relative));
        assert_eq!(style.flex_shrink, Some(0.0));
        assert_eq!(style.size.height, Some(Length::Definite(px(58.0).into())));
        assert_eq!(style.inset.bottom, None);
        assert_ne!(
            style.overflow.y,
            Some(Overflow::Hidden),
            "docked bar must not clip timeline hover preview bubble above it"
        );
        assert!(
            tokens.window_bg.a >= 0.99,
            "docked bar backing must stay opaque so macOS desktop never bleeds through"
        );
    }

    #[test]
    fn flow_docked_viewport_and_dock_meet_seamlessly_across_fractional_dpis() {
        // Mirrors GPUI 0.3.0 Taffy flex-column layout for `player`:
        //   child 0: `#video` (`flex_1().min_h(0)`) -> height `row_dp - dock_h_dp`
        //   child 1: `docked_dock_bar` (`flex_none().h(dock_h)`) -> height `dock_h_dp`
        let round_half_toward_zero = |v: f32| (v.abs() - 0.5_f32).ceil().copysign(v);
        let round_to_dp = |logical: f32, scale: f32| round_half_toward_zero(logical * scale);
        let round_stroke_to_dp = |logical: f32, scale: f32| {
            if logical == 0.0 {
                0.0
            } else {
                round_to_dp(logical.max(0.0), scale).max(1.0)
            }
        };

        let scales = [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0];
        let dock_heights = [36.0_f32, 40.0, 44.0, 56.0, 58.0, 65.0, 72.0];
        // Include 0.0 (fullscreen / frameless) and docked Windows/macOS titlebars across UI sizes.
        let titlebars = [0.0_f32, 30.0, 32.0, 36.0, 40.0];
        let mut client_heights: Vec<u32> = (300..=1450).step_by(7).collect();
        client_heights.extend([720, 721, 900, 1080, 1440, 1575, 2160]);

        for scale in scales {
            for &client_h in &client_heights {
                let win_h = client_h as f32 / scale;
                let avail_h = win_h * scale;
                for titlebar_h in titlebars {
                    let titlebar_dp = if titlebar_h > 0.0 {
                        round_to_dp(titlebar_h, scale)
                    } else {
                        0.0
                    };
                    let player_dp = avail_h - titlebar_dp;
                    for dock_h in dock_heights {
                        let dock_h_dp = round_to_dp(dock_h, scale);
                        let video_h_dp = player_dp - dock_h_dp;
                        let border_top_dp = round_stroke_to_dp(1.0, scale);

                        let video_top = round_half_toward_zero(titlebar_dp);
                        let video_bottom = round_half_toward_zero(titlebar_dp + video_h_dp);
                        let dock_top = round_half_toward_zero(titlebar_dp + video_h_dp);
                        let dock_bottom =
                            round_half_toward_zero(titlebar_dp + video_h_dp + dock_h_dp);

                        // 1. Zero 1px seam or overlap between `#video` and `docked_dock_bar`.
                        assert_eq!(
                            video_bottom, dock_top,
                            "video/dock seam at scale={scale} client_h={client_h} titlebar={titlebar_h} dock_h={dock_h}"
                        );
                        // 2. Zero 1px bottom gap or overflow against client bottom edge (#301/#303).
                        assert_eq!(
                            dock_bottom as u32, client_h,
                            "flow-docked bar bottom drifted at scale={scale} client_h={client_h} titlebar={titlebar_h} dock_h={dock_h}"
                        );
                        // 3. Paint-stage `Window::snap_bounds` preserves both edges.
                        let logical_video_top = video_top / scale;
                        let logical_video_h = (video_bottom - video_top) / scale;
                        assert_eq!(
                            round_to_dp(logical_video_top + logical_video_h, scale),
                            dock_top,
                            "painted video bottom drifted at scale={scale} client_h={client_h} dock_h={dock_h}"
                        );
                        let logical_dock_top = dock_top / scale;
                        let logical_dock_h = (dock_bottom - dock_top) / scale;
                        assert_eq!(
                            round_to_dp(logical_dock_top + logical_dock_h, scale) as u32,
                            client_h,
                            "painted dock bottom drifted at scale={scale} client_h={client_h} dock_h={dock_h}"
                        );
                        // 4. Inner `dock_bounds` stays within window height.
                        let canvas_top = round_half_toward_zero(dock_top + border_top_dp) / scale;
                        let canvas_h = (round_half_toward_zero(dock_bottom)
                            - round_half_toward_zero(dock_top + border_top_dp))
                            / scale;
                        assert!(
                            canvas_top + canvas_h <= win_h + 0.01,
                            "flow-docked dock_bounds exceeded window height at scale={scale} client_h={client_h} dock_h={dock_h}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bottom_anchored_dock_closes_bottom_edge_without_gap_or_overflow_across_fractional_dpis() {
        // Mirrors GPUI 0.3.0's `TaffyLayoutEngine` & `Window::snap_bounds` rounding:
        // half-toward-zero pre-snapping of authored lengths, unrounded Taffy bottom-inset
        // positioning (`area_height - bottom_dp - dock_h_dp`), and `Bounds::from_corners`
        // far-edge snapping.
        let round_half_toward_zero = |v: f32| (v.abs() - 0.5_f32).ceil().copysign(v);
        let round_to_dp = |logical: f32, scale: f32| round_half_toward_zero(logical * scale);
        let round_stroke_to_dp = |logical: f32, scale: f32| {
            if logical == 0.0 {
                0.0
            } else {
                round_to_dp(logical.max(0.0), scale).max(1.0)
            }
        };

        // Regression coverage for #301 & #303 (2K 2560x1440 @ 125% Standard 58pt dock = 72.5dp,
        // 1080p @ 125%, 1575px @ 175%, Large 65pt @ 125%/150%, plus windowed & custom heights).
        let scales = [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0];
        let dock_heights = [
            36.0_f32, 40.0, 44.0, 56.0, 58.0, 65.0, 72.0, 35.0, 57.0, 59.0,
        ];
        let titlebars = [0.0_f32, 30.0, 32.0, 36.0, 40.0];
        let mut client_heights: Vec<u32> = (300..=1450).step_by(7).collect();
        client_heights.extend([720, 721, 900, 1080, 1440, 1575, 2160]);

        for scale in scales {
            for &client_h in &client_heights {
                let win_h = client_h as f32 / scale;
                let avail_h = win_h * scale;
                for titlebar_h in titlebars {
                    let titlebar_dp = if titlebar_h > 0.0 {
                        round_to_dp(titlebar_h, scale)
                    } else {
                        0.0
                    };
                    let video_size_dp = avail_h - titlebar_dp;
                    for dock_h in dock_heights {
                        let dock_h_dp = round_to_dp(dock_h, scale);
                        let border_top_dp = round_stroke_to_dp(1.0, scale);

                        // Edge-flush Standard dock (`margin_bottom = 0`): Taffy places the dock
                        // at `area_height - dock_h_dp`, so its snapped bottom edge lands on exact
                        // `client_h` with zero 1px gap and zero 1px overflow.
                        let abs_top = titlebar_dp + (video_size_dp - dock_h_dp);
                        let abs_far = abs_top + dock_h_dp;
                        let snapped_top = round_half_toward_zero(abs_top);
                        let snapped_bottom = round_half_toward_zero(abs_far);
                        assert_eq!(
                            snapped_bottom as u32, client_h,
                            "edge-flush dock bottom drifted at scale={scale} client_h={client_h} titlebar={titlebar_h} dock_h={dock_h}"
                        );

                        // Paint-stage `Window::snap_bounds` preserves the exact bottom edge.
                        let logical_top = snapped_top / scale;
                        let logical_h = (snapped_bottom - snapped_top) / scale;
                        let paint_bottom = round_to_dp(logical_top + logical_h, scale);
                        assert_eq!(
                            paint_bottom as u32, client_h,
                            "painted dock quad bottom drifted at scale={scale} client_h={client_h} dock_h={dock_h}"
                        );

                        // Inner `dock_bounds` canvas (inside `border_t_1`) stays strictly within
                        // `window.viewport_size().height` (0.5pt harness tolerance).
                        let canvas_top = round_half_toward_zero(abs_top + border_top_dp) / scale;
                        let canvas_h = (round_half_toward_zero(abs_far)
                            - round_half_toward_zero(abs_top + border_top_dp))
                            / scale;
                        assert!(
                            canvas_top + canvas_h <= win_h + 0.01,
                            "dock_bounds exceeded window height at scale={scale} client_h={client_h} dock_h={dock_h}: {} > {win_h}",
                            canvas_top + canvas_h
                        );

                        // `side_dir_drawer` uses `.bottom(px(dock_h))`, meeting the dock's top
                        // edge on the exact same physical pixel row.
                        let drawer_bottom =
                            round_half_toward_zero(titlebar_dp + (video_size_dp - dock_h_dp));
                        assert_eq!(drawer_bottom, snapped_top);
                    }
                }
            }
        }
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
    fn surface_probe_preserves_valid_measurements_during_transient_invalid_layout() {
        let rect = VideoRect([1., 2., 800., 600.]);
        let original = SurfaceProbeState::default().sample(rect, [800., 600.], 1., None);
        assert_eq!(
            original.sample(VideoRect([1., 2., -1., 600.]), [-1., 600.], 1., None),
            original
        );
        assert_eq!(
            original.sample(rect, [f64::NAN, 600.], f64::INFINITY, None),
            original
        );
        let invalid = VideoRect([0., f64::NAN, 800., 600.]);
        assert_eq!(original.sample(invalid, [800., 600.], 1., None), original);
        let resized = original.sample(invalid, [900., 600.], 1., None);
        assert_eq!(resized.rect, Some(rect));
        assert_eq!(resized.window_size, Some([900., 600.]));
        assert_eq!(
            original.sample(VideoRect([0.; 4]), [0.; 2], 1., None).rect,
            Some(VideoRect([0.; 4]))
        );
    }

    #[test]
    fn bounds_probe_republishes_window_dpi_and_video_changes_at_a_fixed_rect() {
        let rect = VideoRect([0., 0., 852., 480.]);
        let win = [852., 480.];
        let initial = SurfaceProbeState::default().sample(rect, win, 2., None);
        assert_eq!(initial.rect, Some(rect));
        assert_eq!(initial.scale, Some(2.));
        assert_eq!(initial.sample(rect, win, 2., None), initial);
        for resized in [[1272., 480.], [852., 516.]] {
            let opened = initial.sample(rect, resized, 2., None);
            assert_ne!(opened, initial);
            assert_eq!(opened.sample(rect, win, 2., None), initial);
        }
        let dpi = initial.sample(rect, win, 1., None);
        assert_ne!(dpi, initial);
        assert_eq!(dpi.scale, Some(1.));
        let playing = initial.sample(rect, win, 2., Some((1920., 1080.)));
        assert_ne!(playing, initial);
        assert_ne!(playing.sample(rect, win, 2., Some((1080., 1920.))), playing);
        assert_eq!(playing.sample(rect, win, 2., None), initial);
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
        let avail = crate::ui::kit::dock_panel::panel_area_height(300.0, true, 36.0);
        assert_eq!(avail, 264.0);
        let drawer_h = iris_app::compute_bottom_drawer_height(avail);
        assert!(drawer_h < avail, "drawer must not clip inside container");
        assert!(
            avail - drawer_h >= iris_app::BOTTOM_DRAWER_TOP_CLEARANCE - 0.5,
            "clickable top scrim clearance must remain visible (avail={avail}, drawer_h={drawer_h})"
        );

        // Fullscreen / floating chrome uses full window height.
        let avail_fs = crate::ui::kit::dock_panel::panel_area_height(800.0, false, 36.0);
        assert_eq!(avail_fs, 800.0);
        assert_eq!(iris_app::compute_bottom_drawer_height(avail_fs), 496.0);
    }

    #[test]
    fn workbench_hide_toggles_visibility_and_invalidates_cached_rect_without_resetting_image() {
        let mut vp = super::Viewport::new(None);
        vp.probe.set(SurfaceProbeState {
            rect: Some(VideoRect([0., 0., 640., 360.])),
            ..Default::default()
        });
        vp.image
            .toggle_actual_size([640., 360.], [1920., 1080.], 2.0);
        let saved_image = vp.image;

        assert!(!vp.is_hidden_for_workbench());
        vp.set_hidden_for_workbench(true);
        assert!(vp.is_hidden_for_workbench());
        assert!(vp.probe.get().rect.is_none());
        assert_eq!(vp.image, saved_image);

        // Idempotent second call leaves state unchanged.
        vp.probe.set(SurfaceProbeState {
            rect: Some(VideoRect([1., 1., 10., 10.])),
            ..Default::default()
        });
        vp.set_hidden_for_workbench(true);
        assert!(vp.probe.get().rect.is_some());

        // Revealing clears cached rect so the next bounds probe restores native bounds.
        vp.set_hidden_for_workbench(false);
        assert!(!vp.is_hidden_for_workbench());
        assert!(vp.probe.get().rect.is_none());
        assert_eq!(vp.image, saved_image);
    }

    #[test]
    fn clear_viewport_gestures_and_workbench_hide_clear_all_three_origins() {
        let mut vp = super::Viewport::new(None);
        let p = gpui::point(gpui::px(10.), gpui::px(20.));
        assert!(!vp.clear_viewport_gestures());

        vp.drag_origin = Some(p);
        vp.pending_win_drag_origin = Some(p);
        vp.pending_click_origin = Some(p);
        assert!(vp.clear_viewport_gestures());
        assert!(vp.drag_origin.is_none());
        assert!(vp.pending_win_drag_origin.is_none());
        assert!(vp.pending_click_origin.is_none());

        // Hiding viewport for custom workbench also clears all active gesture origins.
        vp.drag_origin = Some(p);
        vp.pending_win_drag_origin = Some(p);
        vp.pending_click_origin = Some(p);
        vp.set_hidden_for_workbench(true);
        assert!(vp.drag_origin.is_none());
        assert!(vp.pending_win_drag_origin.is_none());
        assert!(vp.pending_click_origin.is_none());
    }

    #[test]
    fn viewport_wheel_handles_shift_remapped_horizontal_delta_for_all_actions() {
        use super::{ViewportWheelOutcome, resolve_viewport_wheel};
        use crate::ui::state::ScrubState;
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point};
        use iris_core::input::InputContext;
        use iris_core::library::Kind;
        use iris_core::settings::{MouseAction, SideButtonsMode, VideoWheel, WheelAction};

        let make_ctx = |media, shift_wheel| InputContext {
            media,
            zoomed: false,
            overlay: false,
            video_wheel: VideoWheel::Volume,
            ctrl_wheel: WheelAction::Speed,
            shift_wheel,
            middle_click: MouseAction::ToggleFullscreen,
            video_double_click: MouseAction::ToggleFullscreen,
            side_buttons: SideButtonsMode::MediaPrevNext,
            single_click_pause: true,
            photo_double_click_actual: true,
        };
        let shift_lines = |x| ScrollEvent {
            delta: ScrollDelta::Lines(point(x, 0.)),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut scrub = ScrubState::default();

        // Video: all Shift + Wheel actions respond to horizontal delta emitted by Windows/macOS.
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Video), WheelAction::Seek),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::SeekStep(1.)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(-3.),
                make_ctx(Some(Kind::Video), WheelAction::Seek),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::SeekStep(-1.)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Video), WheelAction::Volume),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::VolumeBy(6.)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(-3.),
                make_ctx(Some(Kind::Video), WheelAction::Volume),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::VolumeBy(-6.)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Video), WheelAction::Speed),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::SpeedStep(1)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(-3.),
                make_ctx(Some(Kind::Video), WheelAction::Speed),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::SpeedStep(-1)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Video), WheelAction::Zoom),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::Zoom(0.25)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(-3.),
                make_ctx(Some(Kind::Video), WheelAction::Zoom),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::Zoom(-0.25)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Video), WheelAction::None),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::Ignored
        );

        // Audio supports Seek/Volume/Speed, ignores Zoom.
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Audio), WheelAction::Volume),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::VolumeBy(6.)
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Audio), WheelAction::Zoom),
                false,
                &mut scrub,
            ),
            ViewportWheelOutcome::Ignored
        );

        // Photo: Shift+Wheel=Zoom zooms even in width-fit mode; plain wheel pans vertically.
        assert_eq!(
            resolve_viewport_wheel(
                &shift_lines(3.),
                make_ctx(Some(Kind::Photo), WheelAction::Zoom),
                true,
                &mut scrub,
            ),
            ViewportWheelOutcome::Zoom(0.25)
        );
        let plain_vertical = ScrollEvent {
            delta: ScrollDelta::Lines(point(0., 3.)),
            ..Default::default()
        };
        assert_eq!(
            resolve_viewport_wheel(
                &plain_vertical,
                make_ctx(Some(Kind::Photo), WheelAction::Zoom),
                true,
                &mut scrub,
            ),
            ViewportWheelOutcome::PanWidth(60.)
        );
    }

    #[test]
    fn viewport_wheel_handles_ctrl_shift_trackpad_and_unshifted_horizontal_guard() {
        use super::{ViewportWheelOutcome, resolve_viewport_wheel};
        use crate::ui::state::ScrubState;
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point, px};
        use iris_core::input::InputContext;
        use iris_core::library::Kind;
        use iris_core::settings::{MouseAction, SideButtonsMode, VideoWheel, WheelAction};

        let ctx = InputContext {
            media: Some(Kind::Video),
            zoomed: false,
            overlay: false,
            video_wheel: VideoWheel::Volume,
            ctrl_wheel: WheelAction::Zoom,
            shift_wheel: WheelAction::Seek,
            middle_click: MouseAction::ToggleFullscreen,
            video_double_click: MouseAction::ToggleFullscreen,
            side_buttons: SideButtonsMode::MediaPrevNext,
            single_click_pause: true,
            photo_double_click_actual: true,
        };
        let mut scrub = ScrubState::default();

        // Ctrl + Shift + Wheel on Windows also arrives in delta.x; Ctrl takes precedence.
        let ctrl_shift_lines = ScrollEvent {
            delta: ScrollDelta::Lines(point(3., 0.)),
            modifiers: Modifiers {
                control: true,
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve_viewport_wheel(&ctrl_shift_lines, ctx, false, &mut scrub),
            ViewportWheelOutcome::Zoom(0.25)
        );

        // Unshifted horizontal wheel / trackpad swipe does not trigger vertical video_wheel.
        let unshifted_horiz = ScrollEvent {
            delta: ScrollDelta::Lines(point(3., 0.)),
            ..Default::default()
        };
        assert_eq!(
            resolve_viewport_wheel(&unshifted_horiz, ctx, false, &mut scrub),
            ViewportWheelOutcome::Ignored
        );

        // Trackpad vertical scroll with Shift held keeps vertical axis and accumulates cleanly.
        let shift_vertical_px = |y| ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(2.), px(y))),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        };
        assert_eq!(
            resolve_viewport_wheel(&shift_vertical_px(20.), ctx, false, &mut scrub),
            ViewportWheelOutcome::Consumed
        );
        assert_eq!(
            resolve_viewport_wheel(&shift_vertical_px(16.), ctx, false, &mut scrub),
            ViewportWheelOutcome::SeekStep(1.)
        );

        // Precise horizontal scroll with Shift held (e.g. smooth-scroll driver) also accumulates.
        let shift_horiz_px = |x, phase| ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(x), px(0.))),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            touch_phase: phase,
            ..Default::default()
        };
        assert_eq!(
            resolve_viewport_wheel(
                &shift_horiz_px(20., TouchPhase::Moved),
                ctx,
                false,
                &mut scrub
            ),
            ViewportWheelOutcome::Consumed
        );
        // Gesture end with zero delta clears remainder instead of carrying over.
        assert_eq!(
            resolve_viewport_wheel(
                &shift_horiz_px(0., TouchPhase::Ended),
                ctx,
                false,
                &mut scrub
            ),
            ViewportWheelOutcome::Ignored
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_horiz_px(20., TouchPhase::Moved),
                ctx,
                false,
                &mut scrub
            ),
            ViewportWheelOutcome::Consumed
        );
        assert_eq!(
            resolve_viewport_wheel(
                &shift_horiz_px(16., TouchPhase::Moved),
                ctx,
                false,
                &mut scrub
            ),
            ViewportWheelOutcome::SeekStep(1.)
        );
    }
}
