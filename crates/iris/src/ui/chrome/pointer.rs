//! OSD / Toast / buffering feedback pill rendering and window-level pointer capture
//! state machine (timeline scrubbing, volume dragging, sidebar resizing, frameless drag).

use crate::ui::strings::feedback;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::settings::{OsdAnchor, Side};

use super::{
    DirectoryEdgeHoverEligibility, DirectoryEdgeHoverMode, DirectoryHoverAction, DirectoryPopup,
    DirectoryZone, WINDOWED_EDGE_HOVER_DWELL, finish_directory_hover_dwell, pointer_distance,
    should_wake_chrome, should_wake_cursor, step_directory_hover,
};
use crate::assets::Icon;
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::ellipsis_text;
use crate::ui::kit::{Button, IconSize, icon};
use crate::ui::state::ActivePointerDrag;
use crate::ui::views::model_listener;

const SEEK_DRAG_INTERVAL: Duration = Duration::from_millis(40);

#[allow(clippy::too_many_arguments)]
fn render_feedback_pill(
    model: &Entity<WindowShell>,
    id: &'static str,
    msg: SharedString,
    toast: Option<u64>,
    is_error: bool,
    loc: iris_core::locale::UiLocale,
    mono_font: SharedString,
    t: ThemeTokens,
) -> AnyElement {
    let pill = div()
        .id(id)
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
        .border_color(t.line)
        .when_some(toast, |d, seq| {
            d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(!is_error, |d| {
                    d.cursor_pointer()
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            if this.chrome.feedback.clear_toast_if_seq(seq) {
                                this.notify_ui(cx);
                            }
                        }))
                })
        })
        .when(is_error, |d| {
            d.child(icon(Icon::Info, IconSize::Sm, t.danger, t))
        })
        .child(
            ellipsis_text(msg)
                .flex_1()
                .font_family(mono_font)
                .text_size(t.text_md)
                .text_color(t.text),
        )
        .when_some(toast.filter(|_| is_error), |d, seq| {
            let copy = loc.pick("复制详情", "Copy Details");
            d.child(div().w(px(1.)).h(t.control_h_sm).bg(t.line_strong))
                .child(
                    Button::ghost(("feedback-copy", seq), t)
                        .aria_label(copy)
                        .stop_mouse_down(MouseButton::Left)
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(copy)
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            let Some(details) = this.chrome.feedback.details_for(seq) else {
                                return;
                            };
                            cx.write_to_clipboard(ClipboardItem::new_string(details.to_owned()));
                            this.show_toast(feedback::error_copied(this.ui_locale()), cx);
                        })),
                )
        });
    div()
        .max_w(px(560.))
        .min_w(px(0.))
        .flex()
        .child(pill)
        .into_any_element()
}

/// Renders the active toast banner (if any) for secondary windows such as [`SettingsWindow`]
/// that share [`WindowShell`]'s feedback state without mounting playback OSD/buffering pills.
pub(in crate::ui) fn render_toast_overlay(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let (msg, is_toast, is_error) = m.chrome.feedback.active_toast()?;
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let pill_wrap = render_feedback_pill(
        model,
        "settings-toast-pill",
        msg,
        is_toast.then_some(m.chrome.feedback.toast_seq),
        is_error,
        loc,
        mono_font,
        t,
    );
    Some(
        div()
            .absolute()
            .top(px(12.))
            .left(px(12.))
            .right(px(12.))
            .flex()
            .justify_center()
            .child(pill_wrap)
            .into_any_element(),
    )
}

/// Renders independent feedback layers:
/// 1) Persistent status pill (`缓冲中` / `正在打开`) that never gets clobbered by transient OSD.
/// 2) Transient OSD / Toast banner anchored according to `OsdAnchor`, with error-toast click-to-copy.
pub(in crate::ui) fn render_top_pill(
    model: &Entity<WindowShell>,
    fullscreen: bool,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let banner = m
        .chrome
        .feedback
        .active_toast()
        .or_else(|| {
            m.playback()
                .temporary_speed_boost_rate()
                .map(|rate| (SharedString::from(rate.label()), false, false))
        })
        .or_else(|| m.chrome.feedback.active_osd())
        .or_else(|| {
            m.photo_transfer.exporting().then(|| {
                let status = if m.photo_transfer.export_cancelling() {
                    feedback::cancelling_copy(loc)
                } else {
                    feedback::copying_photos(loc)
                };
                (status.into(), false, false)
            })
        });
    let status_msg = if m.playback_view().state().buffering {
        Some(SharedString::from(loc.pick("缓冲中", "Buffering")))
    } else if m.playback().loading_visible() {
        Some(SharedString::from(loc.pick("正在打开", "Opening")))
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
    let top_margin = if m.titlebar_visible() {
        f32::from(t.titlebar_h) + 12.
    } else if fullscreen {
        FLOAT_GAP
    } else {
        12.
    };
    let placement = crate::ui::info::feedback_placement(m, fullscreen, window, top_margin, t);
    let insets = placement.insets;
    let anchor = placement.anchor;
    let moved_to_bottom =
        anchor == OsdAnchor::BottomCenter && m.settings().osd_anchor != OsdAnchor::BottomCenter;

    if let Some((msg, is_toast, is_error)) = banner {
        let bottom_margin = if anchor == OsdAnchor::BottomCenter {
            let mut margin = 16.;
            if pres.has_media && pres.dock != super::DockState::Hidden {
                margin += m.effective_dock_height(t) + pres.floating_dock.margin_bottom;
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
        } else {
            top_margin
        };
        let pill_wrap = render_feedback_pill(
            model,
            "top-feedback-pill",
            msg,
            is_toast.then_some(m.chrome.feedback.toast_seq),
            is_error,
            loc,
            mono_font.clone(),
            t,
        );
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
        let status_top = if moved_to_bottom {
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
    custom_workbench_active: bool,
) -> bool {
    !has_blocking_overlay && !any_input_focused && !bottom_drawer && !custom_workbench_active
}

impl WindowShell {
    /// Returns the single active window-captured pointer drag (if any) across chrome,
    /// text inputs, plugin sliders, and viewport gestures.
    pub(in crate::ui) fn active_pointer_drag(&self) -> Option<ActivePointerDrag> {
        if self.panels.drag.is_some() {
            Some(ActivePointerDrag::Panel)
        } else if self.overlays.info_drag.is_some() {
            Some(ActivePointerDrag::InfoCard)
        } else if self.text_inputs.is_dragging() {
            Some(ActivePointerDrag::TextField)
        } else if let Some(drag) = self.chrome.scrub.scrollbar_drag {
            Some(ActivePointerDrag::Scrollbar(drag))
        } else if self.chrome.scrub.dragging_volume {
            Some(ActivePointerDrag::Volume)
        } else if self.chrome.scrub.seeking {
            Some(ActivePointerDrag::TimelineSeek)
        } else if self.plugin_ui.active_slider_drag.is_some() {
            Some(ActivePointerDrag::PluginSlider)
        } else if self.active().drag_origin.is_some() {
            Some(ActivePointerDrag::ViewportPan)
        } else {
            None
        }
    }

    /// Cancels every active window-captured pointer drag (timeline scrub, volume,
    /// scrollbar, sidebar resize, viewport pan/click/win-drag, text selection, plugin
    /// slider, and custom workbench dial/range drags) on window blur or focus loss.
    pub(in crate::ui) fn cancel_all_pointer_drags(&mut self, cx: &mut Context<Self>) -> bool {
        self.cancel_edge_hover_dwell();
        let mut cancelled = self.cancel_panel_drag();
        cancelled |= self.overlays.info_drag.take().is_some();
        cancelled |= self.chrome.scrub.cancel_active_drags();
        cancelled |= self.active_mut().clear_viewport_gestures();
        cancelled |= self.text_inputs.clear_drag();
        if self.plugin_ui.active_slider_drag.is_some() {
            self.clear_plugin_slider_drag();
            cancelled = true;
        }
        cancelled |= self.cancel_workbench_interactions(iris_app::DialCancelReason::FocusLost, cx);
        cancelled
    }

    /// Arms (or refreshes) the 350ms seek-preview linger timeout after an explicit
    /// timeline scrub or skip-range jump.
    pub(in crate::ui) fn schedule_seek_preview_timeout(
        &mut self,
        ratio: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(target_ratio) = ratio {
            self.chrome.scrub.seek_preview_ratio = Some(target_ratio);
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
    }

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
        let pct = f64::from(ratio) * 100.;
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if exact {
            self.timeline_activity.exact += 1;
        } else {
            self.timeline_activity.fast += 1;
        }
        if let Err(e) = self.app.seek_percent(pct, exact) {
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
        let ratio = ((x - b.origin.x) / b.size.width).clamp(0., 1.) as f64;
        let vol = crate::ui::volume::volume_from_bar_ratio(ratio, self.settings().max_volume());
        self.set_user_volume(vol, cx);
    }

    pub(in crate::ui) fn cancel_edge_hover_dwell(&mut self) {
        self.chrome.cancel_edge_hover_dwell();
    }

    pub(in crate::ui) fn directory_hover_allowed(&self, window: &Window) -> bool {
        should_allow_directory_hover(
            self.has_blocking_overlay(),
            self.text_inputs.is_any_focused(window),
            self.sidebar_is_bottom_drawer(),
            self.app.active_custom_workbench().is_some(),
        )
    }

    fn directory_edge_hover_mode(&self, pressed: bool, window: &Window) -> DirectoryEdgeHoverMode {
        DirectoryEdgeHoverEligibility {
            fullscreen: self.is_fullscreen(),
            windowed_edge_hover_sidebar: self.settings().windowed_edge_hover_sidebar,
            docked_sidebar_open: self.docked_sidebar_open(),
            custom_workbench_active: self.app.active_custom_workbench().is_some()
                || self.page_open(),
            has_blocking_overlay: self.has_blocking_overlay(),
            any_input_focused: self.text_inputs.is_any_focused(window),
            bottom_drawer: self.sidebar_is_bottom_drawer(),
            window_active: window.is_window_active(),
            pointer_pressed_or_dragging: pressed || self.active_pointer_drag().is_some(),
            window_resizing: platform::is_window_resizing(window),
        }
        .mode()
    }

    fn directory_zone_at(
        &self,
        position: gpui::Point<Pixels>,
        mode: DirectoryEdgeHoverMode,
        window: &Window,
        t: ThemeTokens,
    ) -> DirectoryZone {
        let pres = self.shell_presentation();
        let viewport = window.viewport_size();
        let dock_excl = if self.dock_is_visible() {
            let margin = if pres.dock == super::DockState::Docked {
                0.
            } else {
                pres.floating_dock.margin_bottom
            };
            self.effective_dock_height(t) + margin
        } else {
            0.
        };
        let sidebar_w = self.effective_sidebar_width_for(f32::from(viewport.width), true);
        // Top corners belong to the header, including window controls and Close button.
        let top_inset = if pres.titlebar == super::TitlebarState::Hidden {
            px(0.)
        } else {
            t.titlebar_h
        };
        DirectoryZone::at(
            position,
            viewport,
            top_inset,
            px(dock_excl),
            self.settings().directory_side,
            mode.edge_width(),
            px(sidebar_w),
        )
    }

    fn apply_directory_popup_transition(
        &mut self,
        next: DirectoryPopup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if next == self.overlays.dir_popup {
            return;
        }
        let was_open = self.overlays.dir_popup.is_open();
        if !was_open && next.is_open() {
            self.app.apply_default_sidebar_mode_on_open();
        }
        self.overlays.dir_popup = next;
        if was_open && !next.is_open() {
            self.on_sidebar_hidden(Some(window), cx);
            self.reconcile_input_focus(window, cx);
        } else {
            self.sync_exclusive_sidebar_location(cx);
            self.sync_view_timer(cx);
            if next == DirectoryPopup::Hover {
                self.arm_chrome_hide(cx);
            }
        }
        self.sync_secondary_subtitle_titlebar_clearance(cx);
        self.notify_ui(cx);
    }

    fn schedule_edge_hover_dwell(&mut self, seq: u64, cx: &mut Context<Self>) {
        let task = self.spawn_timer_on_player_window(
            WINDOWED_EDGE_HOVER_DWELL,
            cx,
            move |this, window, cx| {
                this.complete_edge_hover_dwell(seq, window, cx);
            },
        );
        self.chrome.edge_hover_dwell_task = Some(task);
    }

    fn complete_edge_hover_dwell(&mut self, seq: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chrome.edge_hover_dwell.is_current(seq) {
            return;
        }
        self.chrome.edge_hover_dwell_task = None;
        let pointer_inside = self.pointer_is_inside_window(window);
        let mode = self.directory_edge_hover_mode(false, window);
        // A bounds change can update GPUI's pointer position without a root mouse move.
        let current_zone = self
            .live_pointer_position(window, pointer_inside)
            .map_or(DirectoryZone::Outside, |pos| {
                self.directory_zone_at(pos, mode, window, ThemeTokens::of(cx))
            });
        let should_open = finish_directory_hover_dwell(
            mode,
            self.overlays.dir_popup,
            &mut self.chrome.edge_hover_dwell,
            seq,
            pointer_inside,
            current_zone,
        );
        if should_open {
            self.apply_directory_popup_transition(DirectoryPopup::Hover, window, cx);
        } else if !pointer_inside {
            self.on_window_pointer_exit(window, cx);
        }
    }

    pub(in crate::ui) fn has_pointer_hover_state(&self) -> bool {
        self.chrome.mouse_pos.is_some()
            || self.chrome.titlebar_hover
            || self.chrome.dock_revealed
            || self.chrome.scrub.timeline_hover
            || self.chrome.edge_hover_dwell.is_pending()
            || self.overlays.dir_popup == DirectoryPopup::Hover
            || !self.chrome.cursor_visible
            || self.cursor_hidden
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
        self.cancel_edge_hover_dwell();
        let tb_changed = self.chrome.titlebar_hover;
        let pointer_changed = self.chrome.reset_pointer_visibility();
        // Release the window's hide before the pointer reaches another window or display.
        self.sync_cursor_hidden(false);
        self.chrome.last_cursor_activity = Instant::now();
        if !self.is_fullscreen() {
            self.chrome.last_pointer_pos = None;
        }
        let tl_changed = std::mem::take(&mut self.chrome.scrub.timeline_hover);
        let dock_changed =
            !self.dock_held_by_interaction() && std::mem::take(&mut self.chrome.dock_revealed);
        let mut dirty = pointer_changed || tl_changed || dock_changed;
        if self.overlays.dir_popup == DirectoryPopup::Hover && self.directory_hover_allowed(window)
        {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            self.on_sidebar_hidden(None, cx);
            self.chrome.pending_focus_reconcile = true;
            dirty = true;
        }
        if self.chrome.dock_revealed || self.titlebar_hover_poll_active() {
            self.arm_chrome_hide(cx);
        } else {
            self.chrome.cancel_chrome_hide();
        }
        if dock_changed {
            self.sync_viewport_effects(cx);
        } else if tb_changed {
            self.sync_secondary_subtitle_titlebar_clearance(cx);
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
        // GPUI 0.3 classifies input before translating FileDrop::Entered/Pending to
        // MouseMove. After a key press all drop hitboxes therefore stay suppressed.
        // Dispatch the first drag move as mouse input after releasing the model borrow.
        if window.last_input_was_keyboard() && cx.has_active_drag() {
            let event = ev.clone();
            window.defer(cx, move |window, cx| {
                if window.last_input_was_keyboard() && cx.has_active_drag() {
                    window.dispatch_event(gpui::PlatformInput::MouseMove(event), cx);
                }
            });
            return;
        }
        let previous = self.chrome.mouse_pos.replace(ev.position);
        let pressed = ev.pressed_button.is_some();
        let wake_chrome = should_wake_chrome(self.chrome.last_pointer_pos, ev.position, pressed);
        let wake_pointer = should_wake_cursor(
            self.is_fullscreen(),
            self.chrome.last_pointer_pos,
            ev.position,
            pressed,
        );
        if wake_pointer {
            self.chrome.last_pointer_pos = Some(ev.position);
        }
        let t = ThemeTokens::of(cx);
        let pres = self.shell_presentation();
        let edge_mode = self.directory_edge_hover_mode(pressed, window);
        let (prev_zone, cur_zone) = if edge_mode == DirectoryEdgeHoverMode::Disabled {
            (DirectoryZone::Outside, DirectoryZone::Outside)
        } else {
            (
                previous.map_or(DirectoryZone::Outside, |pos| {
                    self.directory_zone_at(pos, edge_mode, window, t)
                }),
                self.directory_zone_at(ev.position, edge_mode, window, t),
            )
        };
        match step_directory_hover(
            edge_mode,
            self.overlays.dir_popup,
            &mut self.chrome.edge_hover_dwell,
            prev_zone,
            cur_zone,
        ) {
            DirectoryHoverAction::None => {}
            DirectoryHoverAction::CancelDwell => {
                self.chrome.edge_hover_dwell_task = None;
            }
            DirectoryHoverAction::ArmDwell(seq) => {
                self.schedule_edge_hover_dwell(seq, cx);
            }
            DirectoryHoverAction::SetPopup(next) => {
                self.chrome.edge_hover_dwell_task = None;
                self.apply_directory_popup_transition(next, window, cx);
            }
        }
        let in_hot = !self.has_blocking_overlay()
            && ev.position.x >= px(0.)
            && ev.position.x < window.viewport_size().width
            && ev.position.y >= px(0.)
            && ev.position.y <= pres.top_hover_height(&t);
        if in_hot != self.chrome.titlebar_hover {
            self.chrome.titlebar_hover = in_hot;
            if pres.titlebar != super::TitlebarState::Docked {
                self.sync_secondary_subtitle_titlebar_clearance(cx);
                self.notify_ui(cx);
            }
        }
        if self.titlebar_hover_poll_active() {
            self.arm_chrome_hide(cx);
        }
        let mut cursor_woken = false;
        if (!self.chrome.cursor_visible || self.cursor_hidden)
            && (wake_pointer
                || in_hot
                || (!self.is_fullscreen()
                    && !self.pointer_in_cursor_hide_zone(ev.position, window, cx)))
        {
            self.wake_cursor(cx);
            cursor_woken = true;
        }
        match self.active_pointer_drag() {
            Some(ActivePointerDrag::Panel) => {
                if ev.pressed_button == Some(MouseButton::Left) {
                    self.move_panel_drag(ev.position, window, false, cx);
                } else {
                    self.cancel_panel_drag();
                    self.notify_ui(cx);
                    cx.stop_propagation();
                }
                return;
            }
            Some(ActivePointerDrag::InfoCard) => {
                if let Some((start_mx, start_my, start_left, start_top)) = self.overlays.info_drag {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let raw = (
                            start_left + (f32::from(ev.position.x) - start_mx),
                            start_top + (f32::from(ev.position.y) - start_my),
                        );
                        self.overlays.info_pos = Some(crate::ui::info::clamp_dragged_info_pos(
                            self, raw, window, t,
                        ));
                        self.notify_ui(cx);
                    } else {
                        self.overlays.info_drag = None;
                        self.wake_cursor(cx);
                        self.notify_ui(cx);
                    }
                }
                return;
            }
            Some(ActivePointerDrag::TextField) => {
                if self.handle_text_field_drag_move(ev, window, cx) {
                    cx.stop_propagation();
                }
                return;
            }
            Some(ActivePointerDrag::PluginSlider) => {
                if self.handle_plugin_slider_drag_move(
                    ev.position,
                    ev.pressed_button == Some(MouseButton::Left),
                    window,
                    cx,
                ) {
                    cx.stop_propagation();
                }
                return;
            }
            Some(ActivePointerDrag::Scrollbar(_)) => {
                let _ = self.handle_scrollbar_drag_move(ev, cx);
                return;
            }
            Some(ActivePointerDrag::Volume) => {
                if ev.pressed_button == Some(MouseButton::Left) {
                    self.set_volume_from_x(ev.position.x, cx);
                } else {
                    self.chrome.scrub.dragging_volume = false;
                    self.flush_deferred_memory_save(cx);
                    self.reconcile_dock_hover(window, cx);
                    self.wake_cursor(cx);
                    self.notify_ui(cx);
                }
                return;
            }
            Some(ActivePointerDrag::TimelineSeek) => {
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
                    self.reconcile_dock_hover(window, cx);
                }
                self.notify_ui(cx);
                return;
            }
            Some(ActivePointerDrag::ViewportPan) => {
                if ev.pressed_button == Some(MouseButton::Left) {
                    if self
                        .active()
                        .pending_click_origin
                        .is_some_and(|start| pointer_distance(start, ev.position) > 5.)
                    {
                        self.active_mut().pending_click_origin = None;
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
                } else if self.active_mut().clear_viewport_gestures() {
                    self.notify_ui(cx);
                }
                return;
            }
            None => {}
        }
        if self.dock_is_visible() && self.chrome.scrub.timeline_hover {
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
            if let Some(start) = self.active().pending_win_drag_origin
                && pointer_distance(start, ev.position) > WINDOW_DRAG_THRESHOLD
            {
                self.active_mut().clear_viewport_gestures();
                self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
                platform::begin_window_drag(window);
                self.wake_cursor(cx);
                return;
            }
        } else if self.active_mut().clear_viewport_gestures() {
            self.notify_ui(cx);
        }
        let vp = window.viewport_size();
        let in_dock_zone = (self.is_fullscreen() || self.playback_view().kind().is_some())
            && !self.has_blocking_overlay()
            && self.pointer_in_dock_reveal_zone(ev.position, vp, t);
        if in_dock_zone && (!self.is_fullscreen() || wake_chrome || self.chrome.dock_revealed) {
            self.reveal_dock(cx);
        } else {
            if !in_dock_zone && self.chrome.dock_revealed && !self.dock_held_by_interaction() {
                self.hide_dock_immediately(cx);
            }
            if !cursor_woken
                && (wake_pointer
                    || in_hot
                    || (!self.is_fullscreen()
                        && !self.chrome.cursor_visible
                        && !self.pointer_in_cursor_hide_zone(ev.position, window, cx)))
            {
                if !self.chrome.cursor_visible
                    || self.cursor_hidden
                    || self.cursor_auto_hide_eligible()
                {
                    self.wake_cursor(cx);
                }
            } else if !cursor_woken
                && self.chrome.cursor_visible
                && self.cursor_auto_hide_eligible()
            {
                self.arm_chrome_hide(cx);
            }
        }
    }

    pub(in crate::ui) fn on_root_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panels.drag.is_some() {
            self.move_panel_drag(ev.position, window, true, cx);
            return;
        }
        if self.handle_text_field_drag_up(ev.position, window, cx) {
            self.notify_ui(cx);
            cx.stop_propagation();
        }
        if self.finish_plugin_slider_drag(Some(ev.position), window, cx) {
            cx.stop_propagation();
        }
        let click_origin = self.active_mut().pending_click_origin.take();
        let drag_released = self.active_mut().clear_viewport_gestures();
        if let Some(start) = click_origin
            && pointer_distance(start, ev.position) <= 5.
            && ev.position.x >= px(0.)
            && ev.position.y >= px(0.)
            && ev.position.x < window.viewport_size().width
            && ev.position.y < window.viewport_size().height
            && !self.input_context().overlay
        {
            self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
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
        if self.overlays.info_drag.take().is_some() {
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        let volume_released = std::mem::take(&mut self.chrome.scrub.dragging_volume);
        if volume_released {
            self.flush_deferred_memory_save(cx);
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        self.finish_scrollbar_drag(cx);
        if drag_released {
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        let seek_released = self.chrome.scrub.seeking;
        self.finish_seek(ev.position.x, cx);
        if volume_released || seek_released || self.chrome.dock_revealed {
            let vp = window.viewport_size();
            if ev.position.x >= px(0.)
                && ev.position.y >= px(0.)
                && ev.position.x <= vp.width
                && ev.position.y <= vp.height
            {
                self.chrome.mouse_pos = Some(ev.position);
            } else {
                self.chrome.mouse_pos = None;
                self.cancel_edge_hover_dwell();
            }
            self.reconcile_dock_hover(window, cx);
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
            self.seek_to_ratio(ratio, true);
        } else {
            self.flush_progress_async(cx);
        }
        self.schedule_seek_preview_timeout(None, cx);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fullscreen_side_hover_is_disabled_in_bottom_drawer_mode() {
        assert!(super::should_allow_directory_hover(
            false, false, false, false
        ));
        assert!(!super::should_allow_directory_hover(
            false, false, true, false
        ));
        assert!(!super::should_allow_directory_hover(
            true, false, false, false
        ));
        assert!(!super::should_allow_directory_hover(
            false, true, false, false
        ));
        assert!(!super::should_allow_directory_hover(
            false, false, false, true
        ));
    }
}
