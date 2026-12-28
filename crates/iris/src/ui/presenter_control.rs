//! Dual-screen fullscreen Presenter Control Window (`投屏控制台`, #324).
//!
//! When the main player window is thrown fullscreen onto another display (e.g. from operator
//! Screen 1 onto audience projector Screen 2 via `F12` or the titlebar display button), this
//! lightweight companion GPUI window opens on the original operator screen so the operator can
//! scrub the timeline, adjust volume/speed, switch files, or exit fullscreen without ever
//! moving the cursor onto the audience screen.
//!
//! Guarantees:
//! - Strictly observes the parent `IrisWindow` / `WindowShell` — ZERO new `Session`, ZERO new
//!   `PluginHost` window, and ZERO background threads.
//! - Suppresses transient playback OSD pills on the audience screen while operating from this
//!   console, keeping the projected video clean.
//! - Closes automatically when fullscreen exits, when fullscreen moves back onto this display,
//!   or when the parent window closes.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, Context, DisplayId, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PathPromptOptions, Pixels, Render, ScrollHandle, Size, StatefulInteractiveElement, Styled,
    Subscription, WeakEntity, Window, WindowHandle, canvas, div, point, px, size,
};
use iris_app::sidebar_pages::{PlaylistEdit, PlaylistView, PlaylistVirtualRow};
use iris_core::catalog::CatalogItemKind;
use iris_core::keymap::{Keymap, canonical_binding, normalize_gpui_keystroke};
use iris_core::library::Kind;
use iris_core::player::{SeekStatus, format_time};

use super::IrisWindow;
use super::actions::CONTENT_ACTIONS;
use super::content_control::ContentIntent;
use super::kit::list_row::{drag_scrollbar, interactive_scrollbar};
use super::kit::{
    Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, text_label, tip, vstack,
};
use super::volume::{VOLUME_BAR_COUNT, volume_filled_bars, volume_from_bar_ratio};
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

pub(in crate::ui) const PRESENTER_DEFAULT_W: f32 = 560.;
pub(in crate::ui) const PRESENTER_DEFAULT_H: f32 = 380.;
pub(in crate::ui) const PRESENTER_MIN_W: f32 = 420.;
pub(in crate::ui) const PRESENTER_MIN_H: f32 = 200.;

const SEEK_DRAG_INTERVAL: Duration = Duration::from_millis(40);
const PRESENTER_SPEED_STEPS: &[f64] = &[0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// Result of planning cross-display fullscreen presentation for a display throw request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum PresenterThrowPlan {
    /// Open or focus the Presenter Control Window on `control_display`, remembering
    /// `return_display` so exiting fullscreen brings the player window back off the audience screen.
    OpenControl {
        control_display: DisplayId,
        return_display: Option<DisplayId>,
    },
    /// Same-screen fullscreen (or returning fullscreen onto the operator screen): close any
    /// open Presenter Control Window and clear return-display tracking.
    CloseControl,
}

/// Decides whether throwing fullscreen onto `target_display` should open/refocus a companion
/// Presenter Control Window on the operator display or close it.
pub(in crate::ui) fn plan_presenter_throw(
    origin_display: Option<DisplayId>,
    target_display: DisplayId,
    previous_origin: Option<DisplayId>,
) -> PresenterThrowPlan {
    if previous_origin == Some(target_display) {
        return PresenterThrowPlan::CloseControl;
    }
    if let Some(prev) = previous_origin {
        return PresenterThrowPlan::OpenControl {
            control_display: prev,
            return_display: Some(prev),
        };
    }
    if let Some(orig) = origin_display
        && orig != target_display
    {
        return PresenterThrowPlan::OpenControl {
            control_display: orig,
            return_display: Some(orig),
        };
    }
    PresenterThrowPlan::CloseControl
}

/// Centers the Presenter Control Window cleanly inside `work_area` while clamping to fit
/// smaller displays with comfortable margins.
pub(in crate::ui) fn clamp_presenter_window_bounds(
    desired: Size<Pixels>,
    work_area: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    let Some(area) = work_area else {
        return Bounds {
            origin: point(px(80.), px(80.)),
            size: desired,
        };
    };
    let margin = 24.;
    let avail_w = (f32::from(area.size.width) - margin * 2.).max(PRESENTER_MIN_W);
    let avail_h = (f32::from(area.size.height) - margin * 2.).max(PRESENTER_MIN_H);
    let w = f32::from(desired.width)
        .min(avail_w)
        .min(f32::from(area.size.width).max(160.));
    let h = f32::from(desired.height)
        .min(avail_h)
        .min(f32::from(area.size.height).max(160.));
    let x = f32::from(area.origin.x) + ((f32::from(area.size.width) - w) * 0.5).max(0.);
    let y = f32::from(area.origin.y) + ((f32::from(area.size.height) - h) * 0.5).max(0.);
    Bounds {
        origin: point(px(x), px(y)),
        size: size(px(w), px(h)),
    }
}

fn pointer_bar_ratio(pointer_x: Pixels, bounds: Option<Bounds<Pixels>>) -> Option<f32> {
    let b = bounds?;
    if b.size.width <= px(0.) {
        return None;
    }
    let ratio = ((pointer_x - b.origin.x) / b.size.width).clamp(0., 1.);
    ratio.is_finite().then_some(ratio)
}

fn next_presenter_speed(current: f64) -> f64 {
    for &step in PRESENTER_SPEED_STEPS {
        if step > current + 0.01 {
            return step;
        }
    }
    PRESENTER_SPEED_STEPS[0]
}

/// Keymap-driven presenter controls dispatched from [`PresenterControlWindow::on_key_down`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresenterNavKey {
    FullscreenDisplay(usize),
    Control(ContentIntent),
    Seek(bool),
    Volume(i8),
    Mute,
}

fn normalized_host_binding(spec: &str) -> Option<String> {
    let canonical = canonical_binding(spec)?;
    if canonical.starts_with("secondary-") {
        return Some(canonical);
    }
    let host_primary = if crate::platform::IS_MACOS {
        "cmd-"
    } else {
        "ctrl-"
    };
    if let Some(pos) = canonical.find(host_primary) {
        let mut rebuilt = String::with_capacity(canonical.len() + 6);
        rebuilt.push_str("secondary-");
        rebuilt.push_str(&canonical[..pos]);
        rebuilt.push_str(&canonical[pos + host_primary.len()..]);
        return canonical_binding(&rebuilt);
    }
    Some(canonical)
}

/// This window only forwards controls it can perform without showing player OSDs.
/// Look up the entire chord in the parent surface, including user extras.
pub(super) fn presenter_nav_key(
    keymap: &Keymap,
    scope: u8,
    key: &Keystroke,
) -> Option<PresenterNavKey> {
    use PresenterNavKey::*;
    let mods = key.modifiers;
    if mods.function {
        return None;
    }
    let typed =
        normalize_gpui_keystroke(&key.key, mods.platform, mods.control, mods.alt, mods.shift)?;
    [
        ("fullscreen_display_1", FullscreenDisplay(0)),
        ("fullscreen_display_2", FullscreenDisplay(1)),
        ("seek_back", Seek(false)),
        ("seek_forward", Seek(true)),
        ("volume_up", Volume(5)),
        ("volume_down", Volume(-5)),
        ("toggle_mute", Mute),
    ]
    .into_iter()
    .chain(
        CONTENT_ACTIONS
            .iter()
            .map(|&(id, intent)| (id, Control(intent))),
    )
    .find_map(|(id, command)| {
        keymap
            .effective_keys_in_scope(id, scope)
            .iter()
            .any(|spec| normalized_host_binding(spec).as_deref() == Some(typed.as_str()))
            .then_some(command)
    })
    .or_else(|| {
        if scope == iris_core::keymap::SCOPE_DOCUMENT {
            ContentIntent::document_key(keymap, &typed).map(Control)
        } else {
            None
        }
    })
}

/// Project the active list in playback order. Queue slots and source
/// occurrences can differ from their underlying indices in shuffle mode.
fn presenter_playlist(
    model: &gpui::Entity<super::WindowShell>,
    presenter: &PresenterControlWindow,
    window: &Window,
    cx: &Context<PresenterControlWindow>,
) -> impl IntoElement + use<> {
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let view = shell.app.playlist_view();
    let count = presenter_list_len(&view);
    let scroll = &presenter.queue_scroll;
    let control = cx.weak_entity();
    // GPUI measures virtual rows after render. Refresh only when the measured
    // track changed, including the first frame of a paused presentation.
    if count > 0 {
        let handle = scroll.0.borrow().base_handle.clone();
        let before = (handle.bounds().size, handle.max_offset());
        let owner = control.clone();
        window.on_next_frame(move |_, cx| {
            if before != (handle.bounds().size, handle.max_offset()) {
                let _ = owner.update(cx, |_, cx| cx.notify());
            }
        });
    }
    let weak = model.downgrade();
    let t = ThemeTokens::of(cx);
    let scrollbar = interactive_scrollbar(
        scroll,
        presenter.queue_grab.is_some(),
        0.,
        t,
        move |grab, _, cx| {
            let _ = control.update(cx, |this, cx| {
                this.queue_grab = Some(grab);
                cx.notify();
            });
        },
    );
    div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .px(px(SPACE_SM))
        .when(count == 0, |d| {
            d.child(
                div()
                    .p(px(SPACE_SM))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick(
                        "播放列表为空，可在当前目录中选择文件",
                        "Playlist empty. Choose a file in Directory.",
                    )),
            )
        })
        .when(count > 0, |d| {
            d.child(
                gpui::uniform_list("presenter-queue", count, move |range, _, cx| {
                    let Some(model) = weak.upgrade() else {
                        return vec![];
                    };
                    let view = model.read(cx).app.playlist_view();
                    range
                        .filter_map(|slot| {
                            let (key, title, active) = if view.queue_is_empty() {
                                (
                                    view.row_key(PlaylistVirtualRow::Source {
                                        source_index: slot,
                                    })?,
                                    view.source_title_at(slot)?,
                                    view.anchor() == Some(slot),
                                )
                            } else {
                                let ix = view.queue_index(slot)?;
                                (
                                    view.queue_key_at_slot(slot)?,
                                    view.queue_item_by_index(ix)?.title.as_str(),
                                    view.current_queue_index() == Some(ix),
                                )
                            };
                            Some(
                                hstack(SPACE_SM)
                                    .id(super::kit::stable_element_id("presenter-queue-row", &key))
                                    .w_full()
                                    .h(px(30.))
                                    .px(px(SPACE_SM))
                                    .rounded(t.radius_sm)
                                    .cursor_pointer()
                                    .text_size(t.text_sm)
                                    .text_color(t.text)
                                    .when(active, |d| d.bg(t.selected).text_color(t.accent))
                                    .hover(|s| s.bg(t.hover))
                                    .child((slot + 1).to_string())
                                    .child(ellipsis_text(title.to_owned()).flex_1())
                                    .on_click(super::views::model_listener(
                                        &model,
                                        move |shell, _, _, cx| {
                                            if shell.chrome.presenter_origin_display.is_some()
                                                && !shell.has_active_modal()
                                                && shell.activate_playlist_row(
                                                    &key,
                                                    PlaylistEdit::Play,
                                                    cx,
                                                )
                                            {
                                                shell.notify_ui(cx);
                                            }
                                        },
                                    )),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(scroll)
                .size_full(),
            )
            .child(scrollbar)
        })
}

fn presenter_list_len(view: &PlaylistView<'_>) -> usize {
    if view.queue_is_empty() {
        view.source_len()
    } else {
        view.queue_len()
    }
}

#[derive(Clone, Copy)]
struct PresenterSeek {
    // Seeking can cancel a pending variant without replacing the playing item.
    // Bind the drag to that item, not the pending load.
    generation: u64,
    ratio: f32,
    last_dispatch: Instant,
}

impl PresenterSeek {
    fn preview(self, generation: u64) -> Option<f32> {
        (self.generation == generation).then_some(self.ratio)
    }

    fn drag(&mut self, ratio: f32, now: Instant) -> bool {
        self.ratio = ratio;
        if now.duration_since(self.last_dispatch) < SEEK_DRAG_INTERVAL {
            return false;
        }
        self.last_dispatch = now;
        true
    }
}

/// Standalone compact GPUI window for controlling a fullscreen parent `IrisWindow`
/// from another display.
pub(in crate::ui) struct PresenterControlWindow {
    parent: WeakEntity<IrisWindow>,
    parent_handle: WindowHandle<IrisWindow>,
    target_display_num: usize,
    focus: FocusHandle,
    focused_once: bool,
    appearance: Option<crate::platform::WindowAppearanceState>,
    appearance_obs: Option<Subscription>,
    parent_obs: Option<Subscription>,
    shell_obs: Option<Subscription>,
    progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    seek: Option<PresenterSeek>,
    dragging_volume: bool,
    list_scroll: ScrollHandle,
    queue_scroll: gpui::UniformListScrollHandle,
    queue_grab: Option<f32>,
    show_directory: bool,
}

impl PresenterControlWindow {
    pub(in crate::ui) fn new(
        parent: WeakEntity<IrisWindow>,
        parent_handle: WindowHandle<IrisWindow>,
        target_display_num: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            parent,
            parent_handle,
            target_display_num,
            focus: cx.focus_handle(),
            focused_once: false,
            appearance: None,
            appearance_obs: None,
            parent_obs: None,
            shell_obs: None,
            progress_bounds: Rc::new(Cell::new(None)),
            vol_bounds: Rc::new(Cell::new(None)),
            seek: None,
            dragging_volume: false,
            list_scroll: ScrollHandle::new(),
            queue_scroll: Default::default(),
            queue_grab: None,
            show_directory: false,
        }
    }

    fn parent_shell(&self, cx: &gpui::App) -> Option<gpui::Entity<super::WindowShell>> {
        self.parent
            .upgrade()
            .map(|view| view.read(cx).shell_entity())
    }

    fn with_parent_shell(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut super::WindowShell, &mut Context<super::WindowShell>),
    ) {
        if let Some(shell) = self.parent_shell(cx) {
            shell.update(cx, |this, cx| {
                f(this, cx);
                this.notify_ui(cx);
            });
        }
    }

    fn exit_parent_fullscreen(&mut self, cx: &mut Context<Self>) {
        let handle = self.parent_handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.exit_presenter_fullscreen(window, cx);
                });
            });
        });
    }

    fn throw_parent_to_display(&mut self, display_index: usize, cx: &mut Context<Self>) {
        let handle = self.parent_handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.fullscreen_on_display(display_index, window, cx);
                });
            });
        });
    }

    pub(in crate::ui) fn seek_preview(&self, generation: u64) -> Option<f32> {
        self.seek?.preview(generation)
    }

    fn dispatch_seek(&self, seek: PresenterSeek, exact: bool, cx: &mut Context<Self>) {
        self.with_parent_shell(cx, |shell, _cx| {
            if let Some(ratio) = seek.preview(shell.playback().committed_generation()) {
                shell.seek_to_ratio(ratio, exact);
            }
        });
    }

    fn cancel_seek(&mut self, cx: &mut gpui::App) {
        // Blur or close may replace mouse-up. Persist only an already landed
        // preview. An outstanding request will flush at its own seek boundary.
        if let Some(seek) = self.seek.take()
            && let Some(shell) = self.parent_shell(cx)
        {
            shell.update(cx, |shell, cx| {
                if seek.generation == shell.playback().committed_generation()
                    && shell.playback_view().state().seek_status == SeekStatus::Settled
                {
                    shell.flush_progress_async(cx);
                }
            });
        }
    }

    fn set_volume_from_x(&self, x: Pixels, cx: &mut Context<Self>) {
        let Some(ratio) = pointer_bar_ratio(x, self.vol_bounds.get()) else {
            return;
        };
        self.with_parent_shell(cx, |shell, cx| {
            let vol = volume_from_bar_ratio(f64::from(ratio), shell.settings().max_volume());
            let (out, wb) = shell.app.set_volume(vol, Instant::now());
            shell.apply_remembered_playback_action_silent(out, wb, cx);
        });
    }

    fn open_file_into_parent(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.parent_shell(cx) else {
            return;
        };
        let (loc, epoch) = {
            let s = shell.read(cx);
            (s.ui_locale(), s.app.privacy_epoch())
        };
        let mixed = cx.can_select_mixed_files_and_dirs();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: mixed,
            multiple: true,
            prompt: Some(loc.pick("打开投屏文件", "Open Media to Present").into()),
        });
        let parent_shell = shell.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = cx.update(|_, cx| {
                    if let Some(shell) = parent_shell.upgrade() {
                        shell.update(cx, |this, cx| {
                            if this.app.privacy_epoch() != epoch {
                                return;
                            }
                            this.open_paths(paths, cx);
                            this.notify_ui(cx);
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(grab) = self.queue_grab {
            if ev.pressed_button == Some(MouseButton::Left) {
                drag_scrollbar(&self.queue_scroll, ev.position.y, grab);
            } else {
                self.queue_grab = None;
            }
            cx.notify();
            return;
        }
        if let Some(seek) = &mut self.seek {
            if ev.pressed_button == Some(MouseButton::Left) {
                if let Some(ratio) = pointer_bar_ratio(ev.position.x, self.progress_bounds.get()) {
                    if seek.drag(ratio, Instant::now()) {
                        let preview = *seek;
                        self.dispatch_seek(preview, false, cx);
                    }
                    cx.notify();
                }
            } else {
                self.finish_seek(ev.position.x, cx);
            }
            return;
        }
        if self.dragging_volume {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.set_volume_from_x(ev.position.x, cx);
            } else {
                self.dragging_volume = false;
                self.with_parent_shell(cx, |shell, cx| shell.flush_deferred_memory_save(cx));
                cx.notify();
            }
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.queue_grab.take().is_some() {
            cx.notify();
        }
        self.finish_seek(ev.position.x, cx);
        if self.dragging_volume {
            self.dragging_volume = false;
            self.with_parent_shell(cx, |shell, cx| shell.flush_deferred_memory_save(cx));
            cx.notify();
        }
    }

    fn finish_seek(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(mut seek) = self.seek.take() {
            if let Some(ratio) = pointer_bar_ratio(x, self.progress_bounds.get()) {
                seek.ratio = ratio;
            }
            self.dispatch_seek(seek, true, cx);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        use PresenterNavKey::*;
        if ev.keystroke.key == "escape" && ev.keystroke.modifiers == gpui::Modifiers::default() {
            if !ev.is_held {
                self.exit_parent_fullscreen(cx);
            }
            cx.stop_propagation();
            return;
        }
        let Some(command) = self.parent_shell(cx).and_then(|shell| {
            let s = shell.read(cx);
            presenter_nav_key(&s.live_keymap(), s.shortcut_scope(), &ev.keystroke)
        }) else {
            return;
        };
        cx.stop_propagation();
        if ev.is_held
            && !matches!(
                command,
                Control(ContentIntent::StepPhoto(_)) | Seek(_) | Volume(_)
            )
        {
            return;
        }
        match command {
            FullscreenDisplay(display) => self.throw_parent_to_display(display, cx),
            Control(intent) => self.with_parent_shell(cx, |shell, cx| {
                shell.run_content(intent, false, cx);
            }),
            Seek(forward) => self.with_parent_shell(cx, |shell, cx| {
                let out = shell.app.seek_relative_step(forward);
                shell.apply_playback_action_silent(out, cx);
            }),
            Volume(delta) => self.with_parent_shell(cx, |shell, cx| {
                match shell.app.adjust_volume_by(f64::from(delta), Instant::now()) {
                    Ok(wb) => shell.apply_workbench_changes(wb, None, cx),
                    Err(err) => log::warn!("presenter volume change failed: {err:#}"),
                }
            }),
            Mute => self.with_parent_shell(cx, |shell, cx| {
                let (out, wb) = shell.app.toggle_mute();
                shell.apply_remembered_playback_action_silent(out, wb, cx);
            }),
        }
    }
}

impl Render for PresenterControlWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent_view) = self.parent.upgrade() else {
            window.remove_window();
            return div().size_full().into_any_element();
        };
        let shell_entity = parent_view.read(cx).shell_entity();
        if self.appearance_obs.is_none() {
            self.appearance_obs = Some(super::observe_native_window_appearance(
                window,
                |this: &mut Self| this.appearance = None,
                cx,
            ));
        }
        if self.parent_obs.is_none() {
            self.parent_obs = Some(cx.observe(&parent_view, |_, _, cx| cx.notify()));
        }
        if self.shell_obs.is_none() {
            self.shell_obs = Some(cx.observe(&shell_entity, |_, _, cx| cx.notify()));
        }
        if !self.focused_once {
            self.focused_once = true;
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.queue_grab = None;
                    this.cancel_seek(cx);
                    cx.notify();
                }
            })
            .detach();
            cx.on_release(|this, cx| this.cancel_seek(cx)).detach();
            window.focus(&self.focus, cx);
        }

        let t = ThemeTokens::of(cx);
        let _ = crate::platform::sync_window_appearance_for_tokens(
            window,
            &t,
            &mut self.appearance,
            cx,
        );
        let fonts = ThemeFonts::of(cx);
        let ui_font = fonts.ui;
        let mono_font = fonts.mono;

        let (
            still_presenting,
            generation,
            loc,
            title,
            media_meta,
            paused,
            duration,
            time_pos,
            volume,
            muted,
            max_vol,
            speed,
            seek_step,
            is_timed,
            current_uri,
            playable_items,
            target_display_num,
            (previous, prev_hint),
            (next, next_hint),
            (play, play_hint),
        ) = {
            let shell = shell_entity.read(cx);
            let loc = shell.ui_locale();
            let presenting = shell.chrome.presenter_origin_display.is_some();
            let view = shell.playback_view();
            let st = view.state();
            let title = shell
                .document_viewer
                .title()
                .or_else(|| {
                    view.current()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .or_else(|| view.current_title().map(str::to_string))
                .unwrap_or_else(|| loc.pick("未打开媒体", "No Media").to_string());
            let media_meta = shell
                .document_viewer
                .position_label()
                .or_else(|| shell.playback().media_info());
            let is_timed = matches!(view.kind(), Some(Kind::Video | Kind::Audio));
            let current_uri = view.current_media_uri();
            let playable_items: Vec<_> = if self.show_directory {
                shell
                    .catalog()
                    .items()
                    .iter()
                    .filter(|item| matches!(item.kind, CatalogItemKind::Media(_)))
                    .cloned()
                    .collect()
            } else {
                vec![]
            };
            let display_num = shell
                .chrome
                .presenter_target_display_num
                .unwrap_or(self.target_display_num);
            let previous = shell.content_step(-1);
            let next = shell.content_step(1);
            let play = shell.content_control(ContentIntent::Pause);
            (
                presenting,
                shell.playback().committed_generation(),
                loc,
                title,
                media_meta,
                play.paused(shell),
                st.duration,
                st.time_pos,
                st.volume,
                st.muted,
                shell.settings().max_volume(),
                st.speed,
                shell.settings().seek_step,
                is_timed,
                current_uri,
                playable_items,
                display_num,
                (previous, shell.key_hint(previous.hint_id())),
                (next, shell.key_hint(next.hint_id())),
                (play, shell.key_hint(play.hint_id())),
            )
        };

        if !still_presenting {
            window.remove_window();
            return div().size_full().into_any_element();
        }

        let has_duration = is_timed && duration.is_finite() && duration > 0.;
        let seek_preview = self.seek_preview(generation);
        let progress_ratio = if let Some(preview) = seek_preview {
            preview
        } else if has_duration {
            (time_pos / duration).clamp(0., 1.) as f32
        } else {
            0.
        };
        let shown_pos = if let Some(preview) = seek_preview
            && has_duration
        {
            f64::from(preview) * duration
        } else {
            time_pos.max(0.)
        };
        let remaining = if has_duration {
            (duration - shown_pos).max(0.)
        } else {
            0.
        };
        let step_label_num = if seek_step.fract() == 0. {
            format!("{seek_step:.0}")
        } else {
            format!("{seek_step:.1}")
        };

        let display_badge = match loc {
            iris_core::locale::UiLocale::ZhHans => format!("投屏 · 显示器 {target_display_num}"),
            iris_core::locale::UiLocale::En => format!("Presenting · Display {target_display_num}"),
        };
        let exit_btn = Button::text(
            "presenter-exit-fs",
            loc.pick("退出全屏", "Exit Fullscreen"),
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        )
        .tooltip(tip(
            loc.pick(
                "退出投屏全屏并回到本屏",
                "Exit fullscreen and return player here",
            ),
            Some("Esc".into()),
        ))
        .on_click(cx.listener(|this, _, _, cx| {
            this.exit_parent_fullscreen(cx);
        }));

        // Header strip
        let header = div()
            .w_full()
            .flex_none()
            .px(px(SPACE_MD))
            .py(px(10.))
            .bg(t.panel)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_SM))
            .child(
                vstack(2.)
                    .flex_1()
                    .min_w_0()
                    .child(
                        hstack(SPACE_SM)
                            .min_w_0()
                            .child(div().size(px(6.)).flex_none().bg(t.accent))
                            .child(
                                ellipsis_text(title)
                                    .flex_1()
                                    .text_size(t.text_md)
                                    .text_color(t.text),
                            ),
                    )
                    .child(
                        hstack(8.)
                            .min_w_0()
                            .child(text_label(display_badge, t.text_xs, t.accent).flex_none())
                            .when_some(media_meta, |d, meta| {
                                d.child(
                                    ellipsis_text(meta)
                                        .flex_1()
                                        .font_family(mono_font.clone())
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim),
                                )
                            }),
                    ),
            )
            .child(exit_btn);

        // Timeline bar + timecode
        let progress_slot = self.progress_bounds.clone();
        let timeline_section = vstack(4.)
            .w_full()
            .flex_none()
            .px(px(SPACE_MD))
            .pt(px(12.))
            .pb(px(6.))
            .child(
                div()
                    .id("presenter-timeline")
                    .relative()
                    .w_full()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .when(has_duration, |d| d.cursor_pointer())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if !has_duration {
                                return;
                            }
                            if let Some(ratio) =
                                pointer_bar_ratio(ev.position.x, this.progress_bounds.get())
                            {
                                let seek = PresenterSeek {
                                    generation,
                                    ratio,
                                    last_dispatch: Instant::now(),
                                };
                                this.seek = Some(seek);
                                this.dispatch_seek(seek, false, cx);
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(if seek_preview.is_some() { 6. } else { 4. }))
                            .rounded(px(2.))
                            .bg(t.line_strong)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(progress_ratio))
                                    .bg(t.accent),
                            ),
                    )
                    .child(
                        canvas(move |b, _, _| progress_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(if has_duration {
                        format!("{} / {}", format_time(shown_pos), format_time(duration))
                    } else {
                        loc.pick("无进度条", "No timeline").to_string()
                    })
                    .child(if has_duration {
                        let state_text = if paused {
                            loc.pick("已暂停", "Paused")
                        } else {
                            loc.pick("播放中", "Playing")
                        };
                        format!("{state_text} · -{}", format_time(remaining))
                    } else {
                        String::new()
                    }),
            );

        // Transport + Volume + Speed + Open
        let prev_btn = Button::icon(previous.element_id("presenter-prev"), Icon::Prev, t)
            .disabled(!previous.enabled())
            .tooltip(tip(previous.step_label(loc), prev_hint))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.with_parent_shell(cx, |shell, cx| {
                    shell.activate_control(previous, window, false, cx)
                });
            }));
        let seek_back_btn = Button::text(
            "presenter-seek-back",
            format!("-{step_label_num}s"),
            ButtonVariant::Chip,
            ButtonSize::Xs,
            t,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.with_parent_shell(cx, |shell, cx| {
                let out = shell.app.seek_relative_step(false);
                shell.apply_playback_action_silent(out, cx);
            });
        }));
        let play_btn = Button::icon(
            play.play_id("presenter-play-pause", paused),
            if paused { Icon::Play } else { Icon::Pause },
            t,
        )
        .selected(!paused)
        .disabled(!play.enabled())
        .accent_when_selected(true)
        .tooltip(tip(
            if paused {
                loc.pick("播放", "Play")
            } else {
                loc.pick("暂停", "Pause")
            },
            play_hint,
        ))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.with_parent_shell(cx, |shell, cx| {
                shell.activate_control(play, window, false, cx)
            });
        }));
        let seek_fwd_btn = Button::text(
            "presenter-seek-fwd",
            format!("+{step_label_num}s"),
            ButtonVariant::Chip,
            ButtonSize::Xs,
            t,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.with_parent_shell(cx, |shell, cx| {
                let out = shell.app.seek_relative_step(true);
                shell.apply_playback_action_silent(out, cx);
            });
        }));
        let next_btn = Button::icon(next.element_id("presenter-next"), Icon::Next, t)
            .disabled(!next.enabled())
            .tooltip(tip(next.step_label(loc), next_hint))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.with_parent_shell(cx, |shell, cx| {
                    shell.activate_control(next, window, false, cx)
                });
            }));

        let mute_btn = Button::icon(
            "presenter-mute",
            if muted || volume <= 0.5 {
                Icon::VolumeMute
            } else {
                Icon::Volume
            },
            t,
        )
        .tooltip(tip(
            if muted {
                loc.pick("取消静音", "Unmute")
            } else {
                loc.pick("静音", "Mute")
            },
            Some("M".into()),
        ))
        .on_click(cx.listener(|this, _, _, cx| {
            this.with_parent_shell(cx, |shell, cx| {
                let (out, wb) = shell.app.toggle_mute();
                shell.apply_remembered_playback_action_silent(out, wb, cx);
            });
        }));

        let filled_bars = volume_filled_bars(volume, muted, max_vol);
        let vol_slot = self.vol_bounds.clone();
        let vol_bars = div()
            .id("presenter-vol-bar")
            .relative()
            .w(px(74.))
            .h(px(22.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.dragging_volume = true;
                    this.set_volume_from_x(ev.position.x, cx);
                    cx.notify();
                }),
            )
            .children((0..VOLUME_BAR_COUNT).map(|i| {
                let lit = i < filled_bars;
                div().flex_1().h(px(12.)).rounded(px(1.)).bg(if lit {
                    t.accent
                } else {
                    t.line_strong
                })
            }))
            .child(
                canvas(move |b, _, _| vol_slot.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            );
        let vol_text = div()
            .w(px(34.))
            .text_right()
            .font_family(mono_font.clone())
            .text_size(t.text_xs)
            .text_color(if muted { t.text_faint } else { t.text_dim })
            .child(if muted {
                "0%".to_string()
            } else {
                format!("{}%", volume.round() as i64)
            });

        let speed_label = format!("{speed:.2}×");
        let speed_btn = Button::text(
            "presenter-speed",
            speed_label,
            ButtonVariant::Chip,
            ButtonSize::Xs,
            t,
        )
        .tooltip(tip(
            loc.pick("点击切换倍速", "Click to cycle playback speed"),
            None,
        ))
        .on_click(cx.listener(move |this, _, _, cx| {
            let next = next_presenter_speed(speed);
            this.with_parent_shell(cx, |shell, cx| {
                let (out, wb) = shell.app.set_speed(next);
                shell.apply_remembered_playback_action_silent(out, wb, cx);
            });
        }));

        let open_btn = Button::icon("presenter-open", Icon::FolderOpen, t)
            .tooltip(tip(
                loc.pick(
                    "打开文件并直接投屏播放",
                    "Open file directly on presenter screen",
                ),
                None,
            ))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_file_into_parent(window, cx);
            }));

        let controls_row = div()
            .w_full()
            .flex_none()
            .px(px(SPACE_MD))
            .pb(px(10.))
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_SM))
            .child(
                hstack(4.)
                    .child(prev_btn)
                    .child(seek_back_btn)
                    .child(play_btn)
                    .child(seek_fwd_btn)
                    .child(next_btn),
            )
            .child(
                hstack(6.)
                    .child(mute_btn)
                    .child(vol_bars)
                    .child(vol_text)
                    .child(speed_btn)
                    .child(open_btn),
            );

        // The playlist belongs to the projected player. Browsing its directory is a separate action.
        let list_section = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(SPACE_MD))
                    .py(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(hstack(SPACE_MD).children([
                        (false, loc.pick("播放列表", "Playlist")),
                        (true, loc.pick("当前目录", "Directory")),
                    ].into_iter().map(|(directory, label)| {
                        div().id(("presenter-list", usize::from(directory)))
                            .cursor_pointer().py(px(SPACE_XS))
                            .text_color(if self.show_directory == directory { t.accent } else { t.text_muted })
                            .hover(|s| s.text_color(t.text))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.show_directory = directory;
                                cx.notify();
                            })).child(label)
                    })))
                    .child(if self.show_directory { playable_items.len() } else { presenter_list_len(&shell_entity.read(cx).app.playlist_view()) }.to_string()),
            )
            .when(!self.show_directory, |d| d.child(presenter_playlist(&shell_entity, self, window, cx)))
            .when(self.show_directory, |d| d.child(
                div()
                    .id("presenter-directory-scroll")
                    .track_scroll(&self.list_scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(SPACE_SM))
                    .pb(px(SPACE_SM))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(playable_items.is_empty(), |d| {
                        d.child(
                            div()
                                .px(px(SPACE_SM))
                                .py(px(12.))
                                .text_size(t.text_sm)
                                .text_color(t.text_faint)
                                .child(loc.pick(
                                    "点击上方文件夹按钮切换投屏文件，悬停在控制按钮上可查看快捷键",
                                    "Open files with the folder button above. Hover over a control to see its shortcut.",
                                )),
                        )
                    })
                    .children(playable_items.into_iter().enumerate().map(|(ix, item)| {
                        let active = current_uri.as_ref().is_some_and(|u| u == &item.uri);
                        let duration_str = item
                            .duration
                            .filter(|d| d.is_finite() && *d > 0.)
                            .map(format_time);
                        let item_for_click = item.clone();
                        div()
                            .id(("presenter-item", ix))
                            .w_full()
                            .px(px(SPACE_SM))
                            .py(px(SPACE_XS))
                            .rounded(t.radius_sm)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_SM))
                            .when(active, |d| d.bg(t.selected))
                            .hover(|s| s.bg(t.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let chosen = item_for_click.clone();
                                this.with_parent_shell(cx, |shell, cx| {
                                    shell.open_catalog_item(chosen, cx);
                                });
                            }))
                            .child(
                                hstack(8.)
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w(px(24.))
                                            .flex_none()
                                            .font_family(mono_font.clone())
                                            .text_size(t.text_xs)
                                            .text_color(if active { t.accent } else { t.text_faint })
                                            .child(format!("{:02}", ix + 1)),
                                    )
                                    .child(
                                        ellipsis_text(item.name)
                                            .flex_1()
                                            .text_size(t.text_sm)
                                            .text_color(if active { t.accent } else { t.text }),
                                    ),
                            )
                            .when_some(duration_str, |d, dur| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .font_family(mono_font.clone())
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(dur),
                                )
                            })
                    })),
            ));

        div()
            .id("presenter-control-root")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.window_bg)
            .font_family(ui_font)
            .text_color(t.text)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.on_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.on_mouse_up(ev, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.on_mouse_up(ev, cx);
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.on_key_down(ev, cx);
            }))
            .child(header)
            .child(timeline_section)
            .child(controls_row)
            .child(list_section)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::actions::media_shortcut_scope;
    use crate::ui::content_control::ContentIntent::{Pause, PhotoAdvance, StepMedia, StepPhoto};
    use gpui::{Bounds, DisplayId, Keystroke, point, px, size};
    use iris_core::keymap::{Keymap, KeymapScheme};
    use iris_core::library::Kind;

    use super::{
        PRESENTER_DEFAULT_H, PRESENTER_DEFAULT_W, PresenterNavKey, PresenterThrowPlan,
        clamp_presenter_window_bounds, next_presenter_speed, plan_presenter_throw,
        pointer_bar_ratio, presenter_nav_key,
    };

    fn disp(raw: u64) -> DisplayId {
        DisplayId::new(raw)
    }

    #[test]
    fn presenter_seek_keeps_throttled_previews_active_only_for_the_dragged_media() {
        use super::{PresenterSeek, SEEK_DRAG_INTERVAL};
        let now = std::time::Instant::now();
        let mut seek = PresenterSeek {
            generation: 4,
            ratio: 0.2,
            last_dispatch: now,
        };
        assert!(!seek.drag(0.5, now));
        assert_eq!(seek.preview(4), Some(0.5));
        assert!(seek.drag(0.7, now + SEEK_DRAG_INTERVAL));
        assert_eq!(seek.preview(4), Some(0.7));
        assert_eq!(seek.preview(5), None);
    }

    #[test]
    fn presenter_throw_opens_control_on_origin_display_and_closes_on_same_display() {
        let screen1 = disp(1);
        let screen2 = disp(2);

        // Screen 1 -> Screen 2: open console on Screen 1 and remember Screen 1 for return.
        assert_eq!(
            plan_presenter_throw(Some(screen1), screen2, None),
            PresenterThrowPlan::OpenControl {
                control_display: screen1,
                return_display: Some(screen1),
            }
        );

        // Already fullscreen on Screen 2 (thrown from Screen 1) -> F12 again refocuses console on Screen 1.
        assert_eq!(
            plan_presenter_throw(Some(screen2), screen2, Some(screen1)),
            PresenterThrowPlan::OpenControl {
                control_display: screen1,
                return_display: Some(screen1),
            }
        );

        // Screen 1 -> Screen 1 (same display fullscreen): no presenter console needed.
        assert_eq!(
            plan_presenter_throw(Some(screen1), screen1, None),
            PresenterThrowPlan::CloseControl
        );

        // Presenting on Screen 2 (console on Screen 1), user throws fullscreen back to Screen 1:
        // Screen 1 is now the fullscreen screen itself, so console closes cleanly.
        assert_eq!(
            plan_presenter_throw(Some(screen2), screen1, Some(screen1)),
            PresenterThrowPlan::CloseControl
        );

        // After F12 -> F11 closes the control on Screen 1, throwing F12 again opens the console
        // on Screen 1 once more without losing Screen 1 as the operator display.
        assert_eq!(
            plan_presenter_throw(Some(screen1), screen2, None),
            PresenterThrowPlan::OpenControl {
                control_display: screen1,
                return_display: Some(screen1),
            }
        );

        // 3-monitor case: presenting on Screen 2 (operator on Screen 1), throw to Screen 3 keeps
        // the presenter console anchored on operator Screen 1.
        let screen3 = disp(3);
        assert_eq!(
            plan_presenter_throw(Some(screen2), screen3, Some(screen1)),
            PresenterThrowPlan::OpenControl {
                control_display: screen1,
                return_display: Some(screen1),
            }
        );
    }

    #[test]
    fn presenter_nav_respects_media_claims_extras_and_reset() {
        let mut km = Keymap::default();
        let resolve = |km: &Keymap, kind, key: &'static str| {
            presenter_nav_key(
                km,
                media_shortcut_scope(Some(kind)),
                &Keystroke::parse(key).unwrap(),
            )
        };
        km.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"photo_next":"pageup"},
            "extra_bindings":{"open_prev":["alt-p"]}
        }"#,
        )
        .unwrap();
        assert_eq!(
            resolve(&km, Kind::Photo, "pageup"),
            Some(PresenterNavKey::Control(StepPhoto(1)))
        );
        assert_eq!(
            resolve(&km, Kind::Video, "pageup"),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert_eq!(
            resolve(&km, Kind::Photo, "alt-p"),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert!(km.reset_binding("photo_next"));
        assert_eq!(
            resolve(&km, Kind::Photo, "pageup"),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert_eq!(
            resolve(&km, Kind::Photo, "right"),
            Some(PresenterNavKey::Control(StepPhoto(1)))
        );
    }

    #[test]
    fn presenter_nav_keys_respect_keymap_schemes_and_custom_bindings() {
        let resolve = |keymap: &Keymap, kind: Option<Kind>, key: &'static str| {
            presenter_nav_key(
                keymap,
                media_shortcut_scope(kind),
                &Keystroke::parse(key).unwrap(),
            )
        };
        let mut keymap = Keymap::default();

        // Fullscreen display keys match F11/F12 and leave Escape to exit fullscreen.
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "f11"),
            Some(PresenterNavKey::FullscreenDisplay(0))
        );
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "f12"),
            Some(PresenterNavKey::FullscreenDisplay(1))
        );
        assert_eq!(resolve(&keymap, Some(Kind::Video), "escape"), None);
        assert_eq!(resolve(&keymap, Some(Kind::Video), "shift-f11"), None);

        // Default PageUp / PageDown navigate queue/playlist across video, photo, and idle (#347 c9).
        for kind in [
            Some(Kind::Video),
            Some(Kind::Audio),
            Some(Kind::Photo),
            None,
        ] {
            assert_eq!(
                resolve(&keymap, kind, "pageup"),
                Some(PresenterNavKey::Control(StepMedia(-1)))
            );
            assert_eq!(
                resolve(&keymap, kind, "pagedown"),
                Some(PresenterNavKey::Control(StepMedia(1)))
            );
        }

        // Photo prev/next (`left`/`right`) only trigger for photos; videos keep seeking on arrows.
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "left"),
            Some(PresenterNavKey::Seek(false))
        );
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "right"),
            Some(PresenterNavKey::Seek(true))
        );
        assert_eq!(
            resolve(&keymap, Some(Kind::Photo), "left"),
            Some(PresenterNavKey::Control(StepPhoto(-1)))
        );
        assert_eq!(
            resolve(&keymap, Some(Kind::Photo), "right"),
            Some(PresenterNavKey::Control(StepPhoto(1)))
        );

        // Custom overrides and extra bindings (including host primary modifier) are honored.
        keymap
            .import_json(
                r#"{
            "scheme":"iris_default",
            "overrides":{"open_next":"alt-]"},
            "extra_bindings":{"fullscreen_display_1":["alt-9"],"open_prev":["secondary-pageup"]}
        }"#,
            )
            .unwrap();
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "alt-9"),
            Some(PresenterNavKey::FullscreenDisplay(0))
        );
        let primary_prev = if crate::platform::IS_MACOS {
            "cmd-pageup"
        } else {
            "ctrl-pageup"
        };
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), primary_prev),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert_eq!(
            resolve(&keymap, Some(Kind::Video), "alt-]"),
            Some(PresenterNavKey::Control(StepMedia(1)))
        );
        assert_eq!(resolve(&keymap, Some(Kind::Video), "pagedown"), None);

        // Alternate schemes (`MpvClassic` `<`/`>`, `Iina` `secondary-left/right`) resolve cleanly.
        let mut mpv_km = Keymap::default();
        mpv_km.scheme = KeymapScheme::MpvClassic;
        assert_eq!(
            resolve(&mpv_km, Some(Kind::Video), "<"),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert_eq!(
            resolve(&mpv_km, Some(Kind::Video), ">"),
            Some(PresenterNavKey::Control(StepMedia(1)))
        );

        let mut iina_km = Keymap::default();
        iina_km.scheme = KeymapScheme::Iina;
        let (iina_prev, iina_next) = if crate::platform::IS_MACOS {
            ("cmd-left", "cmd-right")
        } else {
            ("ctrl-left", "ctrl-right")
        };
        assert_eq!(
            resolve(&iina_km, Some(Kind::Video), iina_prev),
            Some(PresenterNavKey::Control(StepMedia(-1)))
        );
        assert_eq!(
            resolve(&iina_km, Some(Kind::Video), iina_next),
            Some(PresenterNavKey::Control(StepMedia(1)))
        );
    }

    #[test]
    fn presenter_transport_uses_complete_chords_extras_and_live_media() {
        use PresenterNavKey::*;
        let mut keys = Keymap::default();
        let resolve = |keys: &Keymap, kind, key: &'static str| {
            presenter_nav_key(
                keys,
                media_shortcut_scope(Some(kind)),
                &Keystroke::parse(key).unwrap(),
            )
        };
        assert_eq!(resolve(&keys, Kind::Video, "space"), Some(Control(Pause)));
        assert_eq!(
            resolve(&keys, Kind::Photo, "space"),
            Some(Control(PhotoAdvance))
        );
        assert_eq!(resolve(&keys, Kind::Video, "shift-right"), None);
        assert_eq!(resolve(&keys, Kind::Video, "shift-m"), None);
        assert_eq!(resolve(&keys, Kind::Audio, "m"), Some(Mute));
        keys.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"toggle_mute":"f8"},
            "extra_bindings":{"toggle_mute":["alt-f8"]}
        }"#,
        )
        .unwrap();
        assert_eq!(resolve(&keys, Kind::Video, "f8"), Some(Mute));
        assert_eq!(resolve(&keys, Kind::Audio, "alt-f8"), Some(Mute));
        assert_eq!(resolve(&keys, Kind::Audio, "m"), None);
        assert_eq!(resolve(&keys, Kind::Video, "shift-f8"), None);
        keys.scheme = KeymapScheme::MpvClassic;
        assert_eq!(resolve(&keys, Kind::Video, "up"), None);
        assert_eq!(resolve(&keys, Kind::Video, "0"), Some(Volume(5)));
        assert_eq!(resolve(&keys, Kind::Video, "9"), Some(Volume(-5)));
    }

    #[test]
    fn presenter_window_bounds_center_on_origin_work_area_and_clamp_small_monitors() {
        let desired = size(px(PRESENTER_DEFAULT_W), px(PRESENTER_DEFAULT_H));
        let work = Bounds {
            origin: point(px(100.), px(50.)),
            size: size(px(1920.), px(1040.)),
        };
        let centered = clamp_presenter_window_bounds(desired, Some(work));
        assert_eq!(centered.size, desired);
        assert_eq!(centered.origin, point(px(780.), px(380.)));

        let tiny = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(480.), px(320.)),
        };
        let clamped = clamp_presenter_window_bounds(desired, Some(tiny));
        assert!(clamped.size.width <= tiny.size.width);
        assert!(clamped.size.height <= tiny.size.height);
    }

    #[test]
    fn presenter_pointer_ratio_and_speed_cycle_behave_deterministically() {
        let bar = Bounds {
            origin: point(px(20.), px(0.)),
            size: size(px(200.), px(20.)),
        };
        assert_eq!(pointer_bar_ratio(px(20.), Some(bar)), Some(0.0));
        assert_eq!(pointer_bar_ratio(px(120.), Some(bar)), Some(0.5));
        assert_eq!(pointer_bar_ratio(px(260.), Some(bar)), Some(1.0));
        assert_eq!(pointer_bar_ratio(px(0.), Some(bar)), Some(0.0));
        assert_eq!(pointer_bar_ratio(px(50.), None), None);

        assert_eq!(next_presenter_speed(1.0), 1.25);
        assert_eq!(next_presenter_speed(1.5), 2.0);
        assert_eq!(next_presenter_speed(2.0), 0.5);
    }
}
