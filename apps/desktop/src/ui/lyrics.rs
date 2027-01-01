//! Audio uses the presented album-art frame and whitelisted tags. Never
//! construct an image source or open a file based on metadata or a lyric.
use super::{
    Desktop,
    controls::command_button,
    kit::{self, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, tokens::with_alpha},
};
use gpui::{
    Context, Div, FocusHandle, FontWeight, MouseButton, Role, ScrollHandle, SharedString, Window,
    div, linear_color_stop, linear_gradient, prelude::*, px, relative, rgba,
};
use iris_app::{Action, LoadId, SubtitleSlot};
use iris_media::Update;
use std::{borrow::Cow, time::Duration};

const LINE_IDS: [&str; 5] = [
    "music-line-0",
    "music-line-1",
    "music-line-2",
    "music-line-3",
    "music-line-4",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CueCursor {
    index: usize,
    last_clock: Option<Duration>,
}

impl CueCursor {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn find_active_row<R>(
        &mut self,
        rows: &[R],
        clock: Duration,
        time_of: impl Fn(&R) -> Duration,
        is_active: impl Fn(&R) -> bool,
    ) -> Option<usize> {
        let len = rows.len();
        if len == 0 {
            return None;
        }
        let forward = self.last_clock.is_some_and(|prev| clock >= prev);
        self.last_clock = Some(clock);
        if forward && self.index < len {
            if is_active(&rows[self.index]) {
                return Some(self.index);
            }
            if self.index + 1 < len && is_active(&rows[self.index + 1]) {
                self.index += 1;
                return Some(self.index);
            }
            if time_of(&rows[self.index]) <= clock
                && (self.index + 1 == len || clock < time_of(&rows[self.index + 1]))
            {
                return None;
            }
        }
        let split = rows.partition_point(|r| time_of(r) <= clock);
        if split == 0 {
            self.index = 0;
            return is_active(&rows[0]).then_some(0);
        }
        let last_t = time_of(&rows[split - 1]);
        let lo = if split >= 2 && time_of(&rows[split - 2]) == last_t {
            rows[..split].partition_point(|r| time_of(r) < last_t)
        } else {
            split - 1
        };
        let hit = (lo.saturating_sub(1)..(split + 1).min(len)).find(|&i| is_active(&rows[i]));
        self.index = hit.unwrap_or(split - 1);
        hit
    }
}

fn visible_window<R>(
    rows: &[R],
    active: Option<usize>,
    clock: Duration,
    time_of: impl Fn(&R) -> Duration,
) -> &[R] {
    if rows.len() <= LINE_IDS.len() {
        return rows;
    }
    let center = active.unwrap_or_else(|| rows.partition_point(|r| time_of(r) < clock));
    let first = center
        .saturating_sub(LINE_IDS.len() / 2)
        .min(rows.len() - LINE_IDS.len());
    &rows[first..first + LINE_IDS.len()]
}

fn lyric_row_label<'a>(primary: Option<&'a str>, secondary: Option<&'a str>) -> Cow<'a, str> {
    match (primary, secondary) {
        (Some(p), Some(s)) => Cow::Owned(format!("{p} · {s}")),
        (Some(p), None) => Cow::Borrowed(p),
        (None, Some(s)) => Cow::Borrowed(s),
        (None, None) => Cow::Borrowed(""),
    }
}

/// Commands retained by accessibility clients can run after a track change.
/// Delayed lyrics have different seek targets even with the same selection.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    owner: LoadId,
    selected: [Option<u32>; 2],
    delay_ms: i32,
}

impl Source {
    #[cfg(test)]
    fn permits(
        self,
        current: Option<Self>,
        target: Duration,
        duration: Option<Duration>,
        mut rows: impl Iterator<Item = Duration>,
    ) -> bool {
        current == Some(self)
            && duration.is_some_and(|total| target < total)
            && rows.any(|time| time == target)
    }

    fn permits_slice<R>(
        self,
        current: Option<Self>,
        target: Duration,
        duration: Option<Duration>,
        rows: &[R],
        seek_of: impl Fn(&R) -> Duration,
    ) -> bool {
        if current != Some(self) || !duration.is_some_and(|total| target < total) || rows.is_empty()
        {
            return false;
        }
        if rows.len() <= 16 {
            return rows.iter().any(|r| seek_of(r) == target);
        }
        let split = rows.partition_point(|r| seek_of(r) < target);
        let lo = split.saturating_sub(2);
        let hi = (split + 3).min(rows.len());
        rows[lo..hi].iter().any(|r| seek_of(r) == target)
    }
}

pub(super) struct Lyrics {
    source: Option<Source>,
    current: Option<Duration>,
    active_index: Option<usize>,
    cursor: CueCursor,
    lines: [FocusHandle; 5],
    load: FocusHandle,
    scroll: ScrollHandle,
}

impl Lyrics {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            source: None,
            current: None,
            active_index: None,
            cursor: CueCursor::default(),
            lines: std::array::from_fn(|_| cx.focus_handle().tab_index(14).tab_stop(true)),
            load: cx.focus_handle().tab_index(15).tab_stop(true),
            scroll: ScrollHandle::new(),
        }
    }
}

impl Desktop {
    pub(super) fn observe_lyrics(&mut self, update: &Update) {
        let Some(song) = &update.subtitles.song else {
            (
                self.lyrics.source,
                self.lyrics.current,
                self.lyrics.active_index,
            ) = (None, None, None);
            return self.lyrics.cursor.reset();
        };
        let source = Source {
            owner: update.id,
            selected: update.subtitles.selected,
            delay_ms: update.subtitles.delay_ms,
        };
        if self.lyrics.source != Some(source) {
            self.lyrics.scroll = ScrollHandle::new();
            (
                self.lyrics.source,
                self.lyrics.current,
                self.lyrics.active_index,
            ) = (Some(source), None, None);
            self.lyrics.cursor.reset();
        }
        let active = self.lyrics.cursor.find_active_row(
            &song.rows,
            update.state.position,
            |row| row.time,
            |row| row.active,
        );
        self.lyrics.active_index = active;
        let at = active.map(|i| song.rows[i].time);
        if at != self.lyrics.current {
            self.lyrics.current = at;
            if let Some(index) = active {
                self.lyrics
                    .scroll
                    .scroll_to_item(index.min(LINE_IDS.len() - 1));
            }
        }
    }

    pub(in crate::ui) fn music_mode_active(&self) -> bool {
        self.show_lyrics()
    }

    /// Recommended compact window size `[width, height]` when `music_mode_fit` is enabled.
    /// Falls back to a square 1:1 cover ratio when album-art dimensions are unavailable.
    pub(in crate::ui) fn music_mode_target_size(
        &self,
        cover_size: Option<[u32; 2]>,
        t: kit::ThemeTokens,
    ) -> [f32; 2] {
        let ratio = cover_size
            .filter(|[w, h]| *w > 0 && *h > 0)
            .map_or(1., |[w, h]| (w as f32 / h as f32).clamp(0.6, 1.8));
        let chrome_h = f32::from(t.titlebar_h) + f32::from(t.dock_h) + 28.;
        let cover_h = (320. * t.ui_scale.max(1.)).round();
        let cover_w = (cover_h * ratio).round().clamp(300., 560.);
        let has_lyrics =
            self.subtitles.snapshot.song.as_ref().is_some_and(|song| {
                !song.rows.is_empty() || song.plain.iter().any(Option::is_some)
            });
        let extra_w = if has_lyrics {
            260. * t.ui_scale.max(1.)
        } else {
            0.
        };
        [
            (cover_w + extra_w + 48.).round(),
            (cover_h + chrome_h + 96.).round(),
        ]
    }

    pub(super) fn show_lyrics(&self) -> bool {
        self.lyrics
            .source
            .is_some_and(|s| self.subtitle_owner() == Some(s.owner))
            && self.subtitles.snapshot.song.is_some()
            && !self.player.state().can_step_frames
            && self.video.layout().is_none()
    }

    fn play_lyric(&mut self, source: Source, at: Duration, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || !self.show_lyrics() || !self.subtitles.visible {
            return;
        }
        if let Some(song) = &self.subtitles.snapshot.song
            && source.permits_slice(
                self.lyrics.source,
                at,
                self.player.state().duration,
                &song.rows,
                |row| row.seek,
            )
        {
            self.perform(Action::Seek(at), cx);
        }
    }

    pub(super) fn lyrics_stage(&self, stage: Div, window: &Window, cx: &Context<Self>) -> Div {
        let Some(song) = &self.subtitles.snapshot.song else {
            return stage;
        };
        let Some(source) = self.lyrics.source else {
            return stage;
        };
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let size = window.viewport_size();
        let layout = CardLayout::new(f32::from(size.width), f32::from(size.height), t.ui_scale);
        let s = layout.scale;
        let non_empty = |opt: &Option<std::sync::Arc<str>>| {
            opt.as_ref()
                .filter(|v| !v.trim().is_empty())
                .map(|v| SharedString::from(v.clone()))
        };
        let title = song
            .title
            .as_ref()
            .map(|v| SharedString::from(v.clone()))
            .unwrap_or_else(|| SharedString::from(self.title.clone()));
        let square = kit::hstack(0.)
            .relative()
            .flex_none()
            .justify_center()
            .size(px(layout.cover))
            .rounded(t.r_lg)
            .overflow_hidden()
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow(t.popover_shadow());
        let cover = if song.cover {
            div()
                .id("music-cover")
                .accessibility_id("music-cover")
                .role(Role::Image)
                .aria_label(a.label("内嵌专辑封面", "Embedded album cover"))
                .flex_none()
                .child(self.video.compose_cover(square, t.r_lg))
        } else {
            let icon_px = px((layout.cover * 0.32).round().max(18.));
            div()
                .id("music-no-cover")
                .role(Role::Group)
                .aria_label(a.label("无专辑封面", "No album cover"))
                .flex_none()
                .child(square.child(kit::icons::render_px(Glyph::Music, icon_px, t.text_faint)))
        };
        let meta_line = |text: SharedString, sz: f32, lh: f32, ink: gpui::Rgba, bold: bool| {
            kit::ellipsis_text(text)
                .w_full()
                .when(bold, |d| d.font_weight(FontWeight::MEDIUM))
                .text_size(px((sz * s).round()))
                .line_height(relative(lh))
                .text_color(ink)
        };
        let (t_sz, ar_sz, al_sz) = if layout.compact {
            (16., 13., 12.)
        } else {
            (18., 14., 13.)
        };
        let metadata = kit::vstack((2. * s).round())
            .min_w_0()
            .when(layout.compact, |v| v.flex_1())
            .when(!layout.compact, |v| v.w(px(layout.cover)))
            .child(meta_line(title, t_sz, 1.38, t.text, true))
            .when_some(non_empty(&song.artist), |v, ar| {
                v.child(meta_line(ar, ar_sz, 1.4, t.text_muted, false))
            })
            .when_some(non_empty(&song.album), |v, al| {
                v.child(meta_line(al, al_sz, 1.4, t.text_dim, false))
            });
        let heading = kit::hstack(((if layout.compact { 12. } else { 14. }) * s).round())
            .flex_none()
            .when(layout.compact, |v| v.w_full())
            .when(!layout.compact, |v| v.flex_col())
            .child(cover)
            .child(metadata);
        let lyric_scale = (s * self.subtitles.lyric_scale()).clamp(0.75, 2.2);
        let gap = (2. + self.subtitles.lyric_gap() * 28.).round();
        let has_lyrics = self.subtitles.visible
            && (!song.rows.is_empty() || song.plain.iter().any(Option::is_some));
        let fade_h = px((24. * t.ui_scale).round());
        let load = kit::style_button(
            command_button(
                "music-load",
                a.label("选择本地歌词文件", "Choose local lyrics file"),
                &self.lyrics.load,
                cx,
                move |view, window, cx| {
                    if view.lyrics.source == Some(source) && view.show_lyrics() {
                        view.choose_subtitle(source.owner, SubtitleSlot::Primary, window, cx);
                    }
                },
            ),
            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
            t,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(kit::icons::render(
            Glyph::Subtitles,
            IconSize::Sm,
            t.text_dim,
            t,
        ))
        .child(a.label("加载歌词", "Load lyrics"));
        let words = kit::vstack((4. * lyric_scale).round())
            .id("music-lyrics")
            .accessibility_id("music-lyrics")
            .role(Role::Group)
            .aria_label(a.label("歌词", "Lyrics"))
            .size_full()
            .when(has_lyrics, |v| v.py(fade_h))
            .overflow_y_scroll()
            .track_scroll(&self.lyrics.scroll);
        let (words, footer_load) = if !self.subtitles.visible || !has_lyrics {
            let caption = if !self.subtitles.visible {
                a.label("歌词已隐藏", "Lyrics hidden")
            } else {
                empty_lyrics_label(
                    a,
                    self.subtitles.snapshot.tracks.is_empty(),
                    source.delay_ms < 0 && source.selected.iter().any(Option::is_some),
                )
            };
            let empty = kit::vstack(f32::from(t.sp_2))
                .flex_1()
                .min_h(px(64.))
                .items_center()
                .justify_center()
                .px(t.sp_3)
                .child(kit::icons::render(
                    Glyph::Subtitles,
                    IconSize::Lg,
                    t.text_faint,
                    t,
                ))
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text_dim)
                        .text_center()
                        .child(caption),
                )
                .child(div().pt(t.sp_1).child(load));
            (words.child(empty), None)
        } else {
            let state = self.player.state();
            let shown = visible_window(&song.rows, self.lyrics.active_index, state.position, |r| {
                r.time
            });
            let rows = shown
                .iter()
                .zip(&self.lyrics.lines)
                .zip(LINE_IDS)
                .enumerate()
                .map(|(i, ((row, focus), id))| {
                    let (at, active) = (row.seek, row.active);
                    let label = lyric_row_label(row.primary.as_deref(), row.secondary.as_deref());
                    let line = if state.duration.is_some_and(|total| at < total) {
                        command_button(
                            id,
                            seek_lyric_label(a, at, &label),
                            focus,
                            cx,
                            move |v, _, cx| v.play_lyric(source, at, cx),
                        )
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .hover(move |d| {
                            d.bg(t.hover)
                                .text_color(if active { t.text } else { t.text_muted })
                        })
                        .active(move |d| d.bg(t.selected))
                        .focus_visible(move |d| d.border_color(t.accent).bg(t.hover))
                    } else {
                        div()
                            .id(("music-static-line", i))
                            .accessibility_id(id)
                            .role(Role::Group)
                            .aria_label(label.into_owned())
                    };
                    let text_line = |tx: &std::sync::Arc<str>, sz: f32, lh: f32, ink, bold| {
                        div()
                            .text_size(px((sz * lyric_scale).round()))
                            .line_height(relative(lh))
                            .text_color(ink)
                            .when(bold, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(SharedString::from(tx.clone()))
                    };
                    line.relative()
                        .flex()
                        .flex_none()
                        .flex_col()
                        .w_full()
                        .gap(px(gap))
                        .rounded(t.r_sm)
                        .border_1()
                        .border_color(if active { t.line } else { rgba(0) })
                        .pl(px(14.))
                        .pr(px(10.))
                        .py(px(((if active { 8. } else { 6. }) * lyric_scale).round()))
                        .text_color(if active { t.text } else { t.text_dim })
                        .when(active, |v| {
                            v.bg(t.surface).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(4.))
                                    .bottom(px(4.))
                                    .w(px(2.))
                                    .bg(t.accent),
                            )
                        })
                        .when_some(row.primary.as_ref(), |v, tx| {
                            let (sz, ink) = if active {
                                (19., t.text)
                            } else {
                                (15., t.text_dim)
                            };
                            v.child(text_line(tx, sz, 1.48, ink, active))
                        })
                        .when_some(row.secondary.as_ref(), |v, tx| {
                            let (sz, ink) = if active {
                                (14., t.text_muted)
                            } else {
                                (13., t.text_faint)
                            };
                            v.child(text_line(tx, sz, 1.45, ink, false))
                        })
                });
            let plain = song.plain.iter().enumerate().filter_map(|(i, item)| {
                let text = SharedString::from(item.as_ref()?.clone());
                let (sz, ink) = if i == 0 {
                    (16., t.text)
                } else {
                    (14., t.text_muted)
                };
                Some(
                    div()
                        .w_full()
                        .flex_none()
                        .px(px(12.))
                        .py(px((4. * lyric_scale).round()))
                        .text_size(px((sz * lyric_scale).round()))
                        .line_height(relative(1.5))
                        .text_color(ink)
                        .child(text),
                )
            });
            (words.children(rows).children(plain), Some(load))
        };
        let fade = |angle: f32| {
            let grad = linear_gradient(
                angle,
                linear_color_stop(t.bg, 0.),
                linear_color_stop(with_alpha(t.bg, 0.), 1.),
            );
            div().absolute().left_0().right_0().h(fade_h).bg(grad)
        };
        let lyrics_panel = div()
            .id("music-lyrics-panel")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(words)
            .when(has_lyrics, |d| {
                d.child(fade(180.).top_0()).child(fade(0.).bottom_0())
            });
        let body = kit::vstack(f32::from(t.sp_2))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(layout.compact, |v| v.w_full())
            .when(!layout.compact, |v| v.h_full())
            .child(lyrics_panel)
            .when_some(footer_load, |v, load| {
                v.child(kit::hstack(0.).flex_none().pt(t.sp_1).child(load))
            });
        let pad_x = px((if layout.compact { 16. } else { 32. * s }).round());
        let top_pad = px(if self.message.is_some() {
            52.
        } else if layout.compact {
            14.
        } else {
            (24. * s).round()
        });
        stage.child(self.subtitle_surface()).child(
            div()
                .id("music-card")
                .accessibility_id("music-card")
                .role(Role::Group)
                .aria_label(a.label("音频信息与歌词", "Audio info and lyrics"))
                .flex()
                .items_center()
                .min_h_0()
                .w_full()
                .max_w(px((920. * s).round()))
                .h_full()
                .px(pad_x)
                .pt(top_pad)
                .pb(px((if layout.compact { 14. } else { 24. * s }).round()))
                .gap(px((if layout.compact { 14. } else { 36. * s }).round()))
                .bg(t.bg)
                .text_color(t.text)
                .when(layout.compact, |v| v.flex_col())
                .child(heading)
                .child(body),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CardLayout {
    scale: f32,
    compact: bool,
    cover: f32,
}

impl CardLayout {
    fn new(width: f32, height: f32, ui_scale: f32) -> Self {
        let ui_scale = if ui_scale.is_finite() && ui_scale > 0. {
            ui_scale
        } else {
            1.
        };
        let (w, h) = (width / ui_scale, height / ui_scale);
        let step = if w >= 1500. && h >= 820. {
            1.45
        } else if w >= 1040. && h >= 560. {
            1.2
        } else {
            1.
        };
        let scale = step * ui_scale;
        let room = (height - (72. + 86.) * scale).max(0.);
        let compact = w < 640. || h < 480. || room < 112. * scale;
        let cover = if compact {
            (68. * ui_scale)
                .min((height * 0.22).max(48.))
                .min((width * 0.28).max(48.))
                .round()
        } else {
            room.min(220. * scale).max(112. * ui_scale).round()
        };
        Self {
            scale,
            compact,
            cover,
        }
    }
}

fn empty_lyrics_label(
    a: super::kit::Appearance,
    no_tracks: bool,
    shifted_early: bool,
) -> &'static str {
    if no_tracks {
        a.label(
            "暂无歌词，可选择本地 LRC、SRT、VTT 或 TXT",
            "No lyrics yet. Choose a local LRC, SRT, VTT, or TXT file.",
        )
    } else if shifted_early {
        a.label(
            "歌词已提前至音频开始前，请调整字幕延迟",
            "Lyrics shifted before the start of audio. Adjust subtitle delay.",
        )
    } else {
        a.label(
            "歌词已关闭，可在字幕面板选择轨道",
            "Lyrics are off. Choose a track in the Subtitles panel.",
        )
    }
}

fn seek_lyric_label(a: super::kit::Appearance, at: Duration, label: &str) -> String {
    if a.english() {
        format!("Seek to {} s, {label}", at.as_secs_f64())
    } else {
        format!("定位到 {} 秒，{label}", at.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_clicks_require_the_same_load_tracks_delay_and_visible_target() {
        let mut player = iris_app::Player::default();
        let mut next_load = || player.open("song.wav".into()).unwrap().id();
        let src = Source {
            owner: next_load(),
            selected: [Some(1), Some(2)],
            delay_ms: 50,
        };
        let (target, total) = (Duration::from_millis(1050), Some(Duration::from_secs(3)));
        assert!(src.permits(Some(src), target, total, std::iter::once(target)));
        for cur in [
            None,
            Some(Source {
                owner: next_load(),
                ..src
            }),
            Some(Source {
                selected: [Some(2), Some(1)],
                ..src
            }),
            Some(Source {
                delay_ms: -50,
                ..src
            }),
        ] {
            assert!(!src.permits(cur, target, total, std::iter::once(target)));
        }
        assert!(!src.permits(Some(src), target, total, std::iter::empty()));
        assert!(!src.permits(Some(src), target, Some(target), std::iter::once(target)));
        assert!(!src.permits(Some(src), target, None, std::iter::once(target)));
    }

    #[test]
    fn lyrics_labels_preserve_default_chinese_and_provide_english() {
        let zh = crate::ui::kit::Appearance::default();
        let en = zh.with_english(true);
        assert_eq!(
            empty_lyrics_label(zh, true, false),
            "暂无歌词，可选择本地 LRC、SRT、VTT 或 TXT"
        );
        assert_eq!(
            empty_lyrics_label(en, true, false),
            "No lyrics yet. Choose a local LRC, SRT, VTT, or TXT file."
        );
        assert_eq!(
            empty_lyrics_label(en, false, true),
            "Lyrics shifted before the start of audio. Adjust subtitle delay."
        );
        assert_eq!(
            empty_lyrics_label(en, false, false),
            "Lyrics are off. Choose a track in the Subtitles panel."
        );
        assert_eq!(
            seek_lyric_label(zh, Duration::from_millis(12_500), "第一句"),
            "定位到 12.5 秒，第一句"
        );
        assert_eq!(
            seek_lyric_label(en, Duration::from_millis(12_500), "First line"),
            "Seek to 12.5 s, First line"
        );
    }

    #[test]
    fn card_layout_scales_with_viewport_and_fits_small_windows() {
        let wide = CardLayout::new(1120., 680., 1.);
        assert!(!wide.compact && wide.scale == 1.2 && wide.cover >= 112. && wide.cover <= 264.);
        let narrow = CardLayout::new(480., 600., 1.);
        assert!(narrow.compact && narrow.cover <= 68.);
        for w in [320., 480., 640., 960., 1280., 1920.] {
            for h in [240., 360., 520., 760., 1080.] {
                for s in [0.9, 1., 1.35] {
                    let l = CardLayout::new(w, h, s);
                    assert!(l.cover >= 48. && l.cover <= w && l.cover < h);
                }
            }
        }
    }

    #[test]
    fn cue_cursor_and_window_projection_handle_seeks_interludes_and_50k_lines() {
        use std::{hint::black_box, time::Instant};
        const N: usize = 50_000;
        let ms = Duration::from_millis;
        let cues: Vec<(Duration, Duration)> = (0..N)
            .map(|i| (ms(i as u64 * 2_000), ms(i as u64 * 2_000 + 1_500)))
            .collect();
        let mut cursor = CueCursor::default();
        for t in [
            0_u64, 700, 1_750, 2_100, 2_400, 3_600, 99_998_100, 99_999_800, 42_000, 43_800,
        ] {
            let c = ms(t);
            let exp = cues.iter().position(|&(s, e)| s <= c && c < e);
            assert_eq!(
                cursor.find_active_row(&cues, c, |r| r.0, |&(s, e)| s <= c && c < e),
                exp
            );
            let win = visible_window(&cues, exp, c, |r| r.0);
            assert!(win.len() == 5 && exp.is_none_or(|i| win.iter().any(|r| r.0 == cues[i].0)));
        }
        // Negative-delay clipped run of 12 identical `time == 0` rows still locates row 9.
        let mut clipped = vec![(Duration::ZERO, false); 12];
        clipped[9].1 = true;
        cursor.reset();
        assert_eq!(
            cursor.find_active_row(&clipped, Duration::ZERO, |r| r.0, |r| r.1),
            Some(9)
        );
        let src = Source {
            owner: iris_app::Player::default()
                .open("bench.flac".into())
                .unwrap()
                .id(),
            selected: [Some(1), None],
            delay_ms: 0,
        };
        let total = Some(ms(N as u64 * 2_000 + 5_000));
        let clocks: Vec<Duration> = (0..5_000)
            .map(|t| ms(70_000_000 + t as u64 * 16))
            .chain((0..1_000).map(|k| ms(((k * 37_199) % N) as u64 * 2_000 + 250)))
            .collect();
        let targets: Vec<Duration> = (0..1_000)
            .map(|k| ms(((k * 41_233) % N) as u64 * 2_000))
            .collect();

        let t0 = Instant::now();
        let mut b_acc = 0usize;
        for &c in &clocks {
            b_acc =
                b_acc.wrapping_add(cues.iter().position(|&(s, e)| s <= c && c < e).unwrap_or(N));
        }
        for &t in &targets {
            b_acc += usize::from(src.permits(Some(src), t, total, cues.iter().map(|&(s, _)| s)));
        }
        let before_elapsed = t0.elapsed();

        let t1 = Instant::now();
        let (mut a_acc, mut fast) = (0usize, CueCursor::default());
        for &c in &clocks {
            let hit = fast.find_active_row(black_box(&cues), c, |r| r.0, |&(s, e)| s <= c && c < e);
            a_acc = a_acc.wrapping_add(hit.unwrap_or(N));
        }
        for &t in &targets {
            a_acc += usize::from(src.permits_slice(Some(src), t, total, black_box(&cues), |r| r.0));
        }
        let after_elapsed = t1.elapsed();

        assert_eq!(b_acc, a_acc);
        let speedup = before_elapsed.as_secs_f64() / after_elapsed.as_secs_f64().max(1e-9);
        println!(
            "[BENCH lyrics/subtitles 50k lines (7k ops)] BEFORE={before_elapsed:?} AFTER={after_elapsed:?} SPEEDUP={speedup:.1}x"
        );
        assert!(speedup > 10.0, "expected >10x speedup, got {speedup:.1}x");
    }
}
