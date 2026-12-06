//! Chrome auto-hide (fullscreen and windowed Floating), layout measurement probes,
//! fullscreen sidebar edge hover, and toast/OSD feedback timers.

mod pointer;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Bounds, Context, Pixels, Point, SharedString, Size, Window, px};
use iris_app::{InitialWindowMode, InitialWindowState};
use iris_core::library::Kind;
use iris_core::settings::{ResolvedChromeStyle, Side};

pub(super) use self::pointer::render_top_pill;
use super::WindowShell;
use super::state::{PopoverKind, ScrubState};
use crate::platform;

const FULLSCREEN_WAKE_DISTANCE: f32 = 2.0;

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

/// Shared layout probes written during GPUI prepaint for hit-testing, popovers, and devtools.
#[derive(Clone, Default)]
pub(super) struct LayoutProbes {
    pub(super) progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) dock_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) filmstrip_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sub: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_audio: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_speed: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_more: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_variants: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_plugin_overflow: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_toggle: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl LayoutProbes {
    /// Resets every per-frame anchor before child canvases write the current frame's bounds so
    /// hidden controls (empty-state dock, collapsed popovers, etc.) never leave stale rectangles.
    pub(super) fn reset_frame_anchors(&self) {
        self.progress_bounds.set(None);
        self.vol_bounds.set(None);
        self.dock_bounds.set(None);
        self.filmstrip_bounds.set(None);
        self.info_bounds.set(None);
        self.anchor_sub.set(None);
        self.anchor_audio.set(None);
        self.anchor_speed.set(None);
        self.anchor_more.set(None);
        self.anchor_variants.set(None);
        self.anchor_plugin_overflow.set(None);
        self.anchor_settings.set(None);
        self.anchor_sidebar_toggle.set(None);
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        match kind {
            PopoverKind::Subtitles => self.anchor_sub.get(),
            PopoverKind::Audio => self.anchor_audio.get(),
            PopoverKind::Speed => self.anchor_speed.get(),
            PopoverKind::More => self.anchor_more.get(),
            PopoverKind::Variants => self.anchor_variants.get(),
            PopoverKind::PluginOverflow => self.anchor_plugin_overflow.get(),
        }
    }
}

/// Window chrome state: fullscreen & Floating visibility, hover hotzones, scrub state, OSD/Toast.
pub(super) struct WindowChromeState {
    pub(super) probes: LayoutProbes,
    pub(super) scrub: ScrubState,
    pub(super) fullscreen: bool,
    pub(super) chrome_visible: bool,
    pub(super) titlebar_hover: bool,
    pub(super) show_remaining: bool,
    pub(super) resizing_dir: Option<(f32, f32)>,
    pub(super) last_window_origin: Option<(f32, f32)>,
    pub(super) last_window_size: Option<(f32, f32)>,
    pub(super) last_window_maximized: bool,
    pub(super) last_window_fullscreen: bool,
    pub(super) pending_initial_fullscreen: bool,
    pub(super) pending_initial_maximized: bool,
    pub(super) pending_window_size: Option<(f32, f32)>,
    pub(super) last_viewport_height: f64,
    pub(super) last_activity: Instant,
    pub(super) hide_armed: bool,
    pub(super) mouse_pos: Option<Point<Pixels>>,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    pub(super) toast: Option<SharedString>,
    pub(super) toast_is_error: bool,
    pub(super) toast_seq: u64,
    pub(super) osd: Option<SharedString>,
    pub(super) osd_seq: u64,
    pub(super) last_render_sec: i64,
    pub(super) last_render_bar_px: i32,
    pub(super) last_render_cache_px: i32,
    pub(super) last_cache_tick: Instant,
    pub(super) last_bar_tick: Instant,
    pub(super) last_scale: f64,
    pub(super) render_count: Cell<u64>,
    pub(super) traffic_lights_epoch: u64,
    pub(super) _traffic_lights_resync: Option<gpui::Task<()>>,
    pub(super) pending_focus_reconcile: bool,
}

impl WindowChromeState {
    pub(super) fn new(
        now: Instant,
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
    ) -> Self {
        let opening_fullscreen = initial_window.mode == InitialWindowMode::Fullscreen;
        let opening_maximized = initial_window.mode == InitialWindowMode::Maximized;
        Self {
            probes: LayoutProbes::default(),
            scrub: ScrubState::default(),
            fullscreen: false,
            chrome_visible: true,
            titlebar_hover: false,
            show_remaining: false,
            resizing_dir: None,
            last_window_origin: initial_window.origin,
            last_window_size: has_saved_size.then_some(initial_window.size),
            last_window_maximized: opening_maximized,
            last_window_fullscreen: opening_fullscreen,
            pending_initial_fullscreen: opening_fullscreen,
            pending_initial_maximized: opening_maximized,
            pending_window_size: None,
            last_viewport_height: 0.,
            last_activity: now,
            hide_armed: false,
            mouse_pos: None,
            last_pointer_pos: None,
            toast: None,
            toast_is_error: false,
            toast_seq: 0,
            osd: None,
            osd_seq: 0,
            last_render_sec: -1,
            last_render_bar_px: -1,
            last_render_cache_px: -1,
            last_cache_tick: now,
            last_bar_tick: now,
            last_scale: initial_scale,
            render_count: Cell::new(0),
            traffic_lights_epoch: 0,
            _traffic_lights_resync: None,
            pending_focus_reconcile: false,
        }
    }
}

impl WindowShell {
    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        self.chrome.probes.popover_anchor(kind)
    }

    pub(super) fn toggle_popover(
        &mut self,
        kind: PopoverKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_app_menu();
        self.overlays.toggle_popover(kind);
        self.reconcile_input_focus(window, cx);
        self.bump_activity(cx);
        self.notify_ui(cx);
    }

    pub(super) fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.close_app_menu();
        self.overlays.close_all();
        self.sync_view_timer(cx);
        self.bump_activity(cx);
        self.notify_ui(cx);
    }

    /// True whenever playback chrome should auto-hide after idle: fullscreen OR windowed
    /// `Floating` chrome style during active media playback.
    pub(in crate::ui) fn auto_hide_chrome_active(&self) -> bool {
        self.chrome.fullscreen
            || (self.app.effective_chrome_style() == ResolvedChromeStyle::Floating
                && self.playback_view().kind().is_some())
    }

    pub(super) fn chrome_shown(&self) -> bool {
        !self.auto_hide_chrome_active() || self.chrome.chrome_visible
    }

    /// True when the bottom photo thumbnail filmstrip is currently rendered inside `#video`.
    pub(in crate::ui) fn photo_filmstrip_visible(&self) -> bool {
        let session = self.playback_view();
        session.kind() == Some(Kind::Photo)
            && self.settings().photo_filmstrip
            && (!self.auto_hide_chrome_active() || self.chrome.chrome_visible)
            && self.catalog().photo_paths().len() >= 2
            && session
                .current()
                .is_some_and(|cur| self.catalog().photo_paths().iter().any(|p| p == cur))
    }

    pub(super) fn snapshot_window_state(&mut self, window: &Window) {
        let wb = window.window_bounds();
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(wb, gpui::WindowBounds::Maximized(_)));
        if fs {
            self.chrome.pending_initial_fullscreen = false;
        }
        if max {
            self.chrome.pending_initial_maximized = false;
        }
        let b = wb.get_bounds();
        let (x, y) = (f32::from(b.origin.x), f32::from(b.origin.y));
        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
        let valid_size = w.is_finite() && h.is_finite() && w >= 480. && h >= 300.;
        let valid_origin = x.is_finite() && y.is_finite();
        if !platform::IS_MACOS {
            if !self.chrome.pending_initial_fullscreen
                && !self.chrome.pending_initial_maximized
                && valid_size
            {
                self.chrome.last_window_size = Some((w, h));
                if valid_origin {
                    self.chrome.last_window_origin = Some((x, y));
                }
            }
        } else if !fs
            && !max
            && !self.chrome.pending_initial_fullscreen
            && !self.chrome.pending_initial_maximized
        {
            if valid_size {
                self.chrome.last_window_size = Some((w, h));
                if valid_origin {
                    self.chrome.last_window_origin = Some((x, y));
                }
            }
        } else if let gpui::WindowBounds::Fullscreen(restore) = wb
            && self.chrome.last_window_size.is_none()
        {
            let (rx, ry) = (f32::from(restore.origin.x), f32::from(restore.origin.y));
            let (rw, rh) = (
                f32::from(restore.size.width),
                f32::from(restore.size.height),
            );
            if rw.is_finite() && rh.is_finite() && rw >= 480. && rh >= 300. {
                self.chrome.last_window_size = Some((rw, rh));
                if rx.is_finite() && ry.is_finite() {
                    self.chrome.last_window_origin = Some((rx, ry));
                }
            }
        }
        self.chrome.last_window_fullscreen = fs || self.chrome.pending_initial_fullscreen;
        self.chrome.last_window_maximized =
            !self.chrome.last_window_fullscreen && (max || self.chrome.pending_initial_maximized);
    }

    pub(super) fn sync_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fs = window.is_fullscreen();
        if fs == self.chrome.fullscreen {
            if !platform::IS_MACOS && !window.is_window_hovered() {
                self.on_window_pointer_exit(window, cx);
            }
            return;
        }
        self.chrome.fullscreen = fs;
        self.app.set_window_fullscreen(fs);
        let fs_out = self.app.broadcast_plugin_state_changed(Instant::now());
        self.apply_plugin_outcome(fs_out, Some(window), cx);
        self.overlays.dir_popup = DirectoryPopup::Hidden;
        self.sync_view_timer(cx);
        let pos = window.mouse_position();
        self.chrome.mouse_pos = Some(pos);
        self.chrome.last_pointer_pos = Some(pos);
        if !self.sidebar_is_visible() && self.text_inputs.search_focus.is_focused(window) {
            self.focus.focus(window);
        }
        self.close_app_menu();
        self.overlays.close_menus();
        self.chrome.chrome_visible = true;
        platform::sync_fullscreen_shell(window, fs, self.settings().always_on_top);
        if fs {
            self.bump_activity(cx);
        } else {
            if let Some((w, h)) = self.chrome.pending_window_size.take() {
                window.resize(gpui::size(px(w), px(h)));
            }
            if self.auto_hide_chrome_active() {
                self.bump_activity(cx);
            }
        }
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    pub(super) fn bump_activity(&mut self, cx: &mut Context<Self>) {
        self.chrome.last_activity = Instant::now();
        if !self.chrome.chrome_visible {
            self.chrome.chrome_visible = true;
            self.sync_viewport_effects(cx);
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    pub(super) fn arm_chrome_hide(&mut self, cx: &mut Context<Self>) {
        if self.auto_hide_chrome_active() && !self.chrome.hide_armed {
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
        if platform::IS_MACOS
            && (self.chrome.mouse_pos.is_some()
                || self.chrome.titlebar_hover
                || self.catalog_ui.hovered_queue_row.is_some()
                || self.catalog_ui.hovered_recent_row.is_some())
            && !platform::is_cursor_inside_window(window)
        {
            self.on_window_pointer_exit(window, cx);
        }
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
        let over_frameless_tb = self.frameless_titlebar_active() && self.chrome.titlebar_hover;
        if self.auto_hide_chrome_active() && self.chrome.chrome_visible {
            if self.has_blocking_overlay()
                || self.overlays.dir_popup.is_open()
                || self.chrome.resizing_dir.is_some()
                || self.chrome.scrub.seeking
                || self.chrome.scrub.dragging_volume
                || self.chrome.scrub.scrollbar_drag.is_some()
            {
                self.chrome.hide_armed = false;
                return None;
            }
            if self.plugin_ui.active_slider_drag.is_some()
                || over_dock
                || over_filmstrip
                || over_info
                || over_frameless_tb
            {
                if platform::IS_MACOS || self.plugin_ui.active_slider_drag.is_some() {
                    return Some(Duration::from_millis(250));
                }
                self.chrome.hide_armed = false;
                return None;
            }
            let hide_ms = self.settings().fullscreen_hide_ms;
            debug_assert!(
                (iris_core::settings::MIN_FULLSCREEN_HIDE_MS
                    ..=iris_core::settings::MAX_FULLSCREEN_HIDE_MS)
                    .contains(&hide_ms)
            );
            let delay = Duration::from_millis(hide_ms);
            let idle = self.chrome.last_activity.elapsed();
            if idle < delay {
                return Some(delay - idle);
            }
            self.chrome.chrome_visible = false;
            self.chrome.scrub.timeline_hover = false;
            if let Some(pos) = self.chrome.mouse_pos {
                self.chrome.last_pointer_pos = Some(pos);
            }
            self.sync_viewport_effects(cx);
            self.notify_ui(cx);
        }
        self.chrome.hide_armed = false;
        None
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

    fn push_toast(
        &mut self,
        msg: SharedString,
        is_error: bool,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        self.chrome.toast = Some(msg);
        self.chrome.toast_is_error = is_error;
        self.chrome.toast_seq += 1;
        let seq = self.chrome.toast_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.toast_seq == seq {
                    this.chrome.toast = None;
                    this.chrome.toast_is_error = false;
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn show_osd(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.chrome.osd = Some(msg.into());
        self.chrome.osd_seq += 1;
        let seq = self.chrome.osd_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.osd_seq == seq {
                    this.chrome.osd = None;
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

fn pointer_distance(a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    f32::from(a.x - b.x).hypot(f32::from(a.y - b.y))
}

fn should_wake_chrome(last: Option<Point<Pixels>>, current: Point<Pixels>, pressed: bool) -> bool {
    pressed || last.is_none_or(|prev| pointer_distance(prev, current) >= FULLSCREEN_WAKE_DISTANCE)
}

#[cfg(test)]
mod tests {
    use super::{DirectoryPopup, DirectoryZone, should_wake_chrome};
    use gpui::px;
    use iris_core::settings::Side;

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
}
