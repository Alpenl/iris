//! Chrome auto-hide (fullscreen and windowed Floating), layout measurement probes,
//! fullscreen sidebar edge hover, window geometry / Fit-to-Video coordination, and
//! toast/OSD feedback timers.

mod geometry;
mod pointer;
mod shell;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, Pixels, Point, SharedString, Size, Window, px};
use iris_app::{
    EffectiveShellConfig, FIT_ASPECT_DEADBAND, InitialWindowState, MIN_WINDOW_SIZE,
    SidebarWidthParams, WindowFitAnchor, aspect_within_deadband, compute_fitted_window_rect,
    effective_video_display_size, resolve_responsive_sidebar_width, resolve_sidebar_layout_mode,
};
use iris_core::library::Kind;
use iris_core::settings::{DEFAULT_WINDOW_SIZE, Side};

use self::geometry::{
    ActiveVideoFit, FullscreenExitContext, FullscreenTransitionAction, PresetResizeInput,
    WindowCycleInput, WindowCyclePlan, WindowFitInput, WindowGeometryState, WindowRect,
    WindowSnapshotInput,
};
pub(super) use self::pointer::render_top_pill;
use self::shell::should_poll_titlebar_hover;
pub(in crate::ui) use self::shell::{
    AppMenuVerticalAnchor, FloatingDockGeometry, compute_app_menu_placement,
    compute_dock_available_width, resolve_floating_dock_geometry,
};
use super::WindowShell;
use super::state::{PopoverKind, ScrubState};
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeTokens};

const FULLSCREEN_WAKE_DISTANCE: f32 = 2.0;
/// Extra trigger margin above the bottom dock height so moving toward the bottom edge
/// reveals the dock comfortably without having to hit the exact bottom pixel row.
pub(super) const DOCK_REVEAL_MARGIN: f32 = 24.0;
/// Extra trigger margin above the sidebar bottom fallback bar so moving toward the bottom
/// of the sidebar reveals the bar cleanly without layout shift.
pub(super) const SIDEBAR_BOTTOM_REVEAL_MARGIN: f32 = 10.0;

fn bounds_to_window_rect(bounds: Bounds<Pixels>) -> WindowRect {
    WindowRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        w: f32::from(bounds.size.width),
        h: f32::from(bounds.size.height),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DockRevealZoneInput {
    pub(super) pos: Point<Pixels>,
    pub(super) viewport: Size<Pixels>,
    pub(super) dock_h: f32,
    pub(super) floating_bottom_gap: f32,
    pub(super) dock_bounds: Option<Bounds<Pixels>>,
    pub(super) filmstrip_bounds: Option<Bounds<Pixels>>,
    pub(super) sidebar_side: Side,
    pub(super) excluded_sidebar_w: f32,
}

/// Returns whether `pos` lies inside the bottom dock reveal hotzone (or over the already-visible
/// dock / photo filmstrip), excluding the open sidebar's horizontal span so scrolling to the
/// bottom of the sidebar never pops up the bottom dock.
pub(super) fn pointer_in_dock_reveal_zone(input: DockRevealZoneInput) -> bool {
    if input.dock_bounds.is_some_and(|b| b.contains(&input.pos))
        || input
            .filmstrip_bounds
            .is_some_and(|b| b.contains(&input.pos))
    {
        return true;
    }
    let vp_w = f32::from(input.viewport.width);
    let vp_h = f32::from(input.viewport.height);
    let x = f32::from(input.pos.x);
    let y = f32::from(input.pos.y);
    if !vp_w.is_finite()
        || !vp_h.is_finite()
        || vp_w <= 0.
        || vp_h <= 0.
        || !x.is_finite()
        || !y.is_finite()
        || x < 0.
        || x > vp_w
        || y < 0.
        || y > vp_h
    {
        return false;
    }
    let excl = if input.excluded_sidebar_w.is_finite() {
        input.excluded_sidebar_w.max(0.)
    } else {
        0.
    };
    if excl > 0. {
        let in_sidebar_x = match input.sidebar_side {
            Side::Left => x < excl,
            Side::Right => x > vp_w - excl,
        };
        if in_sidebar_x {
            return false;
        }
    }
    let dock_h = if input.dock_h.is_finite() {
        input.dock_h.max(0.)
    } else {
        0.
    };
    if dock_h <= 0. {
        return false;
    }
    let gap = if input.floating_bottom_gap.is_finite() {
        input.floating_bottom_gap.max(0.)
    } else {
        0.
    };
    let zone_h = (dock_h + gap + DOCK_REVEAL_MARGIN).min(vp_h * 0.45);
    y >= vp_h - zone_h
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SidebarBottomZoneInput {
    pub(super) pos: Point<Pixels>,
    pub(super) viewport: Size<Pixels>,
    pub(super) sidebar_side: Side,
    pub(super) sidebar_w: f32,
    pub(super) sidebar_bottom_inset: f32,
    pub(super) bar_h: f32,
    pub(super) bar_bounds: Option<Bounds<Pixels>>,
}

/// Returns whether `pos` lies inside the sidebar bottom bar hotzone (or over the already-visible
/// sidebar bottom overlay), strictly scoped to the open sidebar's horizontal span so hovering
/// the video area never pops up the sidebar bottom bar.
pub(super) fn pointer_in_sidebar_bottom_zone(input: SidebarBottomZoneInput) -> bool {
    if input.bar_bounds.is_some_and(|b| b.contains(&input.pos)) {
        return true;
    }
    let vp_w = f32::from(input.viewport.width);
    let vp_h = f32::from(input.viewport.height);
    let x = f32::from(input.pos.x);
    let y = f32::from(input.pos.y);
    if !vp_w.is_finite()
        || !vp_h.is_finite()
        || vp_w <= 0.
        || vp_h <= 0.
        || !x.is_finite()
        || !y.is_finite()
        || x < 0.
        || x > vp_w
        || y < 0.
        || y > vp_h
    {
        return false;
    }
    let sb_w = if input.sidebar_w.is_finite() {
        input.sidebar_w.max(0.)
    } else {
        0.
    };
    if sb_w <= 0. {
        return false;
    }
    let in_sidebar_x = match input.sidebar_side {
        Side::Left => x < sb_w,
        Side::Right => x > (vp_w - sb_w).max(0.),
    };
    if !in_sidebar_x {
        return false;
    }
    let bar_h = if input.bar_h.is_finite() {
        input.bar_h.max(0.)
    } else {
        0.
    };
    if bar_h <= 0. {
        return false;
    }
    let bottom_inset = if input.sidebar_bottom_inset.is_finite() {
        input.sidebar_bottom_inset.max(0.)
    } else {
        0.
    };
    let bottom_y = (vp_h - bottom_inset).max(0.);
    if bottom_y <= 0. {
        return false;
    }
    let zone_h = (bar_h + SIDEBAR_BOTTOM_REVEAL_MARGIN).min(bottom_y * 0.45);
    y >= bottom_y - zone_h && y <= bottom_y
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryPopup {
    Hidden,
    Hover,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectoryZone {
    Outside,
    Edge,
    Panel,
}

impl DirectoryZone {
    fn at(
        position: Point<Pixels>,
        viewport: Size<Pixels>,
        dock_h: Pixels,
        side: Side,
        panel_w: Pixels,
    ) -> Self {
        if position.x < px(0.)
            || position.x >= viewport.width
            || position.y < px(0.)
            || position.y >= viewport.height - dock_h
        {
            return Self::Outside;
        }
        let distance = match side {
            Side::Left => position.x,
            Side::Right => viewport.width - position.x,
        };
        if distance <= px(4.) {
            Self::Edge
        } else if distance <= panel_w {
            Self::Panel
        } else {
            Self::Outside
        }
    }
}

impl DirectoryPopup {
    pub(super) fn is_open(self) -> bool {
        self != Self::Hidden
    }

    fn on_pointer(self, previous: DirectoryZone, current: DirectoryZone) -> Self {
        match self {
            Self::Hidden if current == DirectoryZone::Edge && previous != DirectoryZone::Edge => {
                Self::Hover
            }
            Self::Hover if current == DirectoryZone::Outside => Self::Hidden,
            _ => self,
        }
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) struct ToolbarButtonProbe {
    pub(super) plugin_id: String,
    pub(super) id: String,
    pub(super) action_id: String,
    pub(super) bounds: Bounds<Pixels>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
type ToolbarButtonProbes = Rc<std::cell::RefCell<Vec<ToolbarButtonProbe>>>;

#[cfg(any(debug_assertions, feature = "devtools"))]
type PhotoButtonProbes = Rc<std::cell::RefCell<Vec<(&'static str, usize, Bounds<Pixels>)>>>;

/// Measure the button itself, clipped to the current dock or scroll viewport.
/// The absolute canvas contributes no width and does not register a hit target.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) fn toolbar_button_probe(
    probes: &ToolbarButtonProbes,
    plugin_id: &str,
    button: &iris_api::ToolbarButton,
) -> impl gpui::IntoElement + use<> {
    use gpui::Styled;

    let probes = probes.clone();
    let plugin_id = plugin_id.to_owned();
    let id = button.id.clone();
    let action_id = button.action_id.clone();
    gpui::canvas(
        move |rect, window, _| {
            let bounds = rect.intersect(&window.content_mask().bounds);
            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                probes.borrow_mut().push(ToolbarButtonProbe {
                    plugin_id,
                    id,
                    action_id,
                    bounds,
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Shared layout probes written during GPUI prepaint for hit-testing, popovers, and devtools.
#[derive(Clone, Default)]
pub(super) struct LayoutProbes {
    pub(super) progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) preview_painted: Rc<Cell<Option<(gpui::ImageId, u32)>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) directory_covers: Rc<std::cell::RefCell<Vec<(usize, usize)>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) photo_buttons: PhotoButtonProbes,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) retry_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) photo_sort: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) dock_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) sidebar_bottom_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) filmstrip_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sub: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_audio: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_speed: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_photo_zoom: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_loop: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_more: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_variants: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_plugin_overflow: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) toolbar_buttons: ToolbarButtonProbes,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) toolbar_overflow_buttons: ToolbarButtonProbes,
    pub(super) anchor_presets: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_toggle: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_titlebar_app_menu: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_app_menu: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl LayoutProbes {
    /// Resets every per-frame anchor before child canvases write the current frame's bounds so
    /// hidden controls (empty-state dock, collapsed popovers, etc.) never leave stale rectangles.
    pub(super) fn reset_frame_anchors(&self) {
        self.progress_bounds.set(None);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        self.preview_painted.set(None);
        self.vol_bounds.set(None);
        self.dock_bounds.set(None);
        self.sidebar_bottom_bounds.set(None);
        self.filmstrip_bounds.set(None);
        self.info_bounds.set(None);
        self.anchor_sub.set(None);
        self.anchor_audio.set(None);
        self.anchor_speed.set(None);
        self.anchor_photo_zoom.set(None);
        self.anchor_loop.set(None);
        self.anchor_more.set(None);
        self.anchor_variants.set(None);
        self.anchor_plugin_overflow.set(None);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.directory_covers.borrow_mut().clear();
            self.photo_buttons.borrow_mut().clear();
            self.retry_settings.set(None);
            self.photo_sort.set(None);
            self.toolbar_buttons.borrow_mut().clear();
            self.toolbar_overflow_buttons.borrow_mut().clear();
        }
        self.anchor_presets.set(None);
        self.anchor_settings.set(None);
        self.anchor_sidebar_toggle.set(None);
        self.anchor_titlebar_app_menu.set(None);
        self.anchor_sidebar_app_menu.set(None);
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        match kind {
            PopoverKind::Subtitles => self.anchor_sub.get(),
            PopoverKind::Audio => self.anchor_audio.get(),
            PopoverKind::Speed => self.anchor_speed.get(),
            PopoverKind::PhotoZoom => self.anchor_photo_zoom.get(),
            PopoverKind::PlaybackMode => self.anchor_loop.get(),
            PopoverKind::More => self.anchor_more.get(),
            PopoverKind::Variants => self.anchor_variants.get(),
            PopoverKind::PluginOverflow => self.anchor_plugin_overflow.get(),
            PopoverKind::Presets => self.anchor_presets.get(),
        }
    }
}

/// Transient toast and OSD feedback banner state with monotonic generation tokens.
#[derive(Default)]
pub(in crate::ui) struct FeedbackState {
    toast: Option<SharedString>,
    toast_is_error: bool,
    toast_seq: u64,
    toast_for_media: bool,
    osd: Option<SharedString>,
    osd_seq: u64,
}

impl FeedbackState {
    pub(super) fn set_toast(&mut self, msg: SharedString, is_error: bool) -> u64 {
        self.toast_for_media = false;
        self.toast = Some(msg);
        self.toast_is_error = is_error;
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toast_seq
    }

    pub(super) fn clear_toast_if_seq(&mut self, seq: u64) -> bool {
        if self.toast_seq == seq {
            self.toast = None;
            self.toast_is_error = false;
            true
        } else {
            false
        }
    }

    pub(super) fn dismiss_media_toast(&mut self) {
        if self.toast_for_media {
            self.dismiss_toast();
        }
    }

    pub(super) fn dismiss_toast(&mut self) {
        self.toast_for_media = false;
        self.toast = None;
        self.toast_is_error = false;
        self.toast_seq = self.toast_seq.wrapping_add(1);
    }

    pub(super) fn set_osd(&mut self, msg: SharedString) -> u64 {
        self.osd = Some(msg);
        self.osd_seq = self.osd_seq.wrapping_add(1);
        self.osd_seq
    }

    pub(super) fn clear_osd_if_seq(&mut self, seq: u64) -> bool {
        if self.osd_seq == seq {
            self.osd = None;
            true
        } else {
            false
        }
    }

    /// Active feedback banner to render: `(message, is_toast, is_error)`.
    /// Toast takes priority over transient OSD.
    pub(super) fn active_banner(&self) -> Option<(SharedString, bool, bool)> {
        self.toast
            .clone()
            .map(|msg| (msg, true, self.toast_is_error))
            .or_else(|| self.osd.clone().map(|msg| (msg, false, false)))
    }

    pub(in crate::ui) fn toast(&self) -> Option<&SharedString> {
        self.toast.as_ref()
    }

    pub(in crate::ui) fn osd(&self) -> Option<&SharedString> {
        self.osd.as_ref()
    }
}

/// Playback timeline repaint throttling and devtools render counter.
pub(in crate::ui) struct RenderThrottleState {
    last_render_sec: i64,
    last_render_bar_px: i32,
    last_render_cache_px: i32,
    last_cache_tick: Instant,
    last_bar_tick: Instant,
    render_count: Cell<u64>,
    still_scheduled: Cell<bool>,
    /// Last GPUI scene's generation and whether it left the media surface exposed.
    /// This records the scene decision, not a presentation acknowledgment.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) viewport_scene: Cell<Option<(u64, bool)>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) context_menu_scene: Cell<bool>,
}

impl RenderThrottleState {
    fn new(now: Instant) -> Self {
        Self {
            last_render_sec: -1,
            last_render_bar_px: -1,
            last_render_cache_px: -1,
            last_cache_tick: now,
            last_bar_tick: now,
            render_count: Cell::new(0),
            still_scheduled: Cell::new(false),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            viewport_scene: Cell::new(None),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            context_menu_scene: Cell::new(false),
        }
    }

    pub(in crate::ui) fn reset(&mut self) {
        self.last_render_sec = -1;
        self.last_render_bar_px = -1;
        self.last_render_cache_px = -1;
        self.still_scheduled.set(false);
    }

    pub(in crate::ui) fn claim_still_redraw(&self) -> bool {
        !self.still_scheduled.replace(true)
    }

    pub(in crate::ui) fn record_render(&self) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        self.viewport_scene.set(None);
        self.render_count
            .set(self.render_count.get().saturating_add(1));
    }

    pub(in crate::ui) fn render_count(&self) -> u64 {
        self.render_count.get()
    }

    pub(in crate::ui) fn should_repaint_position(
        &mut self,
        sec: i64,
        bar_px: i32,
        now: Instant,
        min_interval: Duration,
    ) -> bool {
        let sec_changed = sec != self.last_render_sec;
        let bar_moved = bar_px != self.last_render_bar_px
            && now.saturating_duration_since(self.last_bar_tick) >= min_interval;
        if sec_changed || bar_moved {
            self.last_render_sec = sec;
            self.last_render_bar_px = bar_px;
            self.last_bar_tick = now;
            true
        } else {
            false
        }
    }

    pub(in crate::ui) fn should_repaint_cache(
        &mut self,
        cache_px: i32,
        now: Instant,
        min_interval: Duration,
    ) -> bool {
        if cache_px != self.last_render_cache_px
            && now.saturating_duration_since(self.last_cache_tick) >= min_interval
        {
            self.last_render_cache_px = cache_px;
            self.last_cache_tick = now;
            true
        } else {
            false
        }
    }
}

/// Window chrome state: fullscreen & Floating visibility, hover hotzones, scrub state,
/// window geometry state machine, feedback banners, and render throttling.
pub(super) struct WindowChromeState {
    pub(super) probes: LayoutProbes,
    pub(super) scrub: ScrubState,
    pub(in crate::ui) geometry: WindowGeometryState,
    pub(in crate::ui) feedback: FeedbackState,
    pub(in crate::ui) render: RenderThrottleState,
    pub(in crate::ui) cached_shell_config: EffectiveShellConfig,
    pub(super) chrome_visible: bool,
    pub(super) cursor_visible: bool,
    pub(super) titlebar_hover: bool,
    pub(in crate::ui) sidebar_bottom_hover: bool,
    pub(super) show_remaining: bool,
    pub(super) resizing_dir: Option<(f32, f32)>,
    pub(super) last_cursor_activity: Instant,
    pub(super) hide_armed: bool,
    pub(super) mouse_pos: Option<Point<Pixels>>,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) synth_pointer_active: bool,
    pub(super) traffic_lights_epoch: u64,
    pub(super) _traffic_lights_resync: Option<gpui::Task<()>>,
    pub(super) pending_focus_reconcile: bool,
    pub(in crate::ui) last_viewport_w: f32,
    pub(in crate::ui) last_viewport_h: f32,
    pub(in crate::ui) startup_synced: bool,
    pub(in crate::ui) last_titlebar_hidden: bool,
    pub(in crate::ui) shown_minimal_sidebar_hint: bool,
}

impl WindowChromeState {
    pub(super) fn new(
        now: Instant,
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
        initial_shell_config: EffectiveShellConfig,
    ) -> Self {
        let last_viewport_w = if initial_window.size.0.is_finite() && initial_window.size.0 > 0. {
            initial_window.size.0
        } else {
            DEFAULT_WINDOW_SIZE.0
        };
        let last_viewport_h = if initial_window.size.1.is_finite() && initial_window.size.1 > 0. {
            initial_window.size.1
        } else {
            DEFAULT_WINDOW_SIZE.1
        };
        Self {
            probes: LayoutProbes::default(),
            scrub: ScrubState::default(),
            geometry: WindowGeometryState::new(initial_scale, initial_window, has_saved_size),
            feedback: FeedbackState::default(),
            render: RenderThrottleState::new(now),
            cached_shell_config: initial_shell_config,
            chrome_visible: false,
            cursor_visible: true,
            titlebar_hover: false,
            sidebar_bottom_hover: false,
            show_remaining: false,
            resizing_dir: None,
            last_cursor_activity: now,
            hide_armed: false,
            mouse_pos: None,
            last_pointer_pos: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            synth_pointer_active: false,
            traffic_lights_epoch: 0,
            _traffic_lights_resync: None,
            pending_focus_reconcile: false,
            last_viewport_w,
            last_viewport_h,
            startup_synced: false,
            last_titlebar_hidden: false,
            shown_minimal_sidebar_hint: false,
        }
    }
}

impl WindowShell {
    #[inline]
    pub(in crate::ui) fn is_fullscreen(&self) -> bool {
        self.chrome.geometry.is_fullscreen()
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        self.chrome.probes.popover_anchor(kind)
    }

    pub(super) fn toggle_popover(
        &mut self,
        kind: PopoverKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.toggle_popover(kind);
        self.reconcile_input_focus(window, cx);
        match self.overlays.popover {
            Some(PopoverKind::Presets) => {
                self.wake_cursor(cx);
                let vp_w = f32::from(window.viewport_size().width);
                let t = ThemeTokens::of(cx);
                if self.popover_anchor(PopoverKind::Presets).is_none()
                    && (self.show_overlay_titlebar() || self.has_sidebar_bottom_entries(vp_w, t))
                {
                    let weak = cx.weak_entity();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.overlays.popover == Some(PopoverKind::Presets) {
                                this.notify_ui(cx);
                            }
                        });
                    });
                }
            }
            Some(_) => self.reveal_dock(cx),
            None => {
                self.reconcile_hover_bottom_bars(window, cx);
                self.wake_cursor(cx);
            }
        }
        self.notify_ui(cx);
    }

    pub(super) fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.overlays.close_all();
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.sync_view_timer(cx);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);
    }

    /// True whenever playback chrome reveals on hover overlay: fullscreen OR windowed
    /// `FloatingAutoHide` / `BottomHover` dock during active media playback.
    pub(in crate::ui) fn auto_hide_chrome_active(&self) -> bool {
        self.shell_presentation().dock_auto_hide
    }

    pub(in crate::ui) fn dock_held_by_interaction(&self) -> bool {
        self.overlays
            .popover
            .is_some_and(|p| p != PopoverKind::Presets)
            || self.chrome.scrub.seeking
            || self.chrome.scrub.dragging_volume
            || self.plugin_ui.active_slider_drag.is_some()
    }

    pub(in crate::ui) fn sidebar_bottom_entries_pinned(&self) -> bool {
        super::sidebar::sidebar_bottom_entries_pinned(
            self.shell_presentation().docked_titlebar,
            &self.settings().active_preset,
        )
    }

    pub(in crate::ui) fn sidebar_bottom_held_by_popover(&self) -> bool {
        self.overlays.popover == Some(PopoverKind::Presets)
            || (self.app_menu_visible() && self.overlays.is_app_menu_from_sidebar())
    }

    pub(in crate::ui) fn hover_bottom_bar_visible(&self) -> bool {
        (self.auto_hide_chrome_active() && self.chrome.chrome_visible)
            || self.chrome.sidebar_bottom_hover
    }

    pub(in crate::ui) fn has_sidebar_bottom_entries(
        &self,
        viewport_w: f32,
        t: ThemeTokens,
    ) -> bool {
        if !self.sidebar_is_visible() {
            return false;
        }
        let shell = self.effective_shell_config();
        if !shell.shows_sidebar_entries() {
            return false;
        }
        let floating = self.sidebar_floats();
        let side = self.settings().directory_side;
        let width = self.effective_sidebar_width_for(viewport_w, floating);
        let needs_controls_header = super::sidebar::sidebar_needs_window_controls_header(
            platform::IS_MACOS,
            self.windowed_titlebar_hidden(),
            self.is_fullscreen(),
            side,
        );
        !super::sidebar::can_merge_entries_into_controls_header(
            platform::IS_MACOS,
            shell,
            needs_controls_header,
            width,
            f32::from(t.control_h_sm),
            f32::from(t.control_h_md),
        )
    }

    pub(super) fn pointer_in_sidebar_bottom_zone(
        &self,
        pos: Point<Pixels>,
        viewport: Size<Pixels>,
        t: ThemeTokens,
    ) -> bool {
        let vp_w = f32::from(viewport.width);
        if self.sidebar_is_bottom_drawer() && self.overlays.dir_popup.is_open() {
            return false;
        }
        if !self.has_sidebar_bottom_entries(vp_w, t) || self.sidebar_bottom_entries_pinned() {
            return false;
        }
        let floating = self.sidebar_floats();
        let sidebar_w = self.effective_sidebar_width_for(vp_w, floating);
        let sidebar_bottom_inset = if self.is_fullscreen() && self.chrome.chrome_visible {
            let pres = self.shell_presentation();
            if pres.dock_floating {
                self.effective_dock_height(t) + pres.floating_dock.margin_bottom
            } else {
                0.
            }
        } else {
            0.
        };
        pointer_in_sidebar_bottom_zone(SidebarBottomZoneInput {
            pos,
            viewport,
            sidebar_side: self.settings().directory_side,
            sidebar_w,
            sidebar_bottom_inset,
            bar_h: super::sidebar::sidebar_entries_bar_height(f32::from(t.control_h_sm)),
            bar_bounds: self
                .chrome
                .sidebar_bottom_hover
                .then(|| self.chrome.probes.sidebar_bottom_bounds.get())
                .flatten(),
        })
    }

    pub(super) fn chrome_shown(&self) -> bool {
        !self.auto_hide_chrome_active() || self.chrome.chrome_visible
    }

    /// True when the mouse cursor should remain visible (always visible when windowed,
    /// and independently tracked from the bottom dock in fullscreen).
    pub(in crate::ui) fn cursor_shown(&self) -> bool {
        !self.is_fullscreen() || self.chrome.cursor_visible
    }

    /// True when the fullscreen filename chip at the top corner should be rendered
    /// (revealed either alongside the bottom dock or on top-edge hover).
    pub(in crate::ui) fn fullscreen_name_chip_visible(&self) -> bool {
        self.is_fullscreen()
            && (self.chrome.chrome_visible || self.chrome.titlebar_hover)
            && (self.playback_view().current().is_some()
                || self.playback_view().current_title().is_some())
    }

    pub(super) fn pointer_in_dock_reveal_zone(
        &self,
        pos: Point<Pixels>,
        viewport: Size<Pixels>,
        t: ThemeTokens,
    ) -> bool {
        let pres = self.shell_presentation();
        if !pres.dock_visible {
            return false;
        }
        if self.sidebar_is_bottom_drawer() && self.overlays.dir_popup.is_open() {
            return false;
        }
        let sidebar_w =
            self.effective_sidebar_width_for(f32::from(viewport.width), self.sidebar_floats());
        let excluded_sidebar_w = if self.sidebar_floats() {
            if self.overlays.dir_popup.is_open() {
                sidebar_w
            } else {
                0.
            }
        } else if self.settings().directory_open {
            sidebar_w
        } else {
            0.
        };
        let floating_bottom_gap = if pres.dock_floating {
            pres.floating_dock.margin_bottom
        } else {
            0.
        };
        pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos,
            viewport,
            dock_h: self.effective_dock_height(t),
            floating_bottom_gap,
            dock_bounds: self
                .chrome
                .chrome_visible
                .then(|| self.chrome.probes.dock_bounds.get())
                .flatten(),
            filmstrip_bounds: self
                .photo_filmstrip_visible()
                .then(|| self.chrome.probes.filmstrip_bounds.get())
                .flatten(),
            sidebar_side: self.settings().directory_side,
            excluded_sidebar_w,
        })
    }

    /// True when the bottom photo thumbnail filmstrip is currently rendered inside `#video`.
    pub(in crate::ui) fn photo_filmstrip_visible(&self) -> bool {
        !self.gallery_open()
            && self.settings().photo_filmstrip
            && (!self.auto_hide_chrome_active() || self.chrome.chrome_visible)
            && self.photo_filmstrip_available()
    }

    pub(in crate::ui) fn info_label(&self) -> &'static str {
        let loc = self.ui_locale();
        if self.playback_view().kind() == Some(Kind::Photo) {
            loc.pick("照片详情", "Photo Details")
        } else {
            super::strings::chrome::media_info_label(loc)
        }
    }

    pub(in crate::ui) fn active_video_display_size(&self) -> Option<(f32, f32)> {
        let session = self.playback_view();
        if session.kind() != Some(Kind::Video) {
            return None;
        }
        let st = session.state();
        effective_video_display_size(st.video_size, st.rotation)
    }

    fn fit_video_key(&self, (vw, vh): (f32, f32)) -> (u64, u32, u32) {
        (
            self.playback().load_generation(),
            vw.round().max(1.0) as u32,
            vh.round().max(1.0) as u32,
        )
    }

    fn active_video_with_key(&self) -> Option<ActiveVideoFit> {
        self.active_video_display_size().map(|size| ActiveVideoFit {
            size,
            key: self.fit_video_key(size),
        })
    }

    /// Fit-to-Video pauses automatically while the docked sidebar is open so browsing feeds
    /// never teleports the OS window or sidebar under the pointer; closing the sidebar resumes it.
    #[inline]
    fn fit_window_to_video_active(&self) -> bool {
        self.effective_shell_config().fit_window_to_video && !self.docked_sidebar_open()
    }

    fn fit_chrome_insets(&self, window: &Window, cx: &App) -> (f32, f32) {
        let t = ThemeTokens::of(cx);
        let pres = self.shell_presentation();
        let chrome_w = if !self.is_fullscreen() && self.docked_sidebar_open() {
            let work_w = self
                .chrome
                .geometry
                .last_windowed_display_work_w()
                .unwrap_or_else(|| active_display_work_bounds(window, cx).usable_work_rect().w);
            let ref_width = if work_w.is_finite() && work_w > 0.0 {
                work_w * 0.85
            } else {
                DEFAULT_WINDOW_SIZE.0
            };
            self.effective_sidebar_width_for_fit(ref_width)
        } else {
            0.0
        };
        let mut chrome_h = 0.0;
        if pres.docked_titlebar {
            chrome_h += f32::from(t.titlebar_h);
        }
        if !self.is_fullscreen() && pres.dock_visible && !pres.dock_floating {
            chrome_h += self.effective_dock_height(t);
        }
        (chrome_w, chrome_h)
    }

    pub(in crate::ui) fn schedule_sync_window_fit(&self, cx: &mut Context<Self>) {
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.sync_window_fit(window, cx);
                });
            });
        })
        .detach();
    }

    pub(in crate::ui) fn apply_preset_window_resize(
        &mut self,
        desired: (f32, f32),
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !desired.0.is_finite() || !desired.1.is_finite() || desired.0 < 480. || desired.1 < 300.
        {
            return;
        }
        let Some(window) = window else {
            let window_handle = self.window_handle;
            cx.spawn(async move |this, cx| {
                let _ = window_handle.update(cx, |_, window, app| {
                    let _ = this.update(app, |this, cx| {
                        this.apply_preset_window_resize(desired, Some(window), cx);
                    });
                });
            })
            .detach();
            return;
        };
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(window.window_bounds(), gpui::WindowBounds::Maximized(_)));
        let input = PresetResizeInput {
            desired,
            fullscreen: fs,
            maximized: max,
            bounds: bounds_to_window_rect(window.bounds()),
            raw_display: active_display_work_bounds(window, cx),
            fit_enabled: self.fit_window_to_video_active(),
            active_video: self.active_video_with_key(),
            chrome_insets: self.fit_chrome_insets(window, cx),
        };
        let plan = self
            .chrome
            .geometry
            .plan_preset_resize(input, Instant::now());
        if let Some(lock) = plan.aspect_lock {
            platform::sync_window_aspect_lock(window, lock);
        }
        if let Some(target) = plan.schedule_bounds {
            self.schedule_set_window_bounds(window, target, cx);
        }
    }
    pub(super) fn record_windowed_display(&mut self, window: &Window, cx: &App) {
        self.chrome.geometry.record_windowed_display(
            window.is_fullscreen(),
            || active_display_work_bounds(window, cx),
            Instant::now(),
        );
    }

    /// Synchronizes the platform aspect-ratio lock and fits the windowed frame to the active
    /// video (on video open/rotation, fit toggle, chrome height change, or Option-A sidebar toggle).
    pub(in crate::ui) fn sync_window_fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(window.window_bounds(), gpui::WindowBounds::Maximized(_)));
        let input = WindowFitInput {
            enabled: self.fit_window_to_video_active(),
            fullscreen: fs,
            maximized: max,
            resizing_sidebar: self.chrome.resizing_dir.is_some(),
            chrome_insets: self.fit_chrome_insets(window, cx),
            sidebar_on_left: self.settings().directory_side == Side::Left,
            active_video: self.active_video_with_key(),
            actual_bounds: bounds_to_window_rect(window.bounds()),
        };
        let plan = self.chrome.geometry.plan_window_fit(
            input,
            || active_display_work_bounds(window, cx),
            Instant::now(),
        );
        if let Some(lock) = plan.aspect_lock {
            platform::sync_window_aspect_lock(window, lock);
        }
        if let Some(target) = plan.schedule_bounds {
            self.schedule_set_window_bounds(window, target, cx);
        }
    }

    fn one_shot_fit_chrome_insets(&self, window_w: f32, cx: &App) -> (f32, f32) {
        let t = ThemeTokens::of(cx);
        let pres = self.shell_presentation();
        let chrome_w =
            if !self.is_fullscreen() && self.settings().directory_open && !self.sidebar_floats() {
                self.effective_sidebar_width_for(window_w, false)
            } else {
                0.0
            };
        let mut chrome_h = 0.0;
        if pres.docked_titlebar {
            chrome_h += f32::from(t.titlebar_h);
        }
        if !self.is_fullscreen() && pres.dock_visible && !pres.dock_floating {
            chrome_h += self.effective_dock_height(t);
        }
        (chrome_w, chrome_h)
    }

    /// Performs a one-shot resize so the video viewport tightly fits the active video's aspect
    /// ratio (used when entering frameless mode while keeping any docked sidebar open).
    pub(in crate::ui) fn fit_window_to_active_video_once(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(window.window_bounds(), gpui::WindowBounds::Maximized(_)));
        let actual_bounds = bounds_to_window_rect(window.bounds());
        let directory_open = self.settings().directory_open;
        let chrome_insets = self.one_shot_fit_chrome_insets(actual_bounds.w, cx);
        let input = WindowFitInput {
            enabled: self.fit_window_to_video_active(),
            fullscreen: fs,
            maximized: max,
            resizing_sidebar: self.chrome.resizing_dir.is_some(),
            chrome_insets,
            sidebar_on_left: self.settings().directory_side == Side::Left,
            active_video: self.active_video_with_key(),
            actual_bounds,
        };
        let target = {
            let s = self.settings();
            let custom_w = s.directory_width;
            let auto_w = s.directory_width_auto;
            let density = s.sidebar_row_density;
            let ui_scale = s.ui_size.layout_scale();
            let fit_pref_on = self.effective_shell_config().fit_window_to_video;
            let work_w_opt = self.chrome.geometry.last_windowed_display_work_w();
            self.chrome.geometry.plan_one_shot_video_fit(
                input,
                || active_display_work_bounds(window, cx),
                |target_win_w, target_win_h| {
                    if fs
                        || !directory_open
                        || resolve_sidebar_layout_mode(target_win_w, target_win_h, false)
                            .is_floating()
                    {
                        return 0.0;
                    }
                    let ref_width = if fit_pref_on {
                        work_w_opt
                            .filter(|w| w.is_finite() && *w > 0.0)
                            .map_or(DEFAULT_WINDOW_SIZE.0, |w| w * 0.85)
                    } else if target_win_w.is_finite() && target_win_w > 0.0 {
                        target_win_w
                    } else {
                        DEFAULT_WINDOW_SIZE.0
                    };
                    resolve_responsive_sidebar_width(SidebarWidthParams {
                        custom_width: custom_w,
                        auto_width: auto_w,
                        density,
                        ui_scale,
                        ref_width,
                        viewport_w: target_win_w,
                        floating: false,
                    })
                },
                Instant::now(),
            )
        };
        if let Some(target) = target {
            self.schedule_set_window_bounds(window, target, cx);
        }
    }

    pub(in crate::ui) fn schedule_fit_window_to_active_video_once(&self, cx: &mut Context<Self>) {
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.fit_window_to_active_video_once(window, cx);
                });
            });
        })
        .detach();
    }

    /// On macOS, when non-zero chrome insets (docked sidebar or docked titlebar/dock) prevent
    /// locking `NSWindow.contentAspectRatio` directly, gently snaps the window height to eliminate
    /// black bars shortly after an interactive drag resize finishes.
    pub(in crate::ui) fn schedule_macos_chrome_aspect_settle(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !platform::IS_MACOS {
            return;
        }
        let enabled = self.fit_window_to_video_active();
        let (chrome_w, chrome_h) = self.fit_chrome_insets(window, cx);
        if !enabled
            || window.is_fullscreen()
            || platform::is_window_maximized(window)
            || (chrome_w <= 0.5 && chrome_h <= 0.5)
            || self.active_video_display_size().is_none()
        {
            self.chrome.geometry.clear_settle_task();
            return;
        }
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(140))
                .await;
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.chrome.geometry.clear_settle_task();
                    if !this.fit_window_to_video_active()
                        || window.is_fullscreen()
                        || platform::is_window_maximized(window)
                        || this.chrome.resizing_dir.is_some()
                    {
                        return;
                    }
                    let Some(video) = this.active_video_display_size() else {
                        return;
                    };
                    let (cw, ch) = this.fit_chrome_insets(window, cx);
                    if cw <= 0.5 && ch <= 0.5 {
                        return;
                    }
                    let current = bounds_to_window_rect(window.bounds());
                    if !current.has_positive_geometry() {
                        return;
                    }
                    let raw = active_display_work_bounds(window, cx);
                    let work = this
                        .chrome
                        .geometry
                        .effective_windowed_display(raw, false, Instant::now())
                        .usable_work_rect();
                    let cur_vw = (current.w - cw).max(1.0);
                    let cur_vh_actual = (current.h - ch).max(1.0);
                    if aspect_within_deadband((cur_vw, cur_vh_actual), video, FIT_ASPECT_DEADBAND) {
                        return;
                    }
                    let cur_vh = (cur_vw / (video.0 / video.1)).max(1.0);
                    let target = WindowRect::from_fit(compute_fitted_window_rect(
                        video,
                        Some((cur_vw, cur_vh)),
                        (cw, ch),
                        work,
                        MIN_WINDOW_SIZE,
                        WindowFitAnchor::KeepCenter(current.to_fit()),
                    ));
                    if !current.approx_eq_within(target, 1.0) {
                        this.schedule_set_window_bounds(window, target, cx);
                    }
                });
            });
        });
        self.chrome.geometry.set_settle_task(task);
    }

    fn schedule_set_window_bounds(
        &mut self,
        window: &Window,
        target: WindowRect,
        cx: &mut Context<Self>,
    ) {
        if self
            .chrome
            .geometry
            .begin_bounds_apply(Instant::now(), platform::IS_MACOS)
        {
            platform::sync_window_aspect_lock(window, None);
        }
        let Some(apply) =
            platform::prepare_set_window_bounds(window, target.x, target.y, target.w, target.h)
        else {
            self.chrome.geometry.cancel_pending_bounds_apply();
            return;
        };
        let seq = self.chrome.geometry.register_bounds_apply_target(target);
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            let should_apply = this
                .update(cx, |this, _| this.chrome.geometry.claim_bounds_apply(seq))
                .unwrap_or(false);
            if !should_apply {
                return;
            }
            apply();
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.chrome.geometry.finish_bounds_apply_task(seq);
                    this.sync_window_fit(window, cx);
                });
            });
        });
        self.chrome.geometry.set_bounds_apply_task(task);
    }

    /// Executes the `Enter` 3-state window cycle (`DefaultCentered -> LastCustom -> Fullscreen`,
    /// strictly excluding `Maximized` and skipping any duplicate states).
    pub(in crate::ui) fn perform_window_size_cycle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_blocking_overlay() {
            return;
        }
        let fs = window.is_fullscreen();
        let input = WindowCycleInput {
            fullscreen: fs,
            maximized: !fs && platform::is_window_maximized(window),
            bounds: bounds_to_window_rect(window.bounds()),
            raw_display: active_display_work_bounds(window, cx),
            fit_enabled: self.fit_window_to_video_active(),
            active_video: self.active_video_display_size(),
            chrome_insets: self.fit_chrome_insets(window, cx),
        };
        match self
            .chrome
            .geometry
            .plan_window_cycle(input, Instant::now())
        {
            WindowCyclePlan::Noop => {}
            WindowCyclePlan::ScheduleBounds(target) => {
                self.schedule_set_window_bounds(window, target, cx);
            }
            WindowCyclePlan::ExitFullscreen => {
                platform::exit_fullscreen_unmaximized(window);
            }
            WindowCyclePlan::EnterFullscreen => {
                platform::sync_window_aspect_lock(window, None);
                platform::toggle_fullscreen(window, self.settings().always_on_top);
            }
        }
    }

    pub(super) fn snapshot_window_state(&mut self, window: &Window, cx: &App) -> bool {
        let wb = window.window_bounds();
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(wb, gpui::WindowBounds::Maximized(_)));
        let input = WindowSnapshotInput {
            fullscreen: fs,
            maximized: max,
            bounds: bounds_to_window_rect(window.bounds()),
            restore_bounds: bounds_to_window_rect(wb.get_bounds()),
            fit_enabled: self.fit_window_to_video_active(),
            active_video: self.active_video_display_size(),
            chrome_insets: self.fit_chrome_insets(window, cx),
        };
        self.chrome.geometry.record_window_snapshot(
            input,
            || active_display_work_bounds(window, cx),
            Instant::now(),
        )
    }

    pub(super) fn sync_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fs = window.is_fullscreen();
        if !self.chrome.geometry.begin_fullscreen_sync(fs) {
            if !platform::IS_MACOS && !window.is_window_hovered() {
                self.reconcile_pointer_inside_window(window, cx);
            }
            return;
        }
        self.app.set_window_fullscreen(fs);
        let fs_out = self.app.broadcast_plugin_state_changed(Instant::now());
        self.apply_plugin_outcome(fs_out, Some(window), cx);
        self.broadcast_workspace_changed_now(Some(window), cx);
        if fs {
            self.cancel_inline_plugin_form(Some(window), cx);
        }
        self.overlays.dir_popup = DirectoryPopup::Hidden;
        self.catalog_ui.sidebar_kb_active = false;
        self.sync_view_timer(cx);
        let pos = window.mouse_position();
        self.chrome.mouse_pos = Some(pos);
        self.chrome.last_pointer_pos = Some(pos);
        if !self.sidebar_is_visible() && self.text_inputs.search_focus.is_focused(window) {
            self.focus.focus(window);
        }
        self.overlays.close_menus();
        let t = ThemeTokens::of(cx);
        let vp = window.viewport_size();
        let in_top_hot = fs
            && !self.has_blocking_overlay()
            && pos.x >= px(0.)
            && pos.x < vp.width
            && pos.y >= px(0.)
            && pos.y <= px(f32::from(t.control_h_md) + FLOAT_GAP + 12.);
        self.chrome.titlebar_hover = in_top_hot;
        self.chrome.sidebar_bottom_hover = false;
        // Clear `chrome_visible` before probing so stale pre-transition `dock_bounds`
        // cannot hold the bottom dock open upon entering fullscreen.
        self.chrome.chrome_visible = false;
        self.chrome.chrome_visible =
            fs && !self.has_blocking_overlay() && self.pointer_in_dock_reveal_zone(pos, vp, t);
        self.chrome.cursor_visible = true;
        let now = Instant::now();
        self.chrome.last_cursor_activity = now;
        platform::sync_fullscreen_shell(window, fs, self.settings().always_on_top);
        if platform::IS_MACOS {
            self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
            self.sync_macos_traffic_lights(window, cx);
        }
        if !fs && self.hover_bottom_bar_visible() {
            self.arm_chrome_hide(cx);
        }
        let fit_enabled = self.fit_window_to_video_active();
        let active_video = self.active_video_with_key();
        let chrome_insets = self.fit_chrome_insets(window, cx);
        match self.chrome.geometry.finish_fullscreen_sync(
            || FullscreenExitContext {
                raw_display: active_display_work_bounds(window, cx),
                fit_enabled,
                active_video,
                chrome_insets,
            },
            now,
        ) {
            FullscreenTransitionAction::EnteredFullscreen => {
                self.arm_chrome_hide(cx);
                self.sync_window_fit(window, cx);
            }
            FullscreenTransitionAction::ExitedScheduleBounds(target) => {
                self.schedule_set_window_bounds(window, target, cx);
            }
            FullscreenTransitionAction::ExitedSyncWindowFit => {
                self.sync_window_fit(window, cx);
            }
        }
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    /// Reveals the hover-overlay bottom dock (and wakes the fullscreen cursor) and arms the
    /// window-edge exit guard. Only call from bottom-zone hover, dock interactions, or explicit
    /// theme/chrome-style switches.
    pub(in crate::ui) fn reveal_dock(&mut self, cx: &mut Context<Self>) {
        self.chrome.last_cursor_activity = Instant::now();
        let mut dirty = false;
        let mut effects_changed = false;
        if !self.chrome.chrome_visible {
            self.chrome.chrome_visible = true;
            effects_changed = true;
            dirty = true;
        }
        if !self.chrome.cursor_visible {
            self.chrome.cursor_visible = true;
            dirty = true;
        }
        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    /// Immediately hides the hover-overlay bottom dock (zero 2s delay) and clears timeline hover.
    pub(in crate::ui) fn hide_dock_immediately(&mut self, cx: &mut Context<Self>) {
        if !self.chrome.chrome_visible && !self.chrome.scrub.timeline_hover {
            return;
        }
        let vis_changed = std::mem::take(&mut self.chrome.chrome_visible);
        let tl_changed = std::mem::take(&mut self.chrome.scrub.timeline_hover);
        if let Some(pos) = self.chrome.mouse_pos {
            self.chrome.last_pointer_pos = Some(pos);
        }
        if vis_changed {
            self.sync_viewport_effects(cx);
        }
        if vis_changed || tl_changed {
            self.notify_ui(cx);
        }
    }

    /// Re-checks the live pointer position against both hover-revealed bottom bars and hides
    /// either bar immediately when the pointer is outside its zone and no popover/drag holds it.
    pub(in crate::ui) fn reconcile_hover_bottom_bars(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let t = ThemeTokens::of(cx);
        let vp = window.viewport_size();
        let mut dirty = false;
        let mut effects_changed = false;

        if self.auto_hide_chrome_active()
            && self.chrome.chrome_visible
            && !self.dock_held_by_interaction()
        {
            let in_dock_zone = !self.has_blocking_overlay()
                && self
                    .chrome
                    .mouse_pos
                    .is_some_and(|p| self.pointer_in_dock_reveal_zone(p, vp, t));
            if !in_dock_zone {
                self.chrome.chrome_visible = false;
                self.chrome.scrub.timeline_hover = false;
                if let Some(pos) = self.chrome.mouse_pos {
                    self.chrome.last_pointer_pos = Some(pos);
                }
                effects_changed = true;
                dirty = true;
            }
        }

        if self.chrome.sidebar_bottom_hover && !self.sidebar_bottom_held_by_popover() {
            let has_sb_bottom = self.has_sidebar_bottom_entries(f32::from(vp.width), t);
            let in_sb_bottom = has_sb_bottom
                && !self.has_blocking_overlay()
                && self
                    .chrome
                    .mouse_pos
                    .is_some_and(|p| self.pointer_in_sidebar_bottom_zone(p, vp, t));
            if !in_sb_bottom {
                self.chrome.sidebar_bottom_hover = false;
                dirty = true;
            }
        }

        if self.hover_bottom_bar_visible() {
            self.arm_chrome_hide(cx);
        }
        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
    }

    /// Schedules a zero-delay foreground turn to reconcile hover-revealed bottom bars for
    /// callers that close popovers/overlays without a `&Window` reference.
    pub(in crate::ui) fn schedule_reconcile_hover_bottom_bars(&self, cx: &mut Context<Self>) {
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.reconcile_hover_bottom_bars(window, cx);
                });
            });
        })
        .detach();
    }

    /// Wakes the fullscreen mouse cursor without popping up the bottom dock, and ensures
    /// the auto-hide / window-edge exit loop is armed if needed.
    pub(in crate::ui) fn wake_cursor(&mut self, cx: &mut Context<Self>) {
        self.chrome.last_cursor_activity = Instant::now();
        if self.is_fullscreen() && !self.chrome.cursor_visible {
            self.chrome.cursor_visible = true;
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    /// Schedules immediate hover-bar reconciliation when either hover bottom bar is visible
    /// (never reveals a hidden bar), while also waking the fullscreen cursor.
    pub(in crate::ui) fn touch_dock_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.hover_bottom_bar_visible() {
            self.schedule_reconcile_hover_bottom_bars(cx);
        }
        self.wake_cursor(cx);
    }

    pub(in crate::ui) fn titlebar_hover_poll_active(&self) -> bool {
        should_poll_titlebar_hover(self.shell_presentation(), self.chrome.titlebar_hover)
    }

    pub(super) fn arm_chrome_hide(&mut self, cx: &mut Context<Self>) {
        let needs_timer = self.hover_bottom_bar_visible()
            || (self.is_fullscreen() && self.chrome.cursor_visible)
            || self.titlebar_hover_poll_active();
        if needs_timer && !self.chrome.hide_armed {
            self.chrome.hide_armed = true;
            let window_handle = self.window_handle;
            cx.spawn(async move |this, cx| {
                loop {
                    let wait = window_handle
                        .update(cx, |_, window, app| {
                            this.update(app, |this, cx| this.hide_check(window, cx))
                                .ok()
                                .flatten()
                        })
                        .ok()
                        .flatten();
                    let Some(wait) = wait else {
                        break;
                    };
                    cx.background_executor().timer(wait).await;
                }
            })
            .detach();
        }
    }

    fn hide_check(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Duration> {
        self.reconcile_pointer_inside_window(window, cx);
        let t = ThemeTokens::of(cx);
        let vp = window.viewport_size();
        let over_dock = match (self.chrome.mouse_pos, self.chrome.probes.dock_bounds.get()) {
            (Some(p), Some(b)) => b.contains(&p),
            _ => false,
        };
        let over_filmstrip = match (
            self.chrome.mouse_pos,
            self.chrome.probes.filmstrip_bounds.get(),
        ) {
            (Some(p), Some(b)) => b.contains(&p),
            _ => false,
        };
        let over_info = self.overlays.info_open
            && match (self.chrome.mouse_pos, self.chrome.probes.info_bounds.get()) {
                (Some(p), Some(b)) => b.contains(&p),
                _ => false,
            };
        let over_frameless_tb = self.overlay_titlebar_enabled() && self.chrome.titlebar_hover;
        let in_dock_zone = !self.has_blocking_overlay()
            && self
                .chrome
                .mouse_pos
                .is_some_and(|p| self.pointer_in_dock_reveal_zone(p, vp, t));
        let has_sb_bottom = self.has_sidebar_bottom_entries(f32::from(vp.width), t);
        let in_sb_bottom_zone = has_sb_bottom
            && !self.has_blocking_overlay()
            && self
                .chrome
                .mouse_pos
                .is_some_and(|p| self.pointer_in_sidebar_bottom_zone(p, vp, t));

        let hide_ms = self.settings().fullscreen_hide_ms;
        debug_assert!(
            (iris_core::settings::MIN_FULLSCREEN_HIDE_MS
                ..=iris_core::settings::MAX_FULLSCREEN_HIDE_MS)
                .contains(&hide_ms)
        );
        let delay = Duration::from_millis(hide_ms);

        let mut next_wait: Option<Duration> = None;
        let mut schedule = |wait: Duration| {
            next_wait = Some(match next_wait {
                Some(cur) => cur.min(wait),
                None => wait,
            });
        };
        let mut dirty = false;
        let mut effects_changed = false;

        // Window bottom playback/status bar: immediate hide (zero 2s delay) + 100ms window-edge
        // exit guard on both macOS and Windows while visible.
        if self.auto_hide_chrome_active() && self.chrome.chrome_visible {
            let dock_held_by_interaction = self.dock_held_by_interaction();
            let dock_held_by_pointer =
                (!self.has_blocking_overlay() && (over_dock || over_filmstrip)) || in_dock_zone;
            if dock_held_by_interaction {
                if self.plugin_ui.active_slider_drag.is_some() {
                    schedule(Duration::from_millis(100));
                }
            } else if dock_held_by_pointer {
                schedule(Duration::from_millis(100));
            } else {
                self.chrome.chrome_visible = false;
                self.chrome.scrub.timeline_hover = false;
                if let Some(pos) = self.chrome.mouse_pos {
                    self.chrome.last_pointer_pos = Some(pos);
                }
                effects_changed = true;
                dirty = true;
            }
        }

        // Sidebar bottom bar: immediate hide + 100ms window-edge exit guard on both macOS and Windows.
        if self.chrome.sidebar_bottom_hover {
            if !has_sb_bottom {
                self.chrome.sidebar_bottom_hover = false;
                dirty = true;
            } else if self.sidebar_bottom_held_by_popover() {
                // Re-checked immediately when Presets popover or sidebar App Menu closes.
            } else if in_sb_bottom_zone {
                schedule(Duration::from_millis(100));
            } else {
                self.chrome.sidebar_bottom_hover = false;
                dirty = true;
            }
        }

        // Fullscreen cursor auto-hide stays on `fullscreen_hide_ms` timer.
        if self.is_fullscreen() && self.chrome.cursor_visible {
            let cursor_held_by_interaction = self.has_blocking_overlay()
                || self.overlays.dir_popup.is_open()
                || self.chrome.resizing_dir.is_some()
                || self.chrome.scrub.seeking
                || self.chrome.scrub.dragging_volume
                || self.chrome.scrub.scrollbar_drag.is_some();
            let cursor_held_by_pointer = self.plugin_ui.active_slider_drag.is_some()
                || over_dock
                || over_filmstrip
                || over_info
                || over_frameless_tb;
            if cursor_held_by_interaction {
                // Re-armed explicitly when the overlay, sidebar popup, or drag ends.
            } else if cursor_held_by_pointer {
                if platform::IS_MACOS || self.plugin_ui.active_slider_drag.is_some() {
                    schedule(Duration::from_millis(250));
                }
            } else {
                let idle = self.chrome.last_cursor_activity.elapsed();
                if idle < delay {
                    schedule(delay - idle);
                } else {
                    self.chrome.cursor_visible = false;
                    if let Some(pos) = self.chrome.mouse_pos {
                        self.chrome.last_pointer_pos = Some(pos);
                    }
                    dirty = true;
                }
            }
        }

        if self.titlebar_hover_poll_active() {
            schedule(Duration::from_millis(120));
        }

        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
        if next_wait.is_none() {
            self.chrome.hide_armed = false;
        }
        next_wait
    }

    pub(super) fn show_toast(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.push_toast(msg.into(), false, Duration::from_millis(2000), cx);
    }

    pub(super) fn show_error_toast(
        &mut self,
        msg: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.push_toast(msg.into(), true, Duration::from_millis(3500), cx);
    }

    pub(super) fn show_media_toast(
        &mut self,
        msg: impl Into<SharedString>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        if is_error {
            self.show_error_toast(msg, cx);
        } else {
            self.show_toast(msg, cx);
        }
        self.chrome.feedback.toast_for_media = true;
    }

    fn push_toast(
        &mut self,
        msg: SharedString,
        is_error: bool,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let seq = self.chrome.feedback.set_toast(msg, is_error);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.feedback.clear_toast_if_seq(seq) {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn show_osd(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show_osd_for(msg, Duration::from_millis(1200), cx);
    }

    pub(super) fn show_osd_for(
        &mut self,
        msg: impl Into<SharedString>,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let seq = self.chrome.feedback.set_osd(msg.into());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.feedback.clear_osd_if_seq(seq) {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn set_directory_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let Some(wb) = self.app.workbench_mut().set_directory_side(side) else {
            return;
        };
        self.apply_workbench_changes(wb, None, cx);
        let loc = self.ui_locale();
        self.show_toast(
            if side == Side::Left {
                loc.pick("侧栏移到左侧", "Sidebar moved to left")
            } else {
                loc.pick("侧栏移到右侧", "Sidebar moved to right")
            },
            cx,
        );
    }
}

fn active_display_work_bounds(window: &Window, cx: &App) -> platform::DisplayWorkBounds {
    if let Some(bounds) = platform::active_display_bounds(window) {
        return bounds;
    }
    if let Some(display) = window.display(cx) {
        let b = display.bounds();
        return platform::DisplayWorkBounds {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            w: f32::from(b.size.width),
            h: f32::from(b.size.height),
            top_inset: 0.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        };
    }
    platform::DisplayWorkBounds {
        x: 0.,
        y: 0.,
        w: DEFAULT_WINDOW_SIZE.0,
        h: DEFAULT_WINDOW_SIZE.1,
        top_inset: 0.,
        left_inset: 0.,
        right_inset: 0.,
        bottom_inset: 0.,
    }
}

fn pointer_distance(a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    f32::from(a.x - b.x).hypot(f32::from(a.y - b.y))
}

fn should_wake_chrome(last: Option<Point<Pixels>>, current: Point<Pixels>, pressed: bool) -> bool {
    pressed || last.is_none_or(|prev| pointer_distance(prev, current) >= FULLSCREEN_WAKE_DISTANCE)
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, px};
    use iris_core::settings::Side;

    use super::{
        DOCK_REVEAL_MARGIN, DirectoryPopup, DirectoryZone, DockRevealZoneInput, FeedbackState,
        RenderThrottleState, SIDEBAR_BOTTOM_REVEAL_MARGIN, SidebarBottomZoneInput,
        pointer_in_dock_reveal_zone, pointer_in_sidebar_bottom_zone, should_wake_chrome,
    };

    #[test]
    fn dock_reveal_zone_gates_bottom_edge_and_excludes_open_sidebar() {
        let viewport = gpui::size(px(1920.), px(1080.));
        let base = |x: f32, y: f32, side: Side, excluded_sidebar_w: f32| {
            pointer_in_dock_reveal_zone(DockRevealZoneInput {
                pos: gpui::point(px(x), px(y)),
                viewport,
                dock_h: 36.,
                floating_bottom_gap: 0.,
                dock_bounds: None,
                filmstrip_bounds: None,
                sidebar_side: side,
                excluded_sidebar_w,
            })
        };
        // Mid-viewport, top edge, and side edges never reveal the bottom dock.
        assert!(!base(960., 540., Side::Left, 0.));
        assert!(!base(960., 12., Side::Left, 0.));
        assert!(!base(2., 540., Side::Left, 0.));
        assert!(!base(1918., 540., Side::Right, 0.));
        // Just above the trigger band (`1080 - (36 + 24) = 1020`) stays hidden.
        assert!(!base(
            960.,
            1080. - 36. - DOCK_REVEAL_MARGIN - 1.,
            Side::Left,
            0.
        ));
        // Inside the bottom dock reveal band triggers cleanly.
        assert!(base(960., 1080. - 36. - DOCK_REVEAL_MARGIN, Side::Left, 0.));
        assert!(base(960., 1075., Side::Left, 0.));
        // Open sidebar on Left or Right excludes its X-span so scrolling sidebar items
        // near the bottom never pops up the bottom dock.
        assert!(!base(120., 1070., Side::Left, 280.));
        assert!(base(300., 1070., Side::Left, 280.));
        assert!(!base(1800., 1070., Side::Right, 280.));
        assert!(base(1500., 1070., Side::Right, 280.));
        // Hovering an already-visible dock or filmstrip keeps it revealed even over sidebar X.
        let visible_dock = Bounds::new(
            gpui::point(px(0.), px(1044.)),
            gpui::size(px(1920.), px(36.)),
        );
        assert!(pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(60.), px(1060.)),
            viewport,
            dock_h: 36.,
            floating_bottom_gap: 0.,
            dock_bounds: Some(visible_dock),
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 280.,
        }));
        // Unified 2-row hover AV dock (56px at 1.0x) matches its full height even when hidden (`dock_bounds = None`).
        assert!(pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(960.), px(1080. - 56. - DOCK_REVEAL_MARGIN)),
            viewport,
            dock_h: 56.,
            floating_bottom_gap: 0.,
            dock_bounds: None,
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 0.,
        }));
        assert!(!pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(960.), px(1080. - 56. - DOCK_REVEAL_MARGIN - 1.)),
            viewport,
            dock_h: 56.,
            floating_bottom_gap: 0.,
            dock_bounds: None,
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 0.,
        }));
    }

    #[test]
    fn sidebar_bottom_zone_stays_strictly_inside_sidebar_span_and_bottom_band() {
        let viewport = gpui::size(px(1280.), px(800.));
        let hit = |x: f32, y: f32, side: Side, inset: f32| {
            pointer_in_sidebar_bottom_zone(SidebarBottomZoneInput {
                pos: gpui::point(px(x), px(y)),
                viewport,
                sidebar_side: side,
                sidebar_w: 256.,
                sidebar_bottom_inset: inset,
                bar_h: 32.,
                bar_bounds: None,
            })
        };
        // Windowed left sidebar: hotzone is x in [0, 256), y in [800 - (32 + 10), 800] = [758, 800].
        assert!(hit(
            120.,
            800. - 32. - SIDEBAR_BOTTOM_REVEAL_MARGIN,
            Side::Left,
            0.
        ));
        assert!(hit(120., 795., Side::Left, 0.));
        assert!(!hit(
            120.,
            800. - 32. - SIDEBAR_BOTTOM_REVEAL_MARGIN - 1.,
            Side::Left,
            0.
        ));
        assert!(!hit(256., 795., Side::Left, 0.));
        assert!(!hit(640., 795., Side::Left, 0.));

        // Windowed right sidebar: x in (1024, 1280].
        assert!(hit(1100., 790., Side::Right, 0.));
        assert!(!hit(1024., 790., Side::Right, 0.));
        assert!(!hit(120., 790., Side::Right, 0.));

        // Fullscreen floating sidebar sitting above a 56px dock shifts bottom band up by 56px.
        assert!(hit(120., 800. - 56. - 10., Side::Left, 56.));
        assert!(!hit(120., 795., Side::Left, 56.));
    }

    #[test]
    fn fullscreen_chrome_ignores_synthetic_zero_distance_mouse_moves() {
        let origin = gpui::point(px(640.), px(360.));
        assert!(should_wake_chrome(None, origin, false));
        assert!(!should_wake_chrome(Some(origin), origin, false));
        assert!(!should_wake_chrome(
            Some(origin),
            gpui::point(px(640.6), px(360.4)),
            false,
        ));
        assert!(should_wake_chrome(
            Some(origin),
            gpui::point(px(643.), px(360.)),
            false,
        ));
        assert!(should_wake_chrome(Some(origin), origin, true));
    }

    #[test]
    fn fullscreen_directory_edges_use_viewport_coordinates_and_exclude_the_dock() {
        use DirectoryZone::{Edge, Outside, Panel};

        for width in [960., 1920.] {
            let viewport = gpui::size(px(width), px(720.));
            for side in [Side::Left, Side::Right] {
                let zone = |distance: f32, y: f32| {
                    let x = if side == Side::Left {
                        distance
                    } else {
                        width - distance
                    };
                    DirectoryZone::at(gpui::point(px(x), px(y)), viewport, px(44.), side, px(280.))
                };
                assert_eq!(zone(1., 0.), Edge);
                assert_eq!(zone(4., 675.), Edge);
                assert_eq!(zone(5., 360.), Panel);
                assert_eq!(zone(279., 360.), Panel);
                assert_eq!(zone(281., 360.), Outside);
                assert_eq!(zone(width - 1., 360.), Outside);
                assert_eq!(zone(1., 676.), Outside);
                assert_eq!(zone(-1., 360.), Outside);
            }
        }
    }

    #[test]
    fn directory_hover_requires_fresh_edge_entry_and_respects_manual_open() {
        use DirectoryPopup::{Hidden, Hover, Manual};
        use DirectoryZone::{Edge, Outside, Panel};

        assert_eq!(Hidden.on_pointer(Outside, Panel), Hidden);
        assert_eq!(Hidden.on_pointer(Outside, Edge), Hover);
        assert_eq!(Hover.on_pointer(Edge, Panel), Hover);
        assert_eq!(Hover.on_pointer(Panel, Outside), Hidden);
        assert_eq!(Hidden.on_pointer(Edge, Edge), Hidden);
        assert_eq!(Hidden.on_pointer(Panel, Edge), Hover);
        assert_eq!(Manual.on_pointer(Panel, Outside), Manual);
    }

    #[test]
    fn feedback_state_generation_tokens_and_banner_priority() {
        let mut fb = FeedbackState::default();
        assert!(fb.active_banner().is_none());

        let osd_seq = fb.set_osd("Volume 80%".into());
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Volume 80%".into(), false, false))
        );

        let stale = fb.set_toast("Playback failed".into(), true);
        fb.toast_for_media = true;
        fb.dismiss_media_toast();
        assert!(fb.toast.is_none());
        assert!(!fb.clear_toast_if_seq(stale));
        fb.set_toast("Added to favorites".into(), false);
        fb.toast_for_media = true;
        fb.set_toast("Settings saved".into(), false);
        fb.dismiss_media_toast();
        assert_eq!(fb.toast, Some("Settings saved".into()));

        // Toast supersedes OSD while active, and stale toast seq cannot clear newer toast.
        let t1 = fb.set_toast("Saved".into(), false);
        let t2 = fb.set_toast("Disk full".into(), true);
        assert!(!fb.clear_toast_if_seq(t1));
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Disk full".into(), true, true))
        );

        // Dismissing toast bumps seq so in-flight timer for t2 is ignored, exposing OSD below.
        fb.dismiss_toast();
        assert!(!fb.clear_toast_if_seq(t2));
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Volume 80%".into(), false, false))
        );
        assert!(fb.clear_osd_if_seq(osd_seq));
        assert!(fb.active_banner().is_none());
    }

    #[test]
    fn mpv_photo_requests_one_presentation_per_open_even_when_the_window_repaints() {
        let mut render = RenderThrottleState::new(std::time::Instant::now());
        assert!(render.claim_still_redraw());
        render.record_render();
        assert!(!render.claim_still_redraw());
        render.reset();
        assert!(render.claim_still_redraw());
        assert!(!render.claim_still_redraw());
    }

    #[test]
    fn render_throttle_gates_position_and_cache_repaints() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let min_interval = Duration::from_millis(50);
        let mut throttle = RenderThrottleState::new(t0);
        assert_eq!(throttle.render_count(), 0);
        throttle.record_render();
        assert_eq!(throttle.render_count(), 1);

        // First second change always repaints.
        assert!(throttle.should_repaint_position(0, 10, t0, min_interval));
        // Same second and sub-interval bar move stays throttled.
        assert!(!throttle.should_repaint_position(
            0,
            11,
            t0 + Duration::from_millis(20),
            min_interval
        ));
        // Once min_interval elapses, pixel progress repaints.
        assert!(throttle.should_repaint_position(
            0,
            11,
            t0 + Duration::from_millis(60),
            min_interval
        ));
        // Whole-second rollover always repaints even within min_interval.
        assert!(throttle.should_repaint_position(
            1,
            11,
            t0 + Duration::from_millis(70),
            min_interval
        ));

        // Cache progress requires both pixel delta and min_interval.
        assert!(!throttle.should_repaint_cache(40, t0 + Duration::from_millis(10), min_interval));
        assert!(throttle.should_repaint_cache(40, t0 + Duration::from_millis(60), min_interval));
        assert!(!throttle.should_repaint_cache(40, t0 + Duration::from_millis(120), min_interval));

        throttle.reset();
        assert!(throttle.should_repaint_position(
            1,
            11,
            t0 + Duration::from_millis(125),
            min_interval
        ));
    }
}
