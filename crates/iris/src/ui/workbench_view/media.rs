//! Visible playback views share the parent clock and at most one analysis tap.
//! Scroll position and follow state live in the rendering window.
use super::{WindowShell, WorkbenchRenderCtx};
use crate::{
    assets::Icon,
    ui::{
        kit::{
            Button, ellipsis_text,
            form::{StepAvailability, stepper_box, toggle},
            hstack, tip_in, vstack,
        },
        views::model_listener,
    },
};
use gpui::{
    AccessibleAction, AnyElement, App, Context, Entity, InteractiveElement, IntoElement,
    ListAlignment, ListOffset, ListState, ParentElement, Role, StatefulInteractiveElement, Styled,
    Task, div, list, prelude::FluentBuilder, px, relative,
};
use iris_api::{ViewNode, v2::Id};
use iris_core::player::{AudioAnalysisMode as Mode, AudioParameters, PlaybackState};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

type Surface = Option<String>;
type MediaIdentity = (Id, Id, Option<u64>, u64);

#[derive(Default)]
struct Reader {
    scroll: Option<ListState>,
    key: Option<u64>,
    anchor: Option<usize>,
    more: bool,
    resume_at: Option<Instant>,
    hide_translation: bool,
    visible: bool,
    text: bool,
    levels: bool,
    spectrum: bool,
}

const FOLLOW_DELAY: Duration = Duration::from_secs(3);

impl Reader {
    fn toggle_translation(&mut self, key: u64, was_visible: bool) -> bool {
        if self.key != Some(key) || self.hide_translation == was_visible {
            return false;
        }
        self.hide_translation = was_visible;
        if let Some(scroll) = &self.scroll {
            scroll.remeasure();
        }
        true
    }

    fn sync_text(
        &mut self,
        key: u64,
        count: usize,
        current: Option<usize>,
        now: Instant,
    ) -> ListState {
        if self.key != Some(key) {
            self.key = Some(key);
            self.scroll = None;
            self.more = false;
            self.hide_translation = false;
            self.resume_at = None;
            self.anchor = None;
        }
        let scroll = self
            .scroll
            .get_or_insert_with(|| ListState::new(count, ListAlignment::Top, px(128.)));
        if scroll.item_count() != count {
            scroll.reset(count);
            self.anchor = None;
        }
        if self.resume_at.is_some_and(|deadline| deadline <= now) {
            self.resume_at = None;
            self.anchor = None;
        }
        if self.resume_at.is_none()
            && let Some(anchor) = current
            && self.anchor != Some(anchor)
        {
            // Anchor on the current row itself. The previous wrapped line
            // may occupy the entire viewport in a narrow auxiliary window.
            scroll.scroll_to(ListOffset {
                item_ix: anchor,
                offset_in_item: px(0.),
            });
            self.anchor = Some(anchor);
        }
        scroll.clone()
    }
}

#[derive(Default)]
pub(super) struct Surfaces {
    identity: Option<MediaIdentity>,
    views: BTreeMap<Surface, Reader>,
    authorized: Mode,
    running: Mode,
    wake: Option<(Instant, Task<()>)>,
}

impl Surfaces {
    fn text_visible(&self) -> bool {
        self.views.values().any(|v| v.visible && v.text)
    }

    fn sync_identity(&mut self, identity: Option<MediaIdentity>) {
        if self.identity != identity {
            // Timed text belongs to the media and survives audio selection changes.
            let text_scope = |(workbench, media, _, privacy)| (workbench, media, privacy);
            if self.identity.map(text_scope) != identity.map(text_scope) {
                self.views.clear();
            }
            self.identity = identity;
            self.authorized = Mode::Off;
            self.wake = None;
        }
    }

    fn demand(&self, playing: bool, params: &AudioParameters) -> Mode {
        if !playing || self.authorized == Mode::Off {
            return Mode::Off;
        }
        if self.authorized == Mode::Spectrum
            && self.views.values().any(|v| v.visible && v.spectrum)
            && params.supports_analysis(Mode::Spectrum)
        {
            Mode::Spectrum
        } else if self.views.values().any(|v| v.visible && v.levels)
            && params.supports_analysis(Mode::Levels)
        {
            Mode::Levels
        } else {
            Mode::Off
        }
    }
}

impl super::WorkbenchUiState {
    pub(in crate::ui) fn position_changed(&self, previous: f64, st: &PlaybackState) -> bool {
        // A paused seek can deliver its final position in a later batch. No
        // boundary timer runs then, and the visible reader may be in an auxiliary.
        previous.floor() != st.time_pos.floor()
            || ((st.paused || st.buffering || st.ended)
                && previous != st.time_pos
                && self.media.borrow().text_visible())
    }
}

impl WindowShell {
    fn media_identity(&self) -> Option<MediaIdentity> {
        let wb = self.app.active_custom_workbench()?;
        let playback = self.playback_view().state();
        // A confirmed numeric aid enables the controls. Bind grants to the
        // selection itself, because a single event batch may switch 1 → 2 → 1.
        let track = playback
            .audio
            .parse::<i64>()
            .ok()
            .map(|_| playback.audio_track_revision);
        Some((
            wb.workbench_instance_id,
            self.plugins().generation().media,
            track,
            self.app.privacy_epoch(),
        ))
    }

    pub(in crate::ui) fn begin_media_view(
        model: &Entity<Self>,
        surface: Surface,
        visible: bool,
        cx: &mut App,
    ) {
        let shell = model.read(cx);
        let wb = shell.app.active_custom_workbench();
        let mut state = shell.workbench_ui.media.borrow_mut();
        if wb.is_none() && state.identity.is_none() && state.running == Mode::Off {
            return;
        }
        state.sync_identity(shell.media_identity());
        if let Some(wb) = wb {
            state
                .views
                .retain(|k, _| k.as_ref().is_none_or(|id| wb.auxiliary_open.contains(id)));
            let reader = state.views.entry(surface).or_default();
            reader.visible = visible;
            reader.text = false;
            reader.levels = false;
            reader.spectrum = false;
        }
        drop(state);
        let weak = model.downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |shell, cx| shell.sync_media_views(cx));
        });
    }

    pub(in crate::ui) fn media_view_visibility(
        &mut self,
        surface: Surface,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(reader) = self.workbench_ui.media.get_mut().views.get_mut(&surface) {
            reader.visible = visible;
            self.sync_media_views(cx);
            if visible {
                self.notify_ui(cx);
            }
        }
    }

    pub(in crate::ui) fn sync_media_views(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let st = self.playback_view().state();
        let playing = self.workbench_media_ready()
            && !self.settings().privacy_mode
            && !st.paused
            && !st.ended
            && !st.buffering;
        let timeline = playing
            && st.audio_parameters.supports_analysis(Mode::Levels)
            && self.wants_stream_levels();
        let st = self.playback_view().state();
        let mut state = self.workbench_ui.media.borrow_mut();
        state.sync_identity(self.media_identity());
        let view_mode = state.demand(playing, &st.audio_parameters);
        let mut wake = (view_mode != Mode::Off).then_some(Duration::from_millis(80));
        if playing
            && state.text_visible()
            && let Some(next) = self
                .plugins()
                .window()
                .timed_text_frame(now)
                .and_then(|f| f.next)
        {
            wake = Some(wake.map_or(next, |old| old.min(next)));
        }
        // Browsing ends even if playback was paused during the scroll.
        for reader in state.views.values().filter(|r| r.visible && r.text) {
            if let Some(next) = reader
                .resume_at
                .and_then(|at| at.checked_duration_since(now))
            {
                wake = Some(wake.map_or(next, |old| old.min(next)));
            }
        }
        state.running = view_mode;
        self.app.set_audio_analysis_mode(view_mode, timeline);
        let Some(delay) = wake else {
            state.wake = None;
            return;
        };
        let due = now + delay;
        if state
            .wake
            .as_ref()
            .is_some_and(|(at, _)| *at <= due && *at > now)
        {
            return;
        }
        state.wake = Some((
            due,
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(delay).await;
                let _ = weak.update(cx, |shell, cx| {
                    shell.workbench_ui.media.get_mut().wake = None;
                    shell.notify_ui(cx);
                });
            }),
        ));
    }
}

pub(super) fn render(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: &str,
    node: &ViewNode,
    surface: Surface,
    cx: &App,
) -> AnyElement {
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let theme = rctx.tokens;
    if shell.settings().privacy_mode || !shell.workbench_media_ready() {
        return div()
            .text_color(theme.text_muted)
            .child("—")
            .into_any_element();
    }
    let mut state = shell.workbench_ui.media.borrow_mut();
    let Some(identity) = state.identity else {
        return div().into_any_element();
    };
    let reader = state.views.entry(surface.clone()).or_default();
    if matches!(node, ViewNode::TimedText { .. }) {
        reader.text = true;
        let Some(frame) = shell.plugins().window().timed_text_frame(Instant::now()) else {
            return div()
                .flex_1()
                .text_color(theme.text_muted)
                .child(loc.pick("这首没有歌词", "No lyrics for this track"))
                .into_any_element();
        };
        let key = frame.key;
        // GPUI also uses the element path for AccessKit. A queued action
        // for an old track must not be delivered to its replacement.
        let track_node = format!("{id}:{key}");
        let scroll = reader.sync_text(key, frame.rows.len(), frame.anchor(), Instant::now());
        let more = reader.more && !shell.has_blocking_overlay();
        let show_translation = frame.translated && !reader.hide_translation;
        drop(state);
        let pages = rctx.pages.clone();
        let read_only = surface.is_some();
        let mut head = hstack(4.)
            .w_full()
            .flex_none()
            .border_b_1()
            .border_color(theme.line)
            .text_size(theme.text_sm)
            .text_color(theme.text)
            .child(ellipsis_text(frame.name.to_owned()).flex_1());
        let menu_surface = surface.clone();
        let mut options = vstack(4.)
            .id(rctx.element_id("text-options", &track_node))
            .w(px(254. * theme.ui_scale))
            .max_h(px(210. * theme.ui_scale))
            .overflow_y_scroll()
            .occlude()
            .border_1()
            .border_color(theme.line)
            .on_mouse_down_out(model_listener(model, move |shell, _, _, cx| {
                if let Some(reader) = shell
                    .workbench_ui
                    .media
                    .get_mut()
                    .views
                    .get_mut(&menu_surface)
                    && reader.key == Some(key)
                    && reader.more
                {
                    reader.more = false;
                    shell.notify_ui(cx);
                }
            }))
            .flex_none()
            .bg(theme.panel)
            .p(px(6.))
            .text_size(theme.text_sm)
            .text_color(theme.text);
        if frame.translated {
            let label = loc.pick("显示译文", "Show translation");
            let surface = surface.clone();
            let change = move |shell: &mut WindowShell,
                               _: &gpui::ClickEvent,
                               _: &mut gpui::Window,
                               cx: &mut Context<WindowShell>| {
                if shell.has_active_modal() || shell.settings().privacy_mode {
                    return;
                }
                if let Some(reader) = shell.workbench_ui.media.get_mut().views.get_mut(&surface)
                    && reader.toggle_translation(key, show_translation)
                {
                    shell.notify_ui(cx);
                }
            };
            let button = Button::compact_icon(
                rctx.element_id("translation", &track_node),
                Icon::Globe,
                theme,
            )
            .aria_label(label)
            .tooltip(tip_in(theme, label, None))
            .selected(show_translation);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let button = if !read_only {
                button.relative().child(probe(
                    shell,
                    if show_translation {
                        "hide-translation"
                    } else {
                        "show-translation"
                    }
                    .to_owned(),
                    "translation",
                ))
            } else {
                button
            };
            head = head.child(button.on_click(model_listener(model, change.clone())));
            options = options.child(
                Button::ghost(rctx.element_id("translation-option", &track_node), theme)
                    .w_full()
                    .justify_between()
                    .px(px(6.))
                    .child(label)
                    .child(if show_translation { "✓" } else { "" })
                    .on_click(model_listener(model, change)),
            );
        }
        if !read_only || frame.translated {
            let surface = surface.clone();
            let label = loc.pick("更多", "More");
            let button =
                Button::compact_icon(rctx.element_id("text-more", &track_node), Icon::More, theme)
                    .aria_label(label)
                    .tooltip(tip_in(theme, label, None))
                    .aria_expanded(more)
                    .selected(more);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let button = if !read_only {
                button
                    .relative()
                    .child(probe(shell, id.to_owned(), "text_more"))
            } else {
                button
            };
            head = head.child(
                button.on_click(model_listener(model, move |shell, _, _, cx| {
                    if shell.has_active_modal() || shell.settings().privacy_mode {
                        return;
                    }
                    if let Some(reader) = shell.workbench_ui.media.get_mut().views.get_mut(&surface)
                        && reader.key == Some(key)
                    {
                        reader.more = !more;
                        shell.notify_ui(cx);
                    }
                })),
            );
        }
        if more && !read_only {
            let change = |delta| {
                let guard = pages.clone();
                model_listener(model, move |shell, _: &gpui::ClickEvent, _, cx| {
                    if !shell.has_active_modal()
                        && shell.media_identity() == Some(identity)
                        && shell
                            .app
                            .active_custom_workbench()
                            .is_some_and(|wb| guard.read(wb, |_| ()).is_some())
                        && shell.app.change_timed_text(key, delta)
                    {
                        shell.notify_ui(cx);
                    }
                })
            };
            if frame.track_count > 1 {
                options = options.child(
                    Button::ghost(rctx.element_id("tracks", &track_node), theme)
                        .w_full()
                        .justify_start()
                        .px(px(6.))
                        .child(loc.pick("换一条字幕或歌词", "Switch subtitles or lyrics"))
                        .on_click(change(None)),
                );
            }
            options = options.child(
                hstack(6.)
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .child(loc.pick("对齐", "Sync"))
                    .child(stepper_box(
                        rctx.element_id("minus", &track_node),
                        rctx.element_id("plus", &track_node),
                        format!("{} {}", frame.offset_ms, loc.pick("毫秒", "ms")),
                        StepAvailability::between(frame.offset_ms, -60_000, 60_000),
                        theme.window_bg,
                        theme,
                        cx,
                        change(Some(-100)),
                        change(Some(100)),
                    )),
            );
        }
        if more {
            head = head.child(gpui::deferred(
                gpui::anchored()
                    .anchor(gpui::Anchor::TopRight)
                    .offset(gpui::point(px(0.), theme.control_h_sm))
                    .snap_to_window()
                    .child(options),
            ));
        }
        let weak = model.downgrade();
        scroll.set_scroll_handler(move |_, _, cx| {
            let _ = weak.update(cx, |shell, cx| {
                if let Some(reader) = shell.workbench_ui.media.get_mut().views.get_mut(&surface)
                    && reader.key == Some(key)
                {
                    reader.resume_at = Some(Instant::now() + FOLLOW_DELAY);
                    shell.sync_media_views(cx);
                }
            });
        });
        let weak = model.downgrade();
        let rows = list(scroll, move |index, _, cx| {
            let Some(model) = weak.upgrade() else {
                return div().into_any_element();
            };
            let shell = model.read(cx);
            let Some(frame) = shell
                .plugins()
                .window()
                .timed_text_frame(Instant::now())
                .filter(|f| f.key == key && !shell.settings().privacy_mode)
            else {
                return div().into_any_element();
            };
            let Some(row) = frame.rows.get(index) else {
                return div().into_any_element();
            };
            let on = frame.active.contains(&(index as u16));
            let mut container = div()
                .id(("segment", index))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .px(px(10.))
                .py(px(8.))
                .gap(px(3.))
                .border_l_2()
                .border_color(if on { theme.accent } else { theme.window_bg })
                .text_color(if on { theme.text } else { theme.text_dim })
                .text_size(theme.text_md);
            // The host's selectable rich text consumes mouse presses. Keep
            // it on non-seekable rows, and reserve the whole seekable row
            // for the single-click transport action.
            let translation = row.translation.as_deref().filter(|_| show_translation);
            if read_only
                || !shell.workbench_seekable()
                || !frame
                    .seek_target(index)
                    .is_some_and(|seconds| seconds <= shell.playback_view().state().duration)
            {
                let text = translation
                    .map_or_else(|| row.text.clone(), |line| format!("{}\n{line}", row.text));
                return container
                    .child(crate::ui::plugin_ui::rich_text::plain_text(
                        ("segment-text", index),
                        text,
                        theme,
                        loc,
                    ))
                    .into_any_element();
            }
            container = container
                .child(div().w_full().child(row.text.clone()))
                .when_some(translation.map(str::to_owned), |d, line| {
                    d.child(
                        div()
                            .w_full()
                            .text_color(theme.text_muted)
                            .text_size(theme.text_sm)
                            .child(line),
                    )
                });
            {
                #[cfg(any(debug_assertions, feature = "devtools"))]
                if index < 8 {
                    container = container.relative().child(probe(
                        shell,
                        format!("segment-{index}"),
                        "seek_absolute",
                    ));
                }
                let guard = pages.clone();
                let weak = model.downgrade();
                let offset = frame.offset_ms;
                let generation = shell.plugins().generation();
                let seek = move |cx: &mut App| {
                    let _ = weak.update(cx, |shell, cx| {
                        if shell.has_active_modal()
                            || !shell.workbench_seekable()
                            || shell.settings().privacy_mode
                            || generation != shell.plugins().generation()
                            || !shell
                                .app
                                .active_custom_workbench()
                                .is_some_and(|wb| guard.read(wb, |_| ()).is_some())
                        {
                            return;
                        }
                        if let Some(seconds) = shell
                            .plugins()
                            .window()
                            .timed_text_frame(Instant::now())
                            .filter(|f| f.key == key && f.offset_ms == offset)
                            .and_then(|f| f.seek_target(index))
                            && seconds <= shell.playback_view().state().duration
                        {
                            shell.commit_workbench_seek(seconds, cx);
                        }
                    });
                };
                let click = seek.clone();
                container = container
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(row.text.clone())
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(|s| s.border_1().border_color(theme.accent))
                    .key_context("WorkbenchButton")
                    .on_click(move |_, _, cx| click(cx))
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| seek(cx));
            }
            container.into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full();
        return vstack(4.)
            .id(rctx.element_id("segments", &track_node))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(head)
            .child(rows)
            .into_any_element();
    }
    let Some(track) = identity.2 else {
        return div()
            .text_color(theme.text_muted)
            .child(loc.pick("这条音轨不能分析", "Analysis unavailable for this track"))
            .into_any_element();
    };
    let spectrum = matches!(node, ViewNode::AudioSpectrum { .. });
    let mode = if spectrum {
        reader.spectrum = true;
        Mode::Spectrum
    } else {
        reader.levels = true;
        Mode::Levels
    };
    if !shell
        .playback_view()
        .state()
        .audio_parameters
        .supports_analysis(mode)
    {
        return div()
            .text_color(theme.text_muted)
            .child(loc.pick("这条音轨不能分析", "Analysis unavailable for this track"))
            .into_any_element();
    }
    let authorized = state.authorized >= mode;
    let enabled = state.running >= mode;
    drop(state);
    let mut view = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(0.))
        .gap_1()
        .text_color(theme.text_muted)
        .text_size(theme.text_xs);
    {
        let label = if spectrum {
            loc.pick("频谱", "Spectrum")
        } else {
            loc.pick("电平", "Levels")
        };
        let pages = rctx.pages.clone();
        let button = toggle(
            rctx.element_id(
                "analysis",
                &format!("{id}:{}:{track}:{}", identity.1.0, identity.3),
            ),
            authorized,
            theme,
            None,
            model_listener(model, move |shell, &next, _, cx| {
                if shell.has_active_modal()
                    || shell.settings().privacy_mode
                    || shell.media_identity() != Some(identity)
                    || !shell
                        .playback_view()
                        .state()
                        .audio_parameters
                        .supports_analysis(mode)
                    || !shell
                        .app
                        .active_custom_workbench()
                        .is_some_and(|wb| pages.read(wb, |_| ()).is_some())
                {
                    return;
                }
                let state = shell.workbench_ui.media.get_mut();
                if state.identity != Some(identity) || (state.authorized >= mode) == next {
                    return;
                }
                state.authorized = if next { mode } else { Mode::Off };
                shell.sync_media_views(cx);
                shell.notify_ui(cx);
            }),
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button = if surface.is_none() {
            button
                .relative()
                .child(probe(shell, id.to_owned(), "analysis"))
        } else {
            button
        };
        view = view.child(
            hstack(8.)
                .w_full()
                .justify_between()
                .text_size(theme.text_sm)
                .text_color(theme.text)
                .child(label)
                .child(button),
        );
    }
    if !authorized || !enabled {
        return view.into_any_element();
    }
    let Some(frame) = shell.playback_view().audio_analysis_frame() else {
        return view
            .child(loc.pick("暂无分析数据", "No measurements"))
            .into_any_element();
    };
    let values = if spectrum {
        frame.bands_db.map(|b| b.to_vec()).unwrap_or_default()
    } else {
        frame.levels.iter().map(|level| level.rms_db).collect()
    };
    if values.is_empty() {
        return view
            .child(loc.pick("这条音轨不能分析", "Analysis unavailable for this track"))
            .into_any_element();
    }
    let mut bars = div().flex().items_end().gap_1().w_full().h(px(64.));
    for (i, db) in values.into_iter().enumerate() {
        let ratio = ((db + 72.) / 72.).clamp(0., 1.);
        let label = if spectrum {
            ["<120", "120", "300", "750", "1.8k", "4.2k"][i].to_owned()
        } else {
            format!("{} · {:.0}", i + 1, frame.levels[i].peak_db)
        };
        bars = bars.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .child(
                    div()
                        .flex()
                        .items_end()
                        .flex_1()
                        .w_full()
                        .child(div().w_full().h(relative(ratio)).bg(theme.accent)),
                )
                .child(label),
        );
    }
    view.child(bars)
        .child(if spectrum {
            "Hz · dBFS"
        } else {
            "RMS · Peak dBFS"
        })
        .into_any_element()
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl WindowShell {
    // Only numeric positions and lifecycle flags, never text, titles or media identifiers.
    pub(in crate::ui) fn debug_media_views(&self) -> String {
        if self.settings().privacy_mode || self.app.active_custom_workbench().is_none() {
            return "{}".to_owned();
        }
        let views = self.workbench_ui.media.borrow();
        let text = self.plugins().window().timed_text_frame(Instant::now());
        let uri = self.playback_view().current_media_uri();
        let source = self
            .plugins()
            .playlist_position(uri.as_ref())
            .map(|(_, i)| i);
        let index = |v: Option<usize>| v.map_or(-1, |i| i as i64);
        let queue = self.app.playlist_view().current_queue_index();
        let active = index(text.as_ref().and_then(|f| f.anchor()));
        let rows = text.as_ref().map_or(0, |f| f.rows.len());
        let frame = self.playback_view().audio_analysis_frame();
        let translation = text.as_ref().is_some_and(|f| {
            f.translated
                && views
                    .views
                    .get(&None)
                    .is_some_and(|v| v.text && v.key == Some(f.key) && !v.hide_translation)
        });
        let sample = views.running != Mode::Off && frame.is_some();
        let spectrum =
            views.running == Mode::Spectrum && frame.is_some_and(|f| f.bands_db.is_some());
        format!(
            r#"{{"source":{},"size":{},"queue":{},"queued":{},"rows":{rows},"active":{active},"seeks":{},"authorized":"{:?}","analysis":"{:?}","sample":{sample},"spectrum":{spectrum},"translation":{translation},"views":{},"variant":{}}}"#,
            index(source),
            self.plugins().playlist().len(),
            index(queue),
            self.catalog().queue().len(),
            self.workbench_ui.seek_dispatches,
            views.authorized,
            views.running,
            views.views.len(),
            index(
                self.plugins()
                    .active_stream_meta()
                    .and_then(|m| m.reported_variant_index())
            )
        )
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn probe(shell: &WindowShell, id: String, action: &'static str) -> impl IntoElement + use<> {
    let plugin_id = shell
        .app
        .active_custom_workbench()
        .map(|w| w.plugin_id.as_str())
        .unwrap_or_default();
    shell
        .workbench_ui
        .probes
        .button(plugin_id, id, action, false, false)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browsing_and_translation_are_local_to_each_reader() {
        let (mut main, mut notes) = (Reader::default(), Reader::default());
        let now = Instant::now();
        main.sync_text(9, 30, Some(0), now);
        notes.sync_text(9, 30, Some(0), now);
        notes.resume_at = Some(now + FOLLOW_DELAY);
        notes.more = true;
        assert!(!notes.toggle_translation(8, true));
        assert!(notes.toggle_translation(9, true));
        assert!(!notes.toggle_translation(9, true));
        main.sync_text(9, 30, Some(27), now);
        notes.sync_text(9, 30, Some(27), now);
        assert_eq!((main.anchor, notes.anchor), (Some(27), Some(0)));
        assert!(!main.hide_translation && !main.more);
        notes.sync_text(9, 30, Some(15), now + FOLLOW_DELAY);
        assert_eq!(notes.anchor, Some(15));
        assert!(notes.hide_translation && notes.resume_at.is_none());
        assert!(notes.toggle_translation(9, false));
        assert!(!notes.hide_translation);
        notes.resume_at = Some(now + FOLLOW_DELAY);
        notes.sync_text(10, 2, Some(1), now);
        assert!(!notes.more && !notes.hide_translation && notes.resume_at.is_none());
        assert_eq!(notes.anchor, Some(1));
        assert_eq!(main.anchor, Some(27));
    }

    #[test]
    fn paused_video_position_after_seek_repaints_visible_readers_in_the_same_second() {
        let mut ui = super::super::WorkbenchUiState::default();
        let mut st = PlaybackState {
            time_pos: 4.8,
            paused: true,
            ..Default::default()
        };
        assert!(!ui.position_changed(4.2, &st));
        for surface in [None, Some("aux".into())] {
            ui.media
                .get_mut()
                .views
                .entry(surface.clone())
                .or_default()
                .text = true;
            assert!(!ui.position_changed(4.2, &st));
            ui.media.get_mut().views.get_mut(&surface).unwrap().visible = true;
            assert!(!ui.position_changed(4.8, &st));
            assert!(ui.position_changed(4.2, &st));
            st.paused = false;
            assert!(!ui.position_changed(4.2, &st));
            assert!(ui.position_changed(3.8, &st));
            st.paused = true;
            ui.media.get_mut().views.clear();
        }
    }

    fn stereo() -> AudioParameters {
        AudioParameters {
            format: Some("s16".into()),
            sample_rate: Some(48000),
            channels: Some("stereo".into()),
            channel_count: Some(2),
            ..Default::default()
        }
    }

    #[test]
    fn new_selection_revokes_grants_even_when_the_final_aid_is_unchanged() {
        let mut s = Surfaces::default();
        let now = Instant::now();
        let identity = |revision| Some((Id(12), Id(3), Some(revision), 0));
        s.sync_identity(identity(1));
        s.authorized = Mode::Spectrum;
        for surface in [None, Some("lyrics".into())] {
            let reader = s.views.entry(surface).or_default();
            reader.visible = true;
            reader.spectrum = true;
            reader.sync_text(37, 20, Some(10), now);
            reader.resume_at = Some(now + FOLLOW_DELAY);
            reader.hide_translation = true;
            reader.more = true;
        }
        s.sync_identity(identity(1));
        assert_eq!(s.demand(true, &stereo()), Mode::Spectrum);
        s.sync_identity(identity(3));
        assert_eq!(s.authorized, Mode::Off);
        assert_eq!(s.demand(true, &stereo()), Mode::Off);
        assert_eq!(s.views.len(), 2);
        for reader in s.views.values_mut() {
            reader.sync_text(37, 20, Some(12), now);
            assert!(reader.resume_at.is_some() && reader.hide_translation && reader.more);
            assert_eq!(reader.anchor, Some(10));
        }
        s.sync_identity(Some((Id(12), Id(4), Some(3), 0)));
        assert!(s.views.is_empty());
    }

    #[test]
    fn unsupported_spectrum_only_samples_when_levels_are_also_visible() {
        let mut s = Surfaces {
            authorized: Mode::Spectrum,
            ..Default::default()
        };
        let mut params = stereo();
        params.sample_rate = Some(8000);
        let reader = s.views.entry(None).or_default();
        reader.spectrum = true;
        reader.visible = true;
        assert_eq!(s.demand(true, &params), Mode::Off);
        s.views.get_mut(&None).unwrap().levels = true;
        assert_eq!(s.demand(true, &params), Mode::Levels);
        params.format = None;
        assert_eq!(s.demand(true, &params), Mode::Off);
    }

    #[test]
    fn only_granted_visible_analysis_runs_once_for_the_window() {
        let mut s = Surfaces::default();
        s.views.insert(
            None,
            Reader {
                visible: true,
                levels: true,
                ..Default::default()
            },
        );
        s.views.insert(
            Some("aux".into()),
            Reader {
                visible: true,
                spectrum: true,
                ..Default::default()
            },
        );
        let mut params = stereo();
        assert_eq!(s.demand(true, &params), Mode::Off);
        s.authorized = Mode::Spectrum;
        assert_eq!(s.demand(true, &params), Mode::Spectrum);
        params.sample_rate = Some(8000);
        assert_eq!(s.demand(true, &params), Mode::Levels);
        params.sample_rate = Some(48000);
        s.views.get_mut(&Some("aux".into())).unwrap().visible = false;
        assert_eq!(s.demand(true, &params), Mode::Levels);
        assert_eq!(s.demand(false, &params), Mode::Off);
        s.authorized = Mode::Off;
        assert_eq!(s.demand(true, &params), Mode::Off);
    }
}
