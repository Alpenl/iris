//! Audio uses the presented album-art frame and whitelisted tags. Never
//! construct an image source or open a file based on metadata or a lyric.
use super::{
    Desktop,
    controls::command_button,
    kit::{self, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, tokens::with_alpha},
};
use gpui::{
    Context, Div, FocusHandle, FontWeight, MouseButton, Role, ScrollHandle, Window, div,
    linear_color_stop, linear_gradient, prelude::*, px, relative, rgba,
};
use iris_app::{Action, LoadId, SubtitleSlot};
use iris_media::Update;
use std::time::Duration;

/// Commands retained by accessibility clients can run after a track change.
/// Delayed lyrics have different seek targets even with the same selection.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    owner: LoadId,
    selected: [Option<u32>; 2],
    delay_ms: i32,
}

impl Source {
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
}

pub(super) struct Lyrics {
    source: Option<Source>,
    current: Option<Duration>,
    lines: [FocusHandle; 5],
    load: FocusHandle,
    scroll: ScrollHandle,
}

impl Lyrics {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            source: None,
            current: None,
            lines: std::array::from_fn(|_| cx.focus_handle().tab_index(14).tab_stop(true)),
            load: cx.focus_handle().tab_index(15).tab_stop(true),
            scroll: ScrollHandle::new(),
        }
    }
}

impl Desktop {
    pub(super) fn observe_lyrics(&mut self, update: &Update) {
        let Some(song) = &update.subtitles.song else {
            self.lyrics.source = None;
            self.lyrics.current = None;
            return;
        };
        let source = Source {
            owner: update.id,
            selected: update.subtitles.selected,
            delay_ms: update.subtitles.delay_ms,
        };
        if self.lyrics.source != Some(source) {
            self.lyrics.scroll = ScrollHandle::new();
            self.lyrics.source = Some(source);
            self.lyrics.current = None;
        }
        let active = song.rows.iter().position(|row| row.active);
        let at = active.map(|i| song.rows[i].time);
        if at != self.lyrics.current {
            self.lyrics.current = at;
            if let Some(index) = active {
                self.lyrics.scroll.scroll_to_item(index);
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
            && source.permits(
                self.lyrics.source,
                at,
                self.player.state().duration,
                song.rows.iter().map(|row| row.seek),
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
        let size = self.gallery.stage(window);
        let layout = CardLayout::new(f32::from(size.width), f32::from(size.height), t.ui_scale);
        let s = layout.scale;
        let title = song.title.as_deref().unwrap_or(&self.title);
        let artist = song.artist.as_deref().filter(|v| !v.trim().is_empty());
        let album = song.album.as_deref().filter(|v| !v.trim().is_empty());
        let square = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(layout.cover))
            .h(px(layout.cover))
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
            div()
                .id("music-no-cover")
                .role(Role::Group)
                .aria_label(a.label("无专辑封面", "No album cover"))
                .flex_none()
                .child(square.child(kit::icons::render_px(
                    Glyph::Music,
                    px((layout.cover * 0.32).round().max(18.)),
                    t.text_faint,
                )))
        };
        let title_size = px(((if layout.compact { 16. } else { 18. }) * s).round());
        let artist_size = px(((if layout.compact { 13. } else { 14. }) * s).round());
        let album_size = px(((if layout.compact { 12. } else { 13. }) * s).round());
        let metadata = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px((2. * s).round()))
            .when(layout.compact, |v| v.flex_1())
            .when(!layout.compact, |v| v.w(px(layout.cover)))
            .child(
                kit::ellipsis_text(title.to_owned())
                    .w_full()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(title_size)
                    .line_height(relative(1.38))
                    .text_color(t.text),
            )
            .when_some(artist, |v, artist| {
                v.child(
                    kit::ellipsis_text(artist.to_owned())
                        .w_full()
                        .text_size(artist_size)
                        .line_height(relative(1.4))
                        .text_color(t.text_muted),
                )
            })
            .when_some(album, |v, album| {
                v.child(
                    kit::ellipsis_text(album.to_owned())
                        .w_full()
                        .text_size(album_size)
                        .line_height(relative(1.4))
                        .text_color(t.text_dim),
                )
            });
        let heading = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(((if layout.compact { 12. } else { 14. }) * s).round()))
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
        let empty_hint = |caption: &'static str, action| {
            div()
                .flex_1()
                .min_h(px(64.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(t.sp_2)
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
                .child(div().pt(t.sp_1).child(action))
        };
        let words = div()
            .id("music-lyrics")
            .accessibility_id("music-lyrics")
            .role(Role::Group)
            .aria_label(a.label("歌词", "Lyrics"))
            .size_full()
            .flex()
            .flex_col()
            .gap(px((4. * lyric_scale).round()))
            .when(has_lyrics, |v| v.py(fade_h))
            .overflow_y_scroll()
            .track_scroll(&self.lyrics.scroll);
        let (words, footer_load) = if !self.subtitles.visible {
            (
                words.child(empty_hint(a.label("歌词已隐藏", "Lyrics hidden"), load)),
                None,
            )
        } else if !has_lyrics {
            let label = empty_lyrics_label(
                a,
                self.subtitles.snapshot.tracks.is_empty(),
                source.delay_ms < 0 && source.selected.iter().any(Option::is_some),
            );
            (words.child(empty_hint(label, load)), None)
        } else {
            (
                words
                    .children(song.rows.iter().zip(&self.lyrics.lines).enumerate().map(
                        |(i, (row, focus))| {
                            let at = row.seek;
                            let active = row.active;
                            let id = format!("music-line-{i}");
                            let label = [row.primary.as_deref(), row.secondary.as_deref()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" · ");
                            let line =
                                if self.player.state().duration.is_some_and(|total| at < total) {
                                    command_button(
                                        id,
                                        seek_lyric_label(a, at, &label),
                                        focus,
                                        cx,
                                        move |view, _, cx| view.play_lyric(source, at, cx),
                                    )
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .hover(move |d| {
                                        d.bg(t.hover).text_color(if active {
                                            t.text
                                        } else {
                                            t.text_muted
                                        })
                                    })
                                    .active(move |d| d.bg(t.selected))
                                    .focus_visible(move |d| d.border_color(t.accent).bg(t.hover))
                                } else {
                                    div()
                                        .id(("music-static-line", i))
                                        .accessibility_id(id)
                                        .role(Role::Group)
                                        .aria_label(label)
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
                                .when_some(row.primary.as_deref(), |v, text| {
                                    v.child(
                                        div()
                                            .text_size(px(((if active { 19. } else { 15. })
                                                * lyric_scale)
                                                .round()))
                                            .line_height(relative(1.48))
                                            .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                                            .child(text.to_owned()),
                                    )
                                })
                                .when_some(row.secondary.as_deref(), |v, text| {
                                    v.child(
                                        div()
                                            .text_size(px(((if active { 14. } else { 13. })
                                                * lyric_scale)
                                                .round()))
                                            .line_height(relative(1.45))
                                            .text_color(if active {
                                                t.text_muted
                                            } else {
                                                t.text_faint
                                            })
                                            .child(text.to_owned()),
                                    )
                                })
                        },
                    ))
                    .children(song.plain.iter().enumerate().filter_map(|(i, item)| {
                        let text = item.as_deref()?;
                        Some(
                            div()
                                .w_full()
                                .flex_none()
                                .px(px(12.))
                                .py(px((4. * lyric_scale).round()))
                                .text_size(px(
                                    ((if i == 0 { 16. } else { 14. }) * lyric_scale).round()
                                ))
                                .line_height(relative(1.5))
                                .text_color(if i == 0 { t.text } else { t.text_muted })
                                .child(text.to_owned()),
                        )
                    })),
                Some(load),
            )
        };
        let fade = |angle: f32| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(fade_h)
                .bg(linear_gradient(
                    angle,
                    linear_color_stop(t.bg, 0.),
                    linear_color_stop(with_alpha(t.bg, 0.), 1.),
                ))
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
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(t.sp_2)
            .when(layout.compact, |v| v.w_full())
            .when(!layout.compact, |v| v.h_full())
            .child(lyrics_panel)
            .when_some(footer_load, |v, load| {
                v.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .pt(t.sp_1)
                        .child(load),
                )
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
        let source = Source {
            owner: next_load(),
            selected: [Some(1), Some(2)],
            delay_ms: 50,
        };
        let target = Duration::from_millis(1050);
        let total = Some(Duration::from_secs(3));
        let visible = || std::iter::once(target);
        assert!(source.permits(Some(source), target, total, visible()));
        for current in [
            None,
            Some(Source {
                owner: next_load(),
                ..source
            }),
            Some(Source {
                selected: [Some(2), Some(1)],
                ..source
            }),
            Some(Source {
                delay_ms: -50,
                ..source
            }),
        ] {
            assert!(!source.permits(current, target, total, visible()));
        }
        assert!(!source.permits(Some(source), target, total, std::iter::empty()));
        assert!(!source.permits(Some(source), target, Some(target), visible()));
        assert!(!source.permits(Some(source), target, None, visible()));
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
        assert!(!wide.compact);
        assert_eq!(wide.scale, 1.2);
        assert!(wide.cover >= 112. && wide.cover <= 264.);

        let narrow = CardLayout::new(480., 600., 1.);
        assert!(narrow.compact);
        assert!(narrow.cover <= 68.);

        for width in [320., 480., 640., 960., 1280., 1920.] {
            for height in [240., 360., 520., 760., 1080.] {
                for scale in [0.9, 1., 1.35] {
                    let layout = CardLayout::new(width, height, scale);
                    assert!(layout.cover >= 48.);
                    assert!(layout.cover <= width);
                    assert!(layout.cover < height);
                }
            }
        }
    }
}
