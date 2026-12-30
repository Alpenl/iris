//! Audio uses the presented album-art frame and whitelisted tags. Never
//! construct an image source or open a file based on metadata or a lyric.
use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT, controls::command_button};
use gpui::{Context, Div, FocusHandle, Role, ScrollHandle, Window, div, prelude::*, px, rgb, rgba};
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
        let size = window.viewport_size();
        let short = f32::from(size.height) < 520.;
        let compact = f32::from(size.width) < 640. || short;
        let edge = if compact {
            54.
        } else {
            (f32::from(size.height) * 0.33).min(224.)
        };
        let title = song.title.as_deref().unwrap_or(&self.title);
        let credit = [song.artist.as_deref(), song.album.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let square = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(edge))
            .h(px(edge))
            .overflow_hidden()
            .bg(rgb(0x1e2026));
        let a = self.appearance;
        let cover = if song.cover {
            div()
                .id("music-cover")
                .accessibility_id("music-cover")
                .role(Role::Image)
                .aria_label(a.label("内嵌专辑封面", "Embedded album cover"))
                .flex_none()
                .child(self.video.compose(square))
        } else {
            div()
                .id("music-no-cover")
                .role(Role::Group)
                .aria_label(a.label("无专辑封面", "No album cover"))
                .flex_none()
                .child(
                    square
                        .text_size(px(edge * 0.42))
                        .text_color(rgb(SECONDARY))
                        .child("♪"),
                )
        };
        let metadata = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(4.))
            .when(compact, |v| v.flex_1())
            .when(!compact, |v| v.w(px(edge)))
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(18.))
                    .child(title.to_owned()),
            )
            .when(!credit.is_empty(), |v| {
                v.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(rgb(SECONDARY))
                        .child(credit),
                )
            });
        let heading = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .flex_none()
            .when(compact, |v| v.w_full())
            .when(!compact, |v| v.flex_col())
            .child(cover)
            .child(metadata);
        let scale = self.subtitles.lyric_scale();
        let gap = 2. + self.subtitles.lyric_gap() * 32.;
        let words = div()
            .id("music-lyrics")
            .accessibility_id("music-lyrics")
            .role(Role::Group)
            .aria_label(a.label("歌词", "Lyrics"))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .gap(px(5.))
            .overflow_y_scroll()
            .track_scroll(&self.lyrics.scroll);
        let words = if !self.subtitles.visible {
            words.child(
                div()
                    .text_color(rgb(SECONDARY))
                    .child(a.label("歌词已隐藏", "Lyrics hidden")),
            )
        } else if song.rows.is_empty() && song.plain.iter().all(Option::is_none) {
            let label = empty_lyrics_label(
                a,
                self.subtitles.snapshot.tracks.is_empty(),
                source.delay_ms < 0 && source.selected.iter().any(Option::is_some),
            );
            words.child(div().text_color(rgb(SECONDARY)).child(label))
        } else {
            words
                .children(song.rows.iter().zip(&self.lyrics.lines).enumerate().map(
                    |(i, (row, focus))| {
                        let at = row.seek;
                        let id = format!("music-line-{i}");
                        let label = [row.primary.as_deref(), row.secondary.as_deref()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let line = if self.player.state().duration.is_some_and(|total| at < total) {
                            command_button(
                                id,
                                seek_lyric_label(a, at, &label),
                                focus,
                                cx,
                                move |view, _, cx| view.play_lyric(source, at, cx),
                            )
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(HOVER)))
                            .focus_visible(|d| d.border_color(rgb(ACCENT)))
                        } else {
                            div()
                                .id(("music-static-line", i))
                                .accessibility_id(id)
                                .role(Role::Group)
                                .aria_label(label)
                        };
                        let color = if row.active { TEXT } else { SECONDARY };
                        line.flex()
                            .flex_none()
                            .flex_col()
                            .w_full()
                            .gap(px(gap))
                            .border_1()
                            .border_color(rgba(0))
                            .px(px(8.))
                            .py(px(4.))
                            .when(row.active, |v| v.bg(rgb(0x242733)))
                            .when_some(row.primary.as_deref(), |v, text| {
                                v.child(
                                    div()
                                        .text_size(px(17. * scale))
                                        .text_color(rgb(color))
                                        .child(text.to_owned()),
                                )
                            })
                            .when_some(row.secondary.as_deref(), |v, text| {
                                let color = if row.active { 0xffe3b7 } else { SECONDARY };
                                v.child(
                                    div()
                                        .text_size(px(15. * scale))
                                        .text_color(rgb(color))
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
                            .px(px(8.))
                            .text_size(px(16. * scale))
                            .text_color(rgb(if i == 0 { TEXT } else { 0xffe3b7 }))
                            .child(text.to_owned()),
                    )
                }))
        };
        let load = command_button(
            "music-load",
            a.label("选择本地歌词文件", "Choose local lyrics file"),
            &self.lyrics.load,
            cx,
            move |view, window, cx| {
                if view.lyrics.source == Some(source) && view.show_lyrics() {
                    view.choose_subtitle(source.owner, SubtitleSlot::Primary, window, cx);
                }
            },
        )
        .flex_none()
        .cursor_pointer()
        .px(px(8.))
        .py(px(4.))
        .border_1()
        .border_color(rgb(LINE))
        .hover(|v| v.bg(rgb(HOVER)))
        .focus_visible(|v| v.border_color(rgb(ACCENT)))
        .child(a.label("加载歌词", "Load lyrics"));
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(8.))
            .when(compact, |v| v.w_full())
            .when(!compact, |v| v.h_full())
            .child(words)
            .child(div().flex().flex_none().child(load));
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
                .max_w(px(960.))
                .h_full()
                .px(px(if compact { 12. } else { 24. }))
                .pt(px(if self.message.is_some() { 52. } else { 12. }))
                .pb(px(12.))
                .gap(px(if compact { 10. } else { 28. }))
                .text_color(rgb(TEXT))
                .when(compact, |v| v.flex_col())
                .child(heading)
                .child(body),
        )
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
        let mut en = zh;
        en.apply(crate::ui::kit::Change::Language);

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
}
