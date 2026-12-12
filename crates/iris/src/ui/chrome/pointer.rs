//! OSD / Toast / buffering feedback pill rendering and window-level pointer capture
//! state machine (timeline scrubbing, volume dragging, sidebar resizing, frameless drag).

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, ScrollWheelEvent, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::settings::{OsdAnchor, Side};

use super::{DirectoryPopup, DirectoryZone, pointer_distance, should_wake_chrome};
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::ellipsis_text;
use crate::ui::views::model_listener;

const SEEK_DRAG_INTERVAL: Duration = Duration::from_millis(40);
const VIDEO_CLICK_INTERVAL: Duration = Duration::from_millis(100);

// First clicks and drag releases are immediate. A stream of rapid clicks
// still advances at a bounded cadence instead of waiting until input stops.
fn click_delay(last: Option<Instant>, now: Instant, dragged: bool) -> Duration {
    let Some(last) = last.filter(|_| !dragged) else {
        return Duration::ZERO;
    };
    VIDEO_CLICK_INTERVAL.saturating_sub(now.saturating_duration_since(last))
}

/// Returns whether a Minimal-mode top-corner OSD/toast pill sits on the same corner as the
/// visible Minimal window controls (top-left on macOS, top-right on Windows) and must shift
/// below `titlebar_h + 12`.
fn should_shift_minimal_osd_below_controls(
    is_macos: bool,
    anchor: OsdAnchor,
    minimal_controls_visible: bool,
) -> bool {
    minimal_controls_visible
        && ((is_macos && anchor == OsdAnchor::TopLeft)
            || (!is_macos && anchor == OsdAnchor::TopRight))
}

/// Renders independent feedback layers:
/// 1) Persistent status pill (`缓冲中…` / `加载中…`) that never gets clobbered by transient OSD.
/// 2) Transient OSD / Toast banner anchored according to `OsdAnchor`, with error-toast click-to-copy.
pub(in crate::ui) fn render_top_pill(
    model: &Entity<WindowShell>,
    fullscreen: bool,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let banner = m.chrome.feedback.active_banner();
    let loc = m.ui_locale();
    let status_msg = if m.playback_view().state().buffering {
        Some(SharedString::from(loc.pick("缓冲中…", "Buffering…")))
    } else if m.playback().loading_visible() {
        Some(SharedString::from(loc.pick("加载中…", "Loading…")))
    } else {
        None
    };
    if banner.is_none() && status_msg.is_none() {
        return Vec::new();
    }

    let mono_font = ThemeFonts::of(cx).mono;
    let mut out =
        Vec::with_capacity(usize::from(banner.is_some()) + usize::from(status_msg.is_some()));
    let pres = m.shell_presentation();
    let top_margin = if fullscreen {
        FLOAT_GAP
    } else if pres.docked_titlebar || m.show_overlay_titlebar() || m.show_minimal_top_bar() {
        f32::from(t.titlebar_h) + 12.
    } else {
        12.
    };
    let inspecting = m.overlays.info_open && m.playback_view().current_media_uri().is_some();
    let insets = inspecting
        .then(|| crate::ui::info::feedback_insets(m, fullscreen))
        .flatten();
    let anchor = if inspecting && insets.is_none() {
        OsdAnchor::BottomCenter
    } else {
        m.app.effective_osd_anchor()
    };

    if let Some((msg, is_toast, is_error)) = banner {
        let bottom_margin = if anchor == OsdAnchor::BottomCenter {
            let mut margin = if pres.dock_visible {
                m.effective_dock_height(t) + 16.
            } else {
                16.
            };
            if pres.dock_floating {
                margin += pres.floating_dock.margin_bottom;
            }
            if m.photo_filmstrip_visible() {
                margin += 58.;
            }
            margin
        } else {
            0.
        };
        let fs_chip_visible = m.fullscreen_name_chip_visible();
        let fs_chip_side_matches = fs_chip_visible
            && matches!(
                (anchor, m.settings().directory_side),
                (OsdAnchor::TopRight, Side::Left) | (OsdAnchor::TopLeft, Side::Right)
            );
        let pill_top = if fs_chip_side_matches {
            top_margin + f32::from(t.control_h_md) + 8.
        } else if should_shift_minimal_osd_below_controls(
            platform::IS_MACOS,
            anchor,
            m.show_minimal_window_controls(),
        ) {
            f32::from(t.titlebar_h) + 12.
        } else {
            top_margin
        };
        let dot_color = if is_error { t.danger } else { t.accent };
        let border_color = if is_error { t.danger } else { t.line };
        let copy_msg = (is_toast && is_error).then(|| msg.to_string());
        let pill = div()
            .id("top-feedback-pill")
            .max_w_full()
            .min_w(px(0.))
            .min_h(t.control_h_md)
            .px(px(10.))
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(t.radius_lg)
            .bg(t.overlay)
            .border_1()
            .border_color(border_color)
            .when(is_toast, |d| {
                d.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if let Some(copy_text) = copy_msg.as_ref() {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                            let loc = this.ui_locale();
                            this.show_toast(
                                loc.pick("已复制错误信息到剪贴板", "Error copied to clipboard"),
                                cx,
                            );
                        } else {
                            this.chrome.feedback.dismiss_toast();
                            this.notify_ui(cx);
                        }
                    }))
            })
            .child(div().flex_none().size(px(6.)).bg(dot_color))
            .child(
                ellipsis_text(msg)
                    .flex_1()
                    .font_family(mono_font.clone())
                    .text_size(t.text_md)
                    .text_color(t.text),
            )
            .when(is_error, |d| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(loc.pick("点击复制", "Click to copy")),
                )
            });

        let pill_wrap = div().max_w(px(560.)).min_w(px(0.)).flex().child(pill);
        let container = match anchor {
            OsdAnchor::TopCenter => div()
                .absolute()
                .top(px(pill_top))
                .left(px(12.))
                .right(px(12.))
                .flex()
                .justify_center(),
            OsdAnchor::TopLeft => div()
                .absolute()
                .top(px(pill_top))
                .left(px(16.))
                .right(px(16.))
                .flex()
                .justify_start(),
            OsdAnchor::TopRight => div()
                .absolute()
                .top(px(pill_top))
                .left(px(16.))
                .right(px(16.))
                .flex()
                .justify_end(),
            OsdAnchor::BottomCenter => div()
                .absolute()
                .bottom(px(bottom_margin))
                .left(px(12.))
                .right(px(12.))
                .flex()
                .justify_center(),
        };
        out.push(
            container
                .when_some(insets, |d, (left, right)| d.left(px(left)).right(px(right)))
                .child(pill_wrap)
                .into_any_element(),
        );
    }

    if let Some(msg) = status_msg {
        let status_top = if inspecting && insets.is_none() {
            top_margin + f32::from(t.titlebar_h) + 12.
        } else if out.is_empty() || anchor != OsdAnchor::TopCenter {
            top_margin
        } else {
            top_margin + f32::from(t.control_h_md) + 8.
        };
        let pill = div()
            .id("status-feedback-pill")
            .min_h(t.control_h_sm)
            .px(px(10.))
            .py(px(3.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.radius_lg)
            .bg(t.overlay)
            .border_1()
            .border_color(t.line)
            .child(div().flex_none().size(px(6.)).bg(t.accent))
            .child(
                div()
                    .whitespace_nowrap()
                    .font_family(mono_font)
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(msg),
            );
        out.push(
            div()
                .absolute()
                .top(px(status_top))
                .left(px(12.))
                .right(px(12.))
                .when_some(insets, |d, (left, right)| d.left(px(left)).right(px(right)))
                .flex()
                .justify_center()
                .child(pill)
                .into_any_element(),
        );
    }

    out
}

fn should_allow_directory_hover(
    has_blocking_overlay: bool,
    any_input_focused: bool,
    bottom_drawer: bool,
) -> bool {
    !has_blocking_overlay && !any_input_focused && !bottom_drawer
}

impl WindowShell {
    pub(in crate::ui) fn update_seek_preview(&mut self, x: Pixels) -> Option<f32> {
        let ratio = self
            .chrome
            .probes
            .progress_bounds
            .get()
            .filter(|b| b.size.width > px(0.))
            .map(|b| ((x - b.origin.x) / b.size.width).clamp(0., 1.))
            .filter(|v| v.is_finite());
        self.chrome.scrub.seek_preview_ratio = ratio;
        ratio
    }

    pub(in crate::ui) fn seek_to_ratio(&mut self, ratio: f32, exact: bool) {
        let duration = self.playback_view().state().duration;
        if !duration.is_finite() || duration <= 0. {
            return;
        }
        if exact {
            self.chrome.scrub.last_exact_seek = Some(Instant::now());
        }
        let pct = f64::from(ratio) * 100.;
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if exact {
            self.timeline_activity.exact += 1;
        } else {
            self.timeline_activity.fast += 1;
        }
        if let Err(e) = self.app.playback_mut().seek_percent(pct, exact) {
            log::error!("seek: {e}");
        }
    }

    pub(in crate::ui) fn set_volume_from_x(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(b) = self.chrome.probes.vol_bounds.get() else {
            return;
        };
        if b.size.width <= px(0.) {
            return;
        }
        let vol = ((((x - b.origin.x) / b.size.width).clamp(0., 1.) as f64)
            * self.settings().max_volume())
        .round();
        let out = self.app.playback_mut().set_volume(vol, Instant::now());
        self.apply_playback_action(out, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn damped_volume_delta(&mut self, ev: &ScrollWheelEvent) -> f64 {
        let raw_y = f32::from(ev.delta.pixel_delta(px(20.)).y) as f64;
        if ev.delta.precise() {
            self.chrome.scrub.wheel_accum += raw_y * 0.14;
            let whole = self.chrome.scrub.wheel_accum.trunc();
            if whole.abs() >= 1. {
                self.chrome.scrub.wheel_accum -= whole;
                whole.clamp(-8., 8.)
            } else {
                0.
            }
        } else {
            (raw_y / 10.).clamp(-10., 10.)
        }
    }

    pub(in crate::ui) fn damped_wheel_steps(
        &mut self,
        ev: &ScrollWheelEvent,
        threshold: f64,
    ) -> isize {
        let raw_y = f32::from(ev.delta.pixel_delta(px(20.)).y) as f64;
        if ev.delta.precise() {
            self.chrome.scrub.wheel_accum += raw_y;
            if self.chrome.scrub.wheel_accum.abs() >= threshold {
                let dir = if self.chrome.scrub.wheel_accum > 0. {
                    1
                } else {
                    -1
                };
                self.chrome.scrub.wheel_accum = 0.;
                dir
            } else {
                0
            }
        } else if raw_y > 0. {
            1
        } else if raw_y < 0. {
            -1
        } else {
            0
        }
    }

    fn directory_hover_allowed(&self, window: &Window) -> bool {
        should_allow_directory_hover(
            self.has_blocking_overlay(),
            self.text_inputs.is_any_focused(window),
            self.sidebar_is_bottom_drawer(),
        )
    }

    pub(in crate::ui) fn has_pointer_hover_state(&self) -> bool {
        self.chrome.mouse_pos.is_some()
            || self.chrome.titlebar_hover
            || self.chrome.sidebar_bottom_hover
            || (self.auto_hide_chrome_active() && self.chrome.chrome_visible)
            || self.chrome.scrub.timeline_hover
            || self.catalog_ui.hovered_queue_row.is_some()
            || self.catalog_ui.hovered_recent_row.is_some()
            || self.overlays.dir_popup == DirectoryPopup::Hover
    }

    pub(in crate::ui) fn reconcile_pointer_inside_window(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if self.chrome.synth_pointer_active {
            return;
        }
        if self.has_pointer_hover_state() && !platform::is_cursor_inside_window(window) {
            self.on_window_pointer_exit(window, cx);
        }
    }

    pub(in crate::ui) fn on_window_pointer_exit(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.chrome.synth_pointer_active = false;
        }
        self.chrome.mouse_pos = None;
        if !self.is_fullscreen() {
            self.chrome.last_pointer_pos = None;
        }
        let tb_changed = std::mem::take(&mut self.chrome.titlebar_hover);
        let tl_changed = std::mem::take(&mut self.chrome.scrub.timeline_hover);
        let queue_hover_changed = self.catalog_ui.hovered_queue_row.take().is_some();
        let recent_hover_changed = self.catalog_ui.hovered_recent_row.take().is_some();
        let mut effects_changed = false;
        let dock_changed = if self.auto_hide_chrome_active()
            && self.chrome.chrome_visible
            && !self.dock_held_by_interaction()
        {
            self.chrome.chrome_visible = false;
            effects_changed = true;
            true
        } else {
            false
        };
        let sb_bottom_changed =
            if self.chrome.sidebar_bottom_hover && !self.sidebar_bottom_held_by_popover() {
                self.chrome.sidebar_bottom_hover = false;
                true
            } else {
                false
            };
        let mut dirty = tb_changed
            || tl_changed
            || dock_changed
            || sb_bottom_changed
            || queue_hover_changed
            || recent_hover_changed;
        if self.overlays.dir_popup == DirectoryPopup::Hover && self.directory_hover_allowed(window)
        {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            self.sync_view_timer(cx);
            self.arm_chrome_hide(cx);
            dirty = true;
        } else if self.hover_bottom_bar_visible()
            || (self.is_fullscreen() && self.chrome.cursor_visible)
        {
            self.arm_chrome_hide(cx);
        }
        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn on_root_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.chrome.mouse_pos.replace(ev.position);
        let wake_chrome = should_wake_chrome(
            self.chrome.last_pointer_pos,
            ev.position,
            ev.pressed_button.is_some(),
        );
        if wake_chrome {
            self.chrome.last_pointer_pos = Some(ev.position);
        }
        let t = ThemeTokens::of(cx);
        if self.is_fullscreen()
            && ev.pressed_button.is_none()
            && self.directory_hover_allowed(window)
        {
            let viewport = window.viewport_size();
            let dock_excl = if self.chrome.chrome_visible {
                let pres = self.shell_presentation();
                self.effective_dock_height(t)
                    + if pres.dock_floating {
                        pres.floating_dock.margin_bottom
                    } else {
                        0.
                    }
            } else {
                0.
            };
            let sidebar_w = self.effective_sidebar_width_for(f32::from(viewport.width), true);
            let zone = |position| {
                DirectoryZone::at(
                    position,
                    viewport,
                    px(dock_excl),
                    self.settings().directory_side,
                    px(sidebar_w),
                )
            };
            let next = self.overlays.dir_popup.on_pointer(
                previous.map_or(DirectoryZone::Outside, zone),
                zone(ev.position),
            );
            if next != self.overlays.dir_popup {
                if !self.overlays.dir_popup.is_open() && next.is_open() {
                    self.app.apply_default_sidebar_mode_on_open();
                }
                self.overlays.dir_popup = next;
                self.sync_view_timer(cx);
                self.notify_ui(cx);
            }
        }
        let hot_h = if self.is_fullscreen() {
            f32::from(t.control_h_md) + FLOAT_GAP + 12.
        } else {
            f32::from(t.titlebar_h) + 8.
        };
        let in_hot = !self.has_blocking_overlay()
            && ev.position.x >= px(0.)
            && ev.position.x < window.viewport_size().width
            && ev.position.y >= px(0.)
            && ev.position.y <= px(hot_h);
        if in_hot != self.chrome.titlebar_hover {
            self.chrome.titlebar_hover = in_hot;
            if self.overlay_titlebar_enabled()
                || self.windowed_titlebar_hidden()
                || self.is_fullscreen()
            {
                self.notify_ui(cx);
            }
        }
        if self.titlebar_hover_poll_active() && !self.chrome.hide_armed {
            self.arm_chrome_hide(cx);
        }
        if let Some((start_x, start_w)) = self.chrome.resizing_dir {
            if ev.pressed_button == Some(MouseButton::Left) {
                let wb = self.app.workbench_mut().drag_sidebar_width(
                    f32::from(ev.position.x),
                    f32::from(window.viewport_size().width),
                    start_x,
                    start_w,
                );
                self.apply_workbench_changes(wb, None, cx);
            } else {
                self.chrome.resizing_dir = None;
                let wb = self.app.workbench_mut().commit_directory_width();
                self.apply_workbench_changes(wb, Some(window), cx);
                self.sync_window_fit(window, cx);
                self.reconcile_hover_bottom_bars(window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            return;
        }
        if self.handle_scrollbar_drag_move(ev, cx) {
            return;
        }
        if self.chrome.scrub.dragging_volume {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.set_volume_from_x(ev.position.x, cx);
            } else {
                self.chrome.scrub.dragging_volume = false;
                self.reconcile_hover_bottom_bars(window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            return;
        }
        if self.chrome.scrub.seeking {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.chrome.scrub.seek_dragged = true;
                #[cfg(any(debug_assertions, feature = "devtools"))]
                {
                    self.timeline_activity.drag_moves += 1;
                }
                let ratio = self.update_seek_preview(ev.position.x);
                self.request_timeline_preview_at(ev.position.x, cx);
                if self.chrome.scrub.last_seek_drag.elapsed() >= SEEK_DRAG_INTERVAL
                    && let Some(ratio) = ratio
                {
                    self.chrome.scrub.last_seek_drag = Instant::now();
                    self.seek_to_ratio(ratio, false);
                }
            } else {
                self.finish_seek(ev.position.x, cx);
            }
            self.notify_ui(cx);
        } else if self.chrome_shown() && self.chrome.scrub.timeline_hover {
            self.request_timeline_preview_at(ev.position.x, cx);
            self.notify_ui(cx);
        }
        if ev.pressed_button == Some(MouseButton::Left) {
            if self
                .active()
                .pending_click_origin
                .is_some_and(|start| pointer_distance(start, ev.position) > 5.)
            {
                self.active_mut().pending_click_origin = None;
            }
            const WINDOW_DRAG_THRESHOLD: f32 = 4.0;
            if self.plugin_ui.active_slider_drag.is_none()
                && let Some(start) = self.active().pending_win_drag_origin
                && pointer_distance(start, ev.position) > WINDOW_DRAG_THRESHOLD
            {
                self.active_mut().pending_win_drag_origin = None;
                self.active_mut().pending_click_origin = None;
                self.chrome.scrub.click_seq += 1;
                platform::begin_window_drag(window);
                if self.auto_hide_chrome_active() {
                    self.wake_cursor(cx);
                }
                return;
            }
            if let Some(origin) = self.active().drag_origin
                && self.image_geometry_ready()
            {
                self.active_mut().drag_origin = Some(ev.position);
                let delta = [
                    f32::from(ev.position.x - origin.x) as f64,
                    f32::from(ev.position.y - origin.y) as f64,
                ];
                let (viewport, media) = self.image_geometry();
                let previous = self.active().image;
                self.active_mut().image.pan_by(delta, viewport, media);
                self.apply_image_change(previous, cx);
            }
        } else {
            self.active_mut().pending_win_drag_origin = None;
            self.active_mut().pending_click_origin = None;
            if self.active_mut().drag_origin.take().is_some() {
                self.notify_ui(cx);
            }
        }
        let vp = window.viewport_size();
        let has_sb_bottom = self.has_sidebar_bottom_entries(f32::from(vp.width), t);
        let in_sb_bottom = has_sb_bottom
            && !self.has_blocking_overlay()
            && self.pointer_in_sidebar_bottom_zone(ev.position, vp, t);
        if in_sb_bottom {
            if !self.chrome.sidebar_bottom_hover {
                self.chrome.sidebar_bottom_hover = true;
                self.notify_ui(cx);
            }
            self.arm_chrome_hide(cx);
        } else if self.chrome.sidebar_bottom_hover
            && (!has_sb_bottom || !self.sidebar_bottom_held_by_popover())
        {
            self.chrome.sidebar_bottom_hover = false;
            self.notify_ui(cx);
        }

        if self.auto_hide_chrome_active() {
            let in_dock_zone = !self.has_blocking_overlay()
                && self.pointer_in_dock_reveal_zone(ev.position, vp, t);
            if in_dock_zone && (!self.is_fullscreen() || wake_chrome || self.chrome.chrome_visible)
            {
                self.reveal_dock(cx);
            } else {
                if !in_dock_zone && self.chrome.chrome_visible && !self.dock_held_by_interaction() {
                    self.hide_dock_immediately(cx);
                }
                if self.is_fullscreen() {
                    if wake_chrome || in_hot {
                        self.wake_cursor(cx);
                    } else if self.chrome.cursor_visible && !self.chrome.hide_armed {
                        self.arm_chrome_hide(cx);
                    }
                }
            }
        }
    }

    pub(in crate::ui) fn on_root_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_mut().pending_win_drag_origin = None;
        if let Some(start) = self.active_mut().pending_click_origin.take()
            && pointer_distance(start, ev.position) <= 5.
            && ev.position.x >= px(0.)
            && ev.position.y >= px(0.)
            && ev.position.x < window.viewport_size().width
            && ev.position.y < window.viewport_size().height
            && !self.input_context().overlay
        {
            self.chrome.scrub.click_seq += 1;
            let seq = self.chrome.scrub.click_seq;
            let generation = self.playback().load_generation();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.chrome.scrub.click_seq == seq
                        && this.playback().load_generation() == generation
                        && !this.input_context().overlay
                    {
                        let out = this.app.playback_mut().toggle_pause();
                        this.apply_playback_action(out, cx);
                        this.notify_ui(cx);
                    }
                });
            })
            .detach();
        }
        if self.chrome.resizing_dir.take().is_some() {
            let wb = self.app.workbench_mut().commit_directory_width();
            self.apply_workbench_changes(wb, Some(window), cx);
            self.sync_window_fit(window, cx);
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        let volume_released = std::mem::take(&mut self.chrome.scrub.dragging_volume);
        if volume_released {
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        self.finish_scrollbar_drag(cx);
        if self.active_mut().drag_origin.take().is_some() {
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        let seek_released = self.chrome.scrub.seeking;
        self.finish_seek(ev.position.x, cx);
        if volume_released || seek_released || self.hover_bottom_bar_visible() {
            let vp = window.viewport_size();
            if ev.position.x >= px(0.)
                && ev.position.y >= px(0.)
                && ev.position.x <= vp.width
                && ev.position.y <= vp.height
            {
                self.chrome.mouse_pos = Some(ev.position);
            } else {
                self.chrome.mouse_pos = None;
            }
            self.reconcile_hover_bottom_bars(window, cx);
        }
    }

    fn finish_seek(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.chrome.scrub.seeking) {
            return;
        }
        let dragged = std::mem::take(&mut self.chrome.scrub.seek_dragged);
        if (dragged || self.playback_view().kind() == Some(Kind::Video))
            && let Some(ratio) = self.update_seek_preview(x)
        {
            let delay = click_delay(self.chrome.scrub.last_exact_seek, Instant::now(), dragged);
            if delay.is_zero() {
                self.seek_to_ratio(ratio, true);
            } else {
                let generation = self.playback().load_generation();
                let revision = self.playback_view().state().seek_revision;
                self.chrome.scrub.queued_click = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |this, cx| {
                        this.chrome.scrub.queued_click = None;
                        if this.playback().load_generation() == generation
                            && this.playback_view().state().seek_revision == revision
                            && !this.media_load_pending()
                            && !this.playback_view().is_failed()
                        {
                            this.seek_to_ratio(ratio, true);
                        } else if this.chrome.scrub.seek_preview_ratio == Some(ratio) {
                            this.chrome.scrub.seek_preview_ratio = None;
                            this.notify_ui(cx);
                        }
                    });
                }));
            }
        }
        self.chrome.scrub.seek_preview_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.chrome.scrub.seeking
                    && this.chrome.scrub.seek_preview_ratio.take().is_some()
                {
                    this.notify_ui(cx);
                }
            });
        }));
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use iris_core::settings::OsdAnchor;

    use super::should_shift_minimal_osd_below_controls;

    #[test]
    fn click_bursts_share_a_deadline_while_isolated_clicks_and_drag_releases_are_immediate() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(super::click_delay(None, start, false), Duration::ZERO);
        for ms in [40, 80, 99] {
            let delay = super::click_delay(Some(start), at(ms), false);
            assert_eq!(at(ms) + delay, start + super::VIDEO_CLICK_INTERVAL);
            assert_eq!(
                super::click_delay(Some(start), at(ms), true),
                Duration::ZERO
            );
        }
        assert_eq!(
            super::click_delay(Some(start), at(120), false),
            Duration::ZERO
        );
    }

    #[test]
    fn minimal_osd_shifts_below_visible_platform_corner_controls_only() {
        // Hidden controls never shift OSD.
        for is_macos in [true, false] {
            for anchor in [
                OsdAnchor::TopCenter,
                OsdAnchor::TopLeft,
                OsdAnchor::TopRight,
                OsdAnchor::BottomCenter,
            ] {
                assert!(!should_shift_minimal_osd_below_controls(
                    is_macos, anchor, false
                ));
            }
        }

        // macOS shifts TopLeft only; Windows shifts TopRight only.
        assert!(should_shift_minimal_osd_below_controls(
            true,
            OsdAnchor::TopLeft,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            true,
            OsdAnchor::TopRight,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            true,
            OsdAnchor::TopCenter,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            true,
            OsdAnchor::BottomCenter,
            true
        ));

        assert!(should_shift_minimal_osd_below_controls(
            false,
            OsdAnchor::TopRight,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            false,
            OsdAnchor::TopLeft,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            false,
            OsdAnchor::TopCenter,
            true
        ));
        assert!(!should_shift_minimal_osd_below_controls(
            false,
            OsdAnchor::BottomCenter,
            true
        ));
    }

    #[test]
    fn fullscreen_side_hover_is_disabled_in_bottom_drawer_mode() {
        assert!(super::should_allow_directory_hover(false, false, false));
        assert!(!super::should_allow_directory_hover(false, false, true));
        assert!(!super::should_allow_directory_hover(true, false, false));
        assert!(!super::should_allow_directory_hover(false, true, false));
    }
}
