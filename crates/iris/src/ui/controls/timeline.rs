//! Scrubbable timeline: live stream indicator, buffered segment,
//! chapter tick marks, and hover timestamp/chapter preview bubble.

use std::time::Instant;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div,
    prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;
use iris_core::player::format_time;
use iris_core::store::{AnnotationEdit, TimeMarker};

use super::super::WindowShell;
use super::super::actions::{AddTimeMarker, NextTimeMarker, PrevTimeMarker};
use super::super::kit::ellipsis_text;
use super::super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Height of the timeline's hit area, which straddles the bar's top edge.
const SEAM_HIT: f32 = 14.;
/// How much of that hit area lies above the bar, over the picture (leaving `4px` inside
/// the dock top margin so `28px` control buttons in the `36px` dock are never overlapped).
const SEAM_ABOVE: f32 = 10.;
/// Maximum logical dimensions of the timeline hover video preview thumbnail card.
const PREVIEW_MAX_W: f32 = 160.;
const PREVIEW_MAX_H: f32 = 90.;

/// Computes aspect-fitted `(width, height)` for a hover preview thumbnail inside `(max_w, max_h)`.
fn preview_card_size(frame_w: i32, frame_h: i32, max_w: f32, max_h: f32) -> Option<(f32, f32)> {
    if frame_w <= 0
        || frame_h <= 0
        || !max_w.is_finite()
        || !max_h.is_finite()
        || max_w < 16.
        || max_h < 16.
    {
        return None;
    }
    let fw = frame_w as f32;
    let fh = frame_h as f32;
    let scale = (max_w / fw).min(max_h / fh);
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let w = (fw * scale).round().clamp(16., max_w);
    let h = (fh * scale).round().clamp(16., max_h);
    Some((w, h))
}

/// Resolves track corner radius for integrated hover timelines so `0px`-radius Direction C
/// themes keep crisp `1px` ends while rounded themes use full pill caps.
fn pill_track_radius(t: ThemeTokens) -> Pixels {
    if f32::from(t.radius_sm) > 0. {
        px(99.)
    } else {
        px(1.)
    }
}

/// Resolves `(width, height, radius)` for the integrated hover timeline scrub thumb, matching
/// circular pill knobs on rounded themes and slim Direction C modular handles on `0px` themes.
fn pill_thumb_geometry(t: ThemeTokens, active: bool) -> (f32, f32, Pixels) {
    if f32::from(t.radius_sm) > 0. {
        let sz = if active { 12. } else { 10. };
        (sz, sz, px(99.))
    } else if active {
        (6., 12., px(1.))
    } else {
        (4., 10., px(1.))
    }
}

fn timeline_ratios(
    preview_ratio: Option<f32>,
    time_pos: f64,
    cache_duration: f64,
    duration: f64,
) -> (f32, f32) {
    let valid_dur = duration.is_finite() && duration > 0.;
    let pct = if let Some(r) = preview_ratio.filter(|r| r.is_finite()) {
        r.clamp(0., 1.)
    } else if valid_dur && time_pos.is_finite() {
        (time_pos / duration).clamp(0., 1.) as f32
    } else {
        0.
    };
    let buf_pct =
        if valid_dur && time_pos.is_finite() && cache_duration.is_finite() && cache_duration > 0. {
            ((time_pos + cache_duration) / duration).clamp(0., 1.) as f32
        } else {
            0.
        };
    (pct, buf_pct)
}

fn nearest_time_marker_label<'a>(
    markers: impl Iterator<Item = &'a TimeMarker>,
    hover_t: f64,
    duration: f64,
    width_px: f32,
    locale: iris_core::locale::UiLocale,
) -> Option<String> {
    if !hover_t.is_finite()
        || !duration.is_finite()
        || duration <= 0.
        || !width_px.is_finite()
        || width_px <= 0.
    {
        return None;
    }
    let tol = ((8.0 / width_px as f64) * duration).max(0.5);
    markers
        .filter_map(|m| {
            let pos = m.position_ms as f64 / 1000.;
            if pos > duration {
                return None;
            }
            let dist = (pos - hover_t).abs();
            (dist <= tol).then_some((dist, m))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, m)| {
            let trimmed = m.label.trim();
            if trimmed.is_empty() {
                locale.pick("标记", "Marker").to_string()
            } else {
                trimmed.to_string()
            }
        })
}

fn ab_tick_left_px(ratio: f32, track_w: f32) -> f32 {
    if !ratio.is_finite() || !track_w.is_finite() || track_w <= 3. {
        return 0.;
    }
    (ratio.clamp(0., 1.) * track_w - 1.5).clamp(0., track_w - 3.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BubbleAlign {
    Start,
    Center,
    End,
}

fn timeline_bubble_layout(x: f32, width: f32, max_box: f32) -> Option<(f32, f32, BubbleAlign)> {
    if !x.is_finite() || !width.is_finite() || width <= 0. || !max_box.is_finite() || max_box <= 0.
    {
        return None;
    }
    let box_w = max_box.min((width - 8.).max(0.));
    if box_w <= 0. {
        return None;
    }
    let half = box_w * 0.5;
    let clamped_x = x.clamp(0., width);
    let left = (clamped_x - half).clamp(0., (width - box_w).max(0.));
    let align = if width <= box_w + 1. {
        BubbleAlign::Center
    } else if clamped_x <= half {
        BubbleAlign::Start
    } else if clamped_x >= width - half {
        BubbleAlign::End
    } else {
        BubbleAlign::Center
    };
    Some((left, box_w, align))
}

fn pick_adjacent_marker(
    markers: &[(f64, String)],
    cur_pos: f64,
    next: bool,
) -> Option<(f64, String)> {
    if next {
        markers.iter().find(|(t, _)| *t > cur_pos + 0.5).cloned()
    } else {
        markers.iter().rfind(|(t, _)| *t < cur_pos - 0.8).cloned()
    }
}

impl WindowShell {
    pub(in crate::ui) fn add_time_marker(
        &mut self,
        _: &AddTimeMarker,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let (kind, loaded, is_live, can_share, has_uri, time_pos) = {
            let view = self.playback_view();
            let st = view.state();
            (
                view.kind(),
                st.loaded,
                st.is_live,
                view.may_share_current_identity(),
                view.current_media_uri().is_some(),
                st.time_pos,
            )
        };
        let loc = self.ui_locale();
        if !matches!(kind, Some(Kind::Video | Kind::Audio)) || !loaded || is_live {
            self.show_toast(
                loc.pick(
                    "当前媒体不支持添加时间标记",
                    "Time markers are unavailable for this media",
                ),
                cx,
            );
            return;
        }
        if !can_share || !has_uri {
            self.show_toast(
                loc.pick(
                    "此链接仅用于本次播放，无法保存标记",
                    "This session-only link cannot save markers",
                ),
                cx,
            );
            return;
        }
        let secs = time_pos.max(0.);
        let position_ms = (secs * 1000.).round() as u64;
        let label = format_time(secs);
        let id = self.next_quick_marker_id(position_ms);
        let edit = AnnotationEdit::UpsertMarker {
            marker: TimeMarker {
                id,
                position_ms,
                label: label.clone(),
                color: None,
            },
        };
        let (target, uri, edit, cancel, host_job) = match self.app.begin_host_annotation(Some(edit))
        {
            Ok(Some(args)) => args,
            Ok(None) => return,
            Err(outcome) => {
                self.apply_plugin_outcome(outcome, None, cx);
                return;
            }
        };
        let job = cx
            .background_executor()
            .spawn(async move { host_job.run(&target, &uri, edit.as_ref(), &cancel) });
        cx.spawn(async move |this, cx| {
            let (result, _lease) = job.await;
            let ok = result.is_ok();
            let _ = this.update(cx, |this, cx| {
                let completed = this.app.finish_host_annotation(true, result);
                this.apply_plugin_outcome(completed.outcome, None, cx);
                if ok {
                    let prefix = this.ui_locale().pick("已添加标记", "Marker Added");
                    this.show_osd(format!("{prefix} · {label}"), cx);
                }
                if completed.refresh {
                    this.refresh_annotations(cx);
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn prev_time_marker(
        &mut self,
        _: &PrevTimeMarker,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_time_marker(false, cx);
    }

    pub(in crate::ui) fn next_time_marker(
        &mut self,
        _: &NextTimeMarker,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_time_marker(true, cx);
    }

    fn step_time_marker(&mut self, next: bool, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let (uri, cur_pos) = {
            let view = self.playback_view();
            let st = view.state();
            if !matches!(view.kind(), Some(Kind::Video | Kind::Audio)) || !st.loaded || st.is_live {
                return;
            }
            let uri = view
                .may_share_current_identity()
                .then(|| view.current_media_uri())
                .flatten();
            (uri, st.time_pos)
        };
        let mut markers: Vec<(f64, String)> = uri
            .and_then(|u| self.catalog().store().annotations(&u))
            .into_iter()
            .flat_map(|a| a.markers.values())
            .map(|m| (m.position_ms as f64 / 1000., m.label.clone()))
            .collect();
        let loc = self.ui_locale();
        if markers.is_empty() {
            self.show_osd(
                loc.pick("当前媒体没有时间标记", "No time markers for this media"),
                cx,
            );
            return;
        }
        markers.sort_by(|a, b| a.0.total_cmp(&b.0));
        let Some((target, label)) = pick_adjacent_marker(&markers, cur_pos, next) else {
            self.show_osd(
                if next {
                    loc.pick("已是最后一个时间标记", "Already at last marker")
                } else {
                    loc.pick("已是第一个时间标记", "Already at first marker")
                },
                cx,
            );
            return;
        };
        let out = self.app.playback_mut().seek_absolute(target);
        let ok = out.error.is_none();
        self.apply_playback_action(out, cx);
        if ok {
            let ts = format_time(target);
            let trimmed = label.trim();
            let prefix = loc.pick("标记", "Marker");
            let osd = if trimmed.is_empty() || trimmed == ts {
                format!("{prefix} · {ts}")
            } else {
                format!("{prefix} · {ts} · {trimmed}")
            };
            self.show_osd(osd, cx);
        }
    }
}

pub(super) fn render_timeline(
    model: &Entity<WindowShell>,
    seam_bottom: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    render_timeline_impl(
        model,
        TimelineRenderMode::Seam {
            bottom: seam_bottom,
        },
        t,
        cx,
    )
}

pub(super) fn render_timeline_inline(
    model: &Entity<WindowShell>,
    pill: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    render_timeline_impl(model, TimelineRenderMode::Inline { pill }, t, cx)
}

#[derive(Clone, Copy)]
enum TimelineRenderMode {
    Seam { bottom: bool },
    Inline { pill: bool },
}

fn render_timeline_impl(
    model: &Entity<WindowShell>,
    mode: TimelineRenderMode,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let session = m.playback_view();
    let state = session.state();
    let slot = m.chrome.probes.progress_bounds.clone();
    let is_inline = matches!(mode, TimelineRenderMode::Inline { .. });
    let is_pill = matches!(mode, TimelineRenderMode::Inline { pill: true });
    let seam_bottom = matches!(mode, TimelineRenderMode::Seam { bottom: true });
    let hit_h = if is_inline { 18. } else { SEAM_HIT };
    let live_track_h = if is_pill { 4. } else { 3. };
    let live_track_top = if is_inline {
        ((hit_h - live_track_h) * 0.5).floor()
    } else {
        SEAM_ABOVE
    };
    let track_radius = pill_track_radius(t);

    if state.is_live {
        let mut live_tint = t.accent;
        live_tint.a = 0.45;
        let base = if is_inline {
            div()
                .id("timeline-live")
                .relative()
                .flex_1()
                .min_w(px(64.))
                .h(px(hit_h))
        } else if seam_bottom {
            div()
                .id("timeline-live")
                .absolute()
                .bottom(px(-SEAM_ABOVE))
                .left_0()
                .right_0()
                .h(px(hit_h))
        } else {
            div()
                .id("timeline-live")
                .absolute()
                .top(px(-SEAM_ABOVE))
                .left_0()
                .right_0()
                .h(px(hit_h))
        };
        return base
            .child(
                canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(live_track_top))
                    .left_0()
                    .right_0()
                    .h(px(live_track_h))
                    .when(is_pill, |d| d.rounded(track_radius))
                    .bg(t.timeline_track),
            )
            .child(
                div()
                    .absolute()
                    .top(px(live_track_top))
                    .left_0()
                    .right_0()
                    .h(px(live_track_h))
                    .when(is_pill, |d| d.rounded(track_radius))
                    .bg(live_tint),
            )
            .child(
                div()
                    .absolute()
                    .top(px(live_track_top))
                    .right_0()
                    .w(px(8.))
                    .h(px(live_track_h))
                    .when(is_pill, |d| d.rounded(track_radius))
                    .bg(t.accent),
            )
            .into_any_element();
    }

    let duration = state.duration;
    let valid_dur = duration.is_finite() && duration > 0.;
    let (pct, buf_pct) = timeline_ratios(
        m.chrome.scrub.seek_preview_ratio,
        state.time_pos,
        state.cache_duration,
        duration,
    );
    let active = valid_dur && (m.chrome.scrub.timeline_hover || m.chrome.scrub.seeking);
    let track = if is_pill {
        if active { 6. } else { 4. }
    } else if active {
        5.
    } else {
        3.
    };
    let track_top = if is_inline {
        ((hit_h - track) * 0.5).floor()
    } else if active {
        SEAM_ABOVE - 1.
    } else {
        SEAM_ABOVE
    };

    let track_w = m
        .chrome
        .probes
        .progress_bounds
        .get()
        .map(|b| f32::from(b.size.width))
        .filter(|w| w.is_finite() && *w > 3.);

    let ab_range_fill: Option<AnyElement> = match (state.ab_start, state.ab_end) {
        (Some(a), Some(b)) if valid_dur && a.is_finite() && b.is_finite() && a >= 0. && b >= 0. => {
            let lo = (a.min(b) / duration).clamp(0., 1.) as f32;
            let hi = (a.max(b) / duration).clamp(0., 1.) as f32;
            (hi > lo).then(|| {
                let mut fill = t.timeline_ab;
                fill.a = 0.28;
                div()
                    .absolute()
                    .top(px(track_top))
                    .left(relative(lo))
                    .w(relative(hi - lo))
                    .h(px(track))
                    .when(is_pill, |d| d.rounded(track_radius))
                    .bg(fill)
                    .into_any_element()
            })
        }
        _ => None,
    };

    let ab_marks: Vec<AnyElement> = [state.ab_start, state.ab_end]
        .into_iter()
        .flatten()
        .filter(|time| valid_dur && time.is_finite() && *time >= 0. && *time <= duration)
        .map(|time| {
            let ratio = (time / duration).clamp(0., 1.) as f32;
            let tick = div()
                .absolute()
                .top(px(track_top - 3.))
                .w(px(3.))
                .h(px(track + 6.))
                .bg(t.timeline_ab);
            match track_w {
                Some(w) => tick.left(px(ab_tick_left_px(ratio, w))).into_any_element(),
                None => {
                    let shift = if ratio <= 0.001 {
                        0.
                    } else if ratio >= 0.999 {
                        -3.
                    } else {
                        -1.5
                    };
                    tick.left(relative(ratio)).ml(px(shift)).into_any_element()
                }
            }
        })
        .collect();
    let chapter_marks: Vec<AnyElement> = if valid_dur {
        state
            .chapters
            .iter()
            .filter(|c| c.time.is_finite() && c.time > 0.5 && c.time < duration - 0.5)
            .map(|c| {
                let ratio = (c.time / duration).clamp(0., 1.) as f32;
                div()
                    .absolute()
                    .top(px(track_top - 1.))
                    .left(relative(ratio))
                    .w(px(1.))
                    .h(px(track + 2.))
                    .bg(t.window_bg)
                    .into_any_element()
            })
            .collect()
    } else {
        Vec::new()
    };

    let annotations = session
        .current_media_uri()
        .filter(|_| session.may_share_current_identity() && valid_dur)
        .and_then(|uri| m.catalog().store().annotations(&uri));
    let annotation_marks: Vec<AnyElement> = annotations
        .into_iter()
        .flat_map(|a| a.markers.values())
        .filter(|marker| marker.position_ms as f64 / 1000. <= duration)
        .map(|marker| {
            div()
                .absolute()
                .top(px(track_top - 2.))
                .left(relative(
                    (marker.position_ms as f64 / 1000. / duration) as f32,
                ))
                .w(px(2.))
                .h(px(track + 4.))
                .bg(t.timeline_marker)
                .into_any_element()
        })
        .collect();
    let hover_cursor_x = active
        .then(|| {
            let b = m.chrome.probes.progress_bounds.get()?;
            let p = m.chrome.mouse_pos?;
            let width = f32::from(b.size.width);
            if !width.is_finite() || width <= 2. {
                return None;
            }
            Some(f32::from(p.x - b.origin.x).clamp(0., width))
        })
        .flatten();
    let label = active
        .then(|| {
            let b = m.chrome.probes.progress_bounds.get()?;
            let p = m.chrome.mouse_pos?;
            let width = f32::from(b.size.width);
            if !width.is_finite() || width <= 0. || !valid_dur {
                return None;
            }
            let x = f32::from(p.x - b.origin.x).clamp(0., width);
            let hover_t = x as f64 / width as f64 * duration;
            let loc = m.ui_locale();
            let chapter_title = session
                .chapter_index_at(hover_t)
                .map(|(ix, c)| super::super::strings::chrome::chapter_title(loc, ix, &c.title));
            let marker_label = annotations.and_then(|a| {
                nearest_time_marker_label(a.markers.values(), hover_t, duration, width, loc)
            });
            let preview_image = (session.kind() == Some(Kind::Video) && !state.is_live)
                .then(|| session.current())
                .flatten()
                .and_then(|path| {
                    let bucket = iris_core::player::quantize_preview_secs(hover_t, duration);
                    m.cached_timeline_preview(path, bucket)
                });
            let preview_card = preview_image.and_then(|image| {
                let sz = image.size(0);
                let avail_w = PREVIEW_MAX_W.min((width - 12.).max(0.));
                let (card_w, card_h) = preview_card_size(
                    i32::from(sz.width),
                    i32::from(sz.height),
                    avail_w,
                    PREVIEW_MAX_H,
                )?;
                Some((image, card_w, card_h))
            });
            let base_max_box: f32 = match (marker_label.is_some(), chapter_title.is_some()) {
                (true, true) => 280.,
                (true, false) | (false, true) => 220.,
                (false, false) => (72. * t.ui_scale).ceil().max(64.),
            };
            let max_box = base_max_box.max(preview_card.as_ref().map_or(0., |(_, w, _)| w + 4.));
            let (left, box_w, align) = timeline_bubble_layout(x, width, max_box)?;
            let fonts = ThemeFonts::of(cx);
            let bubble_wrap = div().absolute().left(px(left)).w(px(box_w)).flex();
            let bubble_wrap = match align {
                BubbleAlign::Start => bubble_wrap.justify_start(),
                BubbleAlign::Center => bubble_wrap.justify_center(),
                BubbleAlign::End => bubble_wrap.justify_end(),
            };
            let has_both_labels = marker_label.is_some() && chapter_title.is_some();
            let marker_max_w = if has_both_labels {
                (box_w * 0.42).max(48.)
            } else {
                (box_w - 64.).max(48.)
            };
            let pill = div()
                .min_h(t.control_h_sm)
                .max_w(px(box_w))
                .px(px(6.))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(t.radius_md)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .font_family(fonts.mono)
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .child(format_time(hover_t)),
                )
                .when_some(marker_label, |d, lbl| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .min_w(px(0.))
                            .max_w(px(marker_max_w))
                            .overflow_hidden()
                            .child(
                                div()
                                    .size(px(5.))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(t.timeline_marker),
                            )
                            .child(
                                ellipsis_text(lbl)
                                    .font_family(fonts.ui.clone())
                                    .text_size(t.text_xs)
                                    .text_color(t.timeline_marker),
                            ),
                    )
                })
                .when_some(chapter_title, |d, ch| {
                    d.child(
                        ellipsis_text(ch)
                            .font_family(fonts.ui)
                            .text_size(t.text_xs)
                            .text_color(t.text_dim),
                    )
                });
            let content = if let Some((image, card_w, card_h)) = preview_card {
                #[cfg(any(debug_assertions, feature = "devtools"))]
                let sample = m
                    .video_preview
                    .debug_hover_bucket(image.id)
                    .map(|sec| (image.id, sec));
                let thumb_box = div()
                    .w(px(card_w.min(box_w)))
                    .h(px(card_h))
                    .rounded(t.radius_md)
                    .overflow_hidden()
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line_strong)
                    .child(
                        gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    );
                #[cfg(any(debug_assertions, feature = "devtools"))]
                let thumb_box = {
                    let painted = m.chrome.probes.preview_painted.clone();
                    thumb_box.relative().child(
                        canvas(|_, _, _| (), move |_, _, _, _| painted.set(sample))
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                };
                let col = div().max_w(px(box_w)).flex().flex_col().gap(px(4.));
                let col = match align {
                    BubbleAlign::Start => col.items_start(),
                    BubbleAlign::Center => col.items_center(),
                    BubbleAlign::End => col.items_end(),
                };
                if seam_bottom {
                    col.child(pill).child(thumb_box).into_any_element()
                } else {
                    col.child(thumb_box).child(pill).into_any_element()
                }
            } else {
                pill.into_any_element()
            };
            let bubble = bubble_wrap.child(content);
            Some(if seam_bottom {
                bubble.top(px(hit_h + 4.))
            } else {
                bubble.bottom(px(hit_h + 4.))
            })
        })
        .flatten();

    let plugin_ranges = super::super::plugin_runtime::timeline::plugin_timeline_ranges(
        model,
        duration,
        track_top,
        track_top + track,
        hit_h,
        t,
        cx,
    );

    let root = if is_inline {
        div()
            .id("timeline")
            .relative()
            .flex_1()
            .min_w(px(64.))
            .h(px(hit_h))
    } else if seam_bottom {
        div()
            .id("timeline")
            .absolute()
            .bottom(px(-SEAM_ABOVE))
            .left_0()
            .right_0()
            .h(px(hit_h))
    } else {
        div()
            .id("timeline")
            .absolute()
            .top(px(-SEAM_ABOVE))
            .left_0()
            .right_0()
            .h(px(hit_h))
    };

    root.when(valid_dur, |d| d.cursor_pointer())
        .on_hover(model_listener(model, |this, hovered: &bool, _, cx| {
            let dur = this.playback_view().state().duration;
            let next = *hovered && dur.is_finite() && dur > 0.;
            if this.chrome.scrub.timeline_hover != next {
                this.chrome.scrub.timeline_hover = next;
                if next && let Some(pos) = this.chrome.mouse_pos {
                    this.request_timeline_preview_at(pos.x, cx);
                }
                this.notify_ui(cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, ev: &MouseDownEvent, _, cx| {
                let duration = this.playback_view().state().duration;
                if !duration.is_finite() || duration <= 0. {
                    return;
                }
                this.chrome.scrub.seek_preview_timeout = None;
                this.chrome.scrub.queued_click = None;
                this.chrome.scrub.seeking = true;
                this.chrome.scrub.seek_dragged = false;
                this.chrome.scrub.last_seek_drag = Instant::now();
                this.reveal_dock(cx);
                let ratio = this.update_seek_preview(ev.position.x);
                this.request_timeline_preview_at(ev.position.x, cx);
                // Video commits exactly on release. Starting an accurate
                // decode on press would race the first keyframe drag move.
                if this.playback_view().kind() != Some(Kind::Video)
                    && let Some(ratio) = ratio
                {
                    this.seek_to_ratio(ratio, true);
                }
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .child(
            div()
                .absolute()
                .top(px(track_top))
                .left_0()
                .right_0()
                .h(px(track))
                .when(is_pill, |d| d.rounded(track_radius))
                .bg(t.timeline_track),
        )
        .when(buf_pct > 0., |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(track_top))
                    .left_0()
                    .w(relative(buf_pct))
                    .h(px(track))
                    .when(is_pill, |d| d.rounded(track_radius))
                    .bg(t.timeline_buffer),
            )
        })
        .child(
            div()
                .absolute()
                .top(px(track_top))
                .left_0()
                .w(relative(pct))
                .h(px(track))
                .when(is_pill, |d| d.rounded(track_radius))
                .bg(t.timeline_fill),
        )
        .children(chapter_marks)
        .children(plugin_ranges)
        .children(annotation_marks)
        .children(ab_range_fill)
        .children(ab_marks)
        .when_some(hover_cursor_x, |d, hx| {
            d.child(
                div()
                    .absolute()
                    .top(px(track_top - 2.))
                    .left(px((hx - 1.).max(0.)))
                    .w(px(2.))
                    .h(px(track + 4.))
                    .bg(t.text_muted),
            )
        })
        .when(valid_dur, |d| {
            d.child(if is_pill {
                let (thumb_w, thumb_h, thumb_r) = pill_thumb_geometry(t, active);
                div()
                    .absolute()
                    .top(px(track_top + track * 0.5 - thumb_h * 0.5))
                    .left(relative(pct))
                    .ml(px(-thumb_w * 0.5))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded(thumb_r)
                    .bg(t.timeline_fill)
            } else {
                div()
                    .absolute()
                    .top(px(track_top - 3.))
                    .left(relative(pct))
                    .ml(px(-1.))
                    .w(px(2.))
                    .h(px(track + 6.))
                    .bg(t.timeline_fill)
            })
        })
        .children(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::px;
    use iris_api::UiThemeSpec;
    use iris_core::store::TimeMarker;

    use super::{
        BubbleAlign, ab_tick_left_px, nearest_time_marker_label, pick_adjacent_marker,
        pill_thumb_geometry, pill_track_radius, preview_card_size, timeline_bubble_layout,
        timeline_ratios,
    };
    use crate::theme::ThemeTokens;

    #[test]
    fn pill_timeline_rounding_respects_sharp_direction_c_and_rounded_plugin_themes() {
        let sharp = ThemeTokens::resolve("graphite", None);
        assert_eq!(pill_track_radius(sharp), px(1.));
        assert_eq!(pill_thumb_geometry(sharp, false), (4., 10., px(1.)));
        assert_eq!(pill_thumb_geometry(sharp, true), (6., 12., px(1.)));

        let rounded_spec = UiThemeSpec {
            corner_radius: Some(12.),
            ..Default::default()
        };
        let rounded = ThemeTokens::resolve("graphite", Some(&rounded_spec));
        assert_eq!(pill_track_radius(rounded), px(99.));
        assert_eq!(pill_thumb_geometry(rounded, false), (10., 10., px(99.)));
        assert_eq!(pill_thumb_geometry(rounded, true), (12., 12., px(99.)));
    }

    #[test]
    fn ab_ticks_and_bubble_layout_stay_centered_and_clamped_within_track_bounds() {
        assert_eq!(ab_tick_left_px(0.0, 400.), 0.0);
        assert_eq!(ab_tick_left_px(0.5, 400.), 198.5);
        assert_eq!(ab_tick_left_px(1.0, 400.), 397.0);
        assert_eq!(ab_tick_left_px(f32::NAN, 400.), 0.0);
        assert_eq!(ab_tick_left_px(0.5, 2.0), 0.0);

        // Narrow 64px timeline clamps box_w to width - 8 = 56px without overflowing.
        let (left, box_w, align) = timeline_bubble_layout(32., 64., 72.).unwrap();
        assert_eq!(box_w, 56.);
        assert_eq!(left, 4.);
        assert_eq!(align, BubbleAlign::Center);

        // Wide timeline aligns near left/right edges so short timestamps aren't pushed inward.
        let (l_edge, bw_edge, a_edge) = timeline_bubble_layout(4., 800., 72.).unwrap();
        assert_eq!((l_edge, bw_edge, a_edge), (0., 72., BubbleAlign::Start));
        let (r_edge, bw_r, a_r) = timeline_bubble_layout(796., 800., 72.).unwrap();
        assert_eq!((r_edge, bw_r, a_r), (728., 72., BubbleAlign::End));
        let (mid, bw_m, a_m) = timeline_bubble_layout(400., 800., 72.).unwrap();
        assert_eq!((mid, bw_m, a_m), (364., 72., BubbleAlign::Center));
        assert!(timeline_bubble_layout(10., 4., 72.).is_none());
    }

    #[test]
    fn timeline_ratios_guard_non_finite_inputs_before_clamping() {
        assert_eq!(timeline_ratios(Some(f32::NAN), 10., 5., 100.), (0.1, 0.15));
        assert_eq!(timeline_ratios(None, f64::NAN, 5., 100.), (0., 0.));
        assert_eq!(timeline_ratios(None, 10., f64::INFINITY, 100.), (0.1, 0.));
        assert_eq!(timeline_ratios(None, 10., 5., f64::INFINITY), (0., 0.));
        assert_eq!(timeline_ratios(None, 10., 5., f64::NAN), (0., 0.));
        assert_eq!(timeline_ratios(Some(1.5), 10., 5., 100.), (1., 0.15));
    }

    #[test]
    fn nearest_time_marker_and_adjacent_stepping_handle_tolerances() {
        let markers = [
            TimeMarker {
                id: "m1".into(),
                position_ms: 10_000,
                label: "开场重点".into(),
                color: None,
            },
            TimeMarker {
                id: "m2".into(),
                position_ms: 45_000,
                label: "  ".into(),
                color: None,
            },
        ];
        use iris_core::locale::UiLocale;
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 10.4, 100., 800., UiLocale::ZhHans)
                .as_deref(),
            Some("开场重点")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 45.2, 100., 800., UiLocale::ZhHans)
                .as_deref(),
            Some("标记")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 45.2, 100., 800., UiLocale::En).as_deref(),
            Some("Marker")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 25.0, 100., 800., UiLocale::ZhHans),
            None
        );

        let sorted = [(10.0, "A".into()), (30.0, "B".into()), (60.0, "C".into())];
        assert_eq!(
            pick_adjacent_marker(&sorted, 5.0, true),
            Some((10.0, "A".into()))
        );
        assert_eq!(
            pick_adjacent_marker(&sorted, 10.2, true),
            Some((30.0, "B".into()))
        );
        assert_eq!(pick_adjacent_marker(&sorted, 60.0, true), None);
        assert_eq!(
            pick_adjacent_marker(&sorted, 30.2, false),
            Some((10.0, "A".into()))
        );
        assert_eq!(pick_adjacent_marker(&sorted, 10.2, false), None);
    }

    #[test]
    fn preview_card_size_fits_aspect_ratio_and_clamps_narrow_windows() {
        assert_eq!(preview_card_size(240, 135, 160., 90.), Some((160., 90.)));
        assert_eq!(preview_card_size(240, 120, 160., 90.), Some((160., 80.)));
        assert_eq!(preview_card_size(240, 426, 160., 90.), Some((51., 90.)));
        assert_eq!(preview_card_size(240, 135, 112., 90.), Some((112., 63.)));
        assert_eq!(preview_card_size(0, 135, 160., 90.), None);
        assert_eq!(preview_card_size(240, -1, 160., 90.), None);
        assert_eq!(preview_card_size(240, 135, 10., 90.), None);
        assert_eq!(preview_card_size(240, 135, f32::NAN, 90.), None);
    }
}
