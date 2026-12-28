//! Now-playing card for audio: cover, title, artist, album, and the lyrics beside them.
//!
//! Lyrics follow the selected subtitle track, so the subtitle switch, delay and size
//! apply to them. Lyrics embedded in the file are used when no track is selected.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Context, Div, Entity, Font, FontWeight, InteractiveElement, IntoElement,
    ListAlignment, ListOffset, ListState, MouseButton, ObjectFit, ParentElement, Pixels,
    RenderImage, Rgba, SharedString, StatefulInteractiveElement, Styled, StyledImage, Task,
    TextRun, Window, canvas, div, font, img, list, prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::lyrics::Lyrics;
use iris_core::player::{Track, TrackKind};
use url::Url;

use super::WindowShell;
use super::kit::{Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, icon_px, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

const EDGE_PAD: f32 = 16.;
const CUE_GAP: f32 = 24.;
const CUE_PAD: f32 = 8.;
const COVER_CAPTION_GAP: f32 = 14.;
const COVER_CAPTION_H: f32 = 36.;
/// Lines without a known height count as empty. Measure enough of them to center a line.
const OVERDRAW: Pixels = px(1000.);
/// The list eases to the current line with this time constant.
const GLIDE_SECS: f32 = 0.09;

#[derive(Debug, PartialEq)]
enum LyricsSource {
    File(PathBuf),
    Inline(String),
    /// A track Iris serves to mpv, such as a plugin's.
    Served(Url),
    Embedded(Arc<str>),
}

impl LyricsSource {
    /// Other formats and addresses reach the card one cue at a time through mpv.
    fn of_track(track: &Track) -> Option<Self> {
        // mpv reports LRC as "text".
        if !matches!(track.codec.as_str(), "subrip" | "webvtt" | "text") {
            return None;
        }
        let path = track.external_path.as_deref()?;
        if let Some((scheme, text)) = path.split_once("://")
            && scheme.eq_ignore_ascii_case("memory")
        {
            return Some(Self::Inline(text.to_owned()));
        }
        let file = Path::new(path);
        if file.is_absolute() {
            return Some(Self::File(file.to_path_buf()));
        }
        Url::parse(path)
            .ok()
            .filter(Lyrics::is_served_locally)
            .map(Self::Served)
    }

    fn read(&self) -> Option<Lyrics> {
        let lyrics = match self {
            Self::Embedded(text) => return Lyrics::parse(text),
            Self::Inline(text) => Lyrics::parse(text),
            Self::File(path) => Lyrics::read(path).unwrap_or_else(|err| {
                log::warn!("reading lyrics failed: {err}");
                None
            }),
            Self::Served(url) => Lyrics::fetch(url).unwrap_or_else(|err| {
                log::warn!("reading lyrics failed: {err}");
                None
            }),
        };
        // A subtitle track always has times, so anything else was misread.
        lyrics.filter(|lyrics| matches!(lyrics, Lyrics::Timed(_)))
    }
}

/// The lyrics, and the second subtitle track shown below them as a translation.
/// Track revisions let playback ticks compare sources without copying inline files.
#[derive(PartialEq)]
struct LyricsSources {
    generation: u64,
    primary: Option<(i64, u64)>,
    secondary: Option<(i64, u64)>,
    embedded: Option<Arc<str>>,
}

/// Rows include a spacer above and below the lyrics.
type LyricsList = (Arc<Lyrics>, ListState);

#[derive(Default)]
pub(in crate::ui) struct LyricsState {
    sources: Option<LyricsSources>,
    list: Option<LyricsList>,
    /// The list includes the second track, so mpv need not supply its current line.
    second_read: bool,
    /// Still reading `sources`.
    loading: bool,
    /// The previous song had lyrics, so the next one keeps their place while it opens.
    reserved: bool,
    /// Text of the last open song. The next one keeps its height until the tags are known.
    info: RefCell<Option<Info>>,
    /// Line drawn last, so playback repaints only when it changes.
    line: Option<usize>,
    /// The user scrolled away. The current line no longer moves the list.
    browsing: bool,
    placed: Cell<bool>,
    /// Time and remaining distance of the last step.
    glided: Cell<Option<(Instant, f32)>>,
    task: Option<Task<()>>,
}

impl LyricsState {
    /// Moves the list one step toward the current line. Returns whether to draw again.
    fn follow(&self, line: Option<usize>, now: Instant) -> bool {
        let Some((_, rows)) = &self.list else {
            return false;
        };
        let view = rows.viewport_bounds();
        if view.size.height <= px(0.) {
            return false;
        }
        // The first item is a spacer.
        let item = line.unwrap_or(0) + 1;
        let Some(bounds) = rows.bounds_for_item(item) else {
            // Lay it out first. Its distance to the middle is known on the next frame.
            rows.scroll_to(ListOffset {
                item_ix: item,
                offset_in_item: px(0.),
            });
            self.placed.set(false);
            return true;
        };
        let distance = f32::from(bounds.center().y - view.center().y);
        let previous = self.glided.get();
        // The list may end before the line reaches the middle.
        let stuck = previous.is_some_and(|(_, left)| (left - distance).abs() < 0.01);
        if distance.abs() < 0.5 || stuck {
            self.glided.set(None);
            return !self.placed.replace(true);
        }
        let step = if self.placed.get() {
            let elapsed = previous.map_or(0.016, |(at, _)| (now - at).as_secs_f32());
            glide(0., distance, elapsed)
        } else {
            distance
        };
        self.glided.set(Some((now, distance)));
        rows.scroll_by(px(step));
        true
    }
}

fn glide(current: f32, target: f32, elapsed: f32) -> f32 {
    let next = current + (target - current) * (1. - (-elapsed.min(0.05) / GLIDE_SECS).exp());
    if (target - next).abs() < 0.5 {
        target
    } else {
        next
    }
}

impl WindowShell {
    /// The file is chosen, but its tags and tracks are not known yet.
    fn is_opening(&self) -> bool {
        let view = self.playback_view();
        !view.is_loaded() && !view.is_failed()
    }

    /// The second subtitle track, while it is switched on.
    fn second_track(&self) -> Option<&Track> {
        let state = self.playback_view().state();
        if !state.secondary_subs_visible {
            return None;
        }
        let id = state.secondary_sub.parse::<i64>().ok()?;
        state
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Sub && track.id == id)
    }

    /// Keeps the lyrics bound to the current file and subtitle tracks.
    pub(in crate::ui) fn sync_lyrics(&mut self, cx: &mut Context<Self>) {
        self.lyrics.reserved =
            self.is_opening() && (self.lyrics.reserved || self.lyrics.list.is_some());
        let view = self.playback_view();
        let (primary, secondary, embedded) =
            if view.kind() == Some(Kind::Audio) && view.is_loaded() && !view.is_failed() {
                let primary = view.selected_track(TrackKind::Sub);
                let tags = &view.state().tags;
                let embedded = tags.lyrics.as_ref().filter(|_| primary.is_none());
                (primary, self.second_track(), embedded)
            } else {
                (None, None, None)
            };
        let key = |track: &Track| (track.id, view.subtitle_track_revision(track.id));
        let sources = (primary.is_some() || secondary.is_some() || embedded.is_some()).then(|| {
            LyricsSources {
                generation: self.playback().committed_generation(),
                primary: primary.map(key),
                secondary: secondary.map(key),
                embedded: embedded.cloned(),
            }
        });
        if self.lyrics.sources == sources {
            return;
        }
        let first = primary
            .and_then(LyricsSource::of_track)
            .or_else(|| embedded.cloned().map(LyricsSource::Embedded));
        // An unsupported primary track still owns the current mpv cue.
        let second = secondary
            .filter(|_| primary.is_none() || first.is_some())
            .and_then(LyricsSource::of_track);
        let loading = first.is_some() || second.is_some();
        self.lyrics = LyricsState {
            sources,
            loading,
            reserved: self.lyrics.reserved,
            info: self.lyrics.info.take().into(),
            ..LyricsState::default()
        };
        self.notify_ui(cx);
        if !loading {
            return;
        }
        let read = cx.background_executor().spawn(async move {
            let read = |source: Option<LyricsSource>| source?.read();
            join_lyrics(read(first), read(second))
        });
        // Replacing the state drops this task, so a late result cannot reach another song.
        self.lyrics.task = Some(cx.spawn(async move |this, cx| {
            let (lyrics, second_read) = read.await;
            let _ = this.update(cx, |shell, cx| {
                shell.lyrics.second_read = second_read;
                shell.show_lyrics(lyrics, cx);
            });
        }));
    }

    fn show_lyrics(&mut self, lyrics: Option<Lyrics>, cx: &mut Context<Self>) {
        let state = &mut self.lyrics;
        state.loading = false;
        if let Some(lyrics) = lyrics {
            let (count, timed) = match &lyrics {
                Lyrics::Timed(lines) => (lines.len(), true),
                Lyrics::Plain(lines) => (lines.len(), false),
            };
            let rows = ListState::new(count + 2, ListAlignment::Top, OVERDRAW);
            if timed {
                let shell = cx.weak_entity();
                rows.set_scroll_handler(move |_, _, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.lyrics.glided.set(None);
                        if !std::mem::replace(&mut shell.lyrics.browsing, true) {
                            shell.notify_ui(cx);
                        }
                    });
                });
            }
            state.list = Some((Arc::new(lyrics), rows));
        }
        self.lyrics.line = self.current_lyric_line();
        self.notify_ui(cx);
    }

    fn visible_lyrics(&self) -> Option<&LyricsList> {
        if !self.playback_view().state().subs_visible {
            return None;
        }
        // A track the user chose beats embedded lyrics without times.
        self.lyrics.list.as_ref().filter(|(lyrics, _)| {
            matches!(**lyrics, Lyrics::Timed(_)) || self.second_track().is_none()
        })
    }

    fn current_lyric_line(&self) -> Option<usize> {
        let state = self.playback_view().state();
        let (lyrics, _) = self.visible_lyrics()?;
        lyrics.line_at(state.time_pos - state.sub_delay)
    }

    /// Returns whether another line is being sung since the last call.
    pub(in crate::ui) fn lyric_line_changed(&mut self) -> bool {
        let line = self.current_lyric_line();
        std::mem::replace(&mut self.lyrics.line, line) != line
    }

    fn resume_lyrics(&mut self, cx: &mut Context<Self>) {
        self.lyrics.browsing = false;
        self.notify_ui(cx);
    }

    fn seek_to_lyric(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(Lyrics::Timed(lines)) = self.visible_lyrics().map(|(text, _)| text.as_ref())
        else {
            return;
        };
        let Some(start) = lines.get(line).map(|line| line.start) else {
            return;
        };
        let start = (start + self.playback_view().state().sub_delay).max(0.);
        let out = self.app.seek_absolute(start);
        self.apply_playback_action(out, cx);
        self.resume_lyrics(cx);
    }
}

/// Returns the lyrics to show, and whether the second track is part of them.
fn join_lyrics(first: Option<Lyrics>, second: Option<Lyrics>) -> (Option<Lyrics>, bool) {
    match (first, second) {
        (Some(first @ Lyrics::Timed(_)), Some(second)) => {
            (Some(first.with_translation(&second)), true)
        }
        (_, Some(second)) => (Some(second), true),
        (first, None) => (first, false),
    }
}

struct Cover {
    image: Option<Arc<RenderImage>>,
    size: (f32, f32),
}

#[derive(Clone)]
struct Info {
    title: SharedString,
    artist: Option<SharedString>,
    credit: Option<SharedString>,
}

fn credit(artist: Option<&str>, album: Option<&str>, loc: UiLocale) -> Option<SharedString> {
    let artist = artist.map(str::trim).filter(|s| !s.is_empty());
    let album = album.map(str::trim).filter(|s| !s.is_empty());
    match (artist, album) {
        (Some(a), Some(b)) if a != b => Some(format!("{a}{}{b}", loc.pick("，", ", ")).into()),
        (Some(value), _) | (_, Some(value)) => Some(value.to_owned().into()),
        _ => None,
    }
}

fn info(m: &WindowShell, loc: UiLocale) -> Info {
    let view = m.playback_view();
    let tags = &view.state().tags;
    // A plugin knows its own media better than tags left in the stream.
    let details = (!m.settings().privacy_mode)
        .then(|| m.plugins().active_stream_meta()?.details.as_ref())
        .flatten();
    let file = view.current();
    let title = tags.title.as_deref().filter(|text| !text.trim().is_empty());
    let source = view.source_title().filter(|text| !text.trim().is_empty());
    let title = if file.is_some() {
        title
    } else {
        source.or(title)
    };
    let artist = details
        .and_then(|d| d.creator.as_deref())
        .filter(|s| !s.trim().is_empty())
        .or(tags.artist.as_deref());
    let album = details
        .and_then(|d| d.collection.as_deref())
        .filter(|s| !s.trim().is_empty())
        .or(tags.album.as_deref());
    Info {
        title: title
            .map(str::to_owned)
            .or_else(|| Some(file?.file_name()?.to_string_lossy().into_owned()))
            .or_else(|| {
                view.current_title()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| {
                view.current_media_uri()
                    .filter(|uri| uri.is_archive())
                    .map(|uri| uri.display_name())
            })
            .unwrap_or_else(|| loc.pick("音频", "Audio").to_owned())
            .into(),
        artist: artist
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_owned().into()),
        credit: credit(artist, album, loc),
    }
}

fn cover(m: &WindowShell) -> Cover {
    if let Some(cover) = m.active_audio_cover() {
        let (w, h) = cover.display_size;
        return Cover {
            image: Some(cover.image.clone()),
            size: (w as f32, h as f32),
        };
    }
    let image = m.plugin_playback_cover(None);
    let size = image.as_ref().map_or((1., 1.), |image| {
        let size = image.size(0);
        (size.width.0 as f32, size.height.0 as f32)
    });
    Cover { image, size }
}

impl Cover {
    /// Fits the picture into a square without letterboxing it.
    fn render(self, side: f32, t: ThemeTokens) -> AnyElement {
        let (w, h) = self.size;
        let fit = side / w.max(h).max(1.);
        let frame = div()
            .id("audio-cover")
            .flex_none()
            .w(px((w * fit).round()))
            .h(px((h * fit).round()));
        match self.image {
            Some(image) => frame
                .child(
                    img(image)
                        .size_full()
                        .rounded(t.radius_lg)
                        .object_fit(ObjectFit::Fill),
                )
                .into_any_element(),
            None => frame
                .rounded(t.radius_lg)
                .bg(t.panel)
                .flex()
                .items_center()
                .justify_center()
                .child(icon_px(Icon::Music, px((side * 0.3).round()), t.text_faint))
                .into_any_element(),
        }
    }
}

/// Sizes grow in steps with the area, and with the interface scale.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    scale: f32,
    side_by_side: bool,
    cover: f32,
}

impl Layout {
    fn new(width: f32, height: f32, lyrics: bool, ui_scale: f32) -> Self {
        let (w, h) = (width / ui_scale, height / ui_scale);
        let step = if w >= 1500. && h >= 820. {
            1.6
        } else if w >= 1040. && h >= 560. {
            1.3
        } else {
            1.
        };
        let scale = step * ui_scale;
        // Reserve a title and one artist/album line below the cover.
        let room = height - (36. * 2. + 66.) * scale;
        let side_by_side = lyrics && w >= 600. && room >= 120. * scale;
        let cover = if !lyrics {
            room.min((width - 40. * scale).min(310. * scale))
                .max(72. * scale)
        } else if side_by_side {
            room.min(280. * scale).min(width * 0.38)
        } else {
            72. * scale
        };
        Self {
            scale,
            side_by_side,
            cover,
        }
    }
}

/// Shows the full text on hover only when `width` cuts it off.
fn info_lines(
    info: Info,
    scale: f32,
    width: f32,
    centered: bool,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let family = ThemeFonts::of(cx).ui;
    let line = |id: &'static str, text: SharedString, size: f32, weight, color: Rgba| {
        let size = px((size * scale).round());
        let run = TextRun {
            len: text.len(),
            font: Font {
                weight,
                ..font(family.clone())
            },
            color: color.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let full = window.text_system().layout_line(&text, size, &[run], None);
        div()
            .id(id)
            .w_full()
            .min_w(px(0.))
            .font_weight(weight)
            .child(
                ellipsis_text(text.clone())
                    .when(centered, |d| d.text_center())
                    .text_size(size)
                    .line_height(relative(1.4))
                    .text_color(color),
            )
            .when(full.width > px(width), |d| d.tooltip(tip(text, None)))
    };
    let normal = FontWeight::NORMAL;
    div()
        .flex()
        .flex_col()
        .min_w(px(0.))
        .gap(px(2. * scale))
        .child(line(
            "audio-title",
            info.title,
            18.,
            FontWeight::MEDIUM,
            t.text,
        ))
        .children(
            info.credit
                .map(|text| line("audio-credit", text, 14., normal, t.text_dim)),
        )
}

pub(super) fn render_audio_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    bottom_clearance: f32,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let info = info(m, loc);
    let lyrics = m.visible_lyrics();
    let card = div()
        .id("audio-card")
        .absolute()
        .inset_0()
        .bg(t.window_bg)
        .overflow_hidden();
    // The window keeps the shape of the cover, which then fills it.
    if m.effective_shell_config().music_fit_window
        && let Some(art) = m.active_audio_cover()
    {
        return card
            .child(
                img(art.image.clone())
                    .id("audio-cover-art")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .child(cover_caption(info, bottom_clearance, t))
            .children(cue_bubble(
                m,
                current_cue(m),
                bottom_clearance + COVER_CAPTION_GAP + COVER_CAPTION_H,
                t,
            ))
            .into_any_element();
    }
    let ([mut width, mut height], _) = m.image_geometry();
    if width <= 0. || height <= 0. {
        let size = window.viewport_size();
        width = f32::from(size.width).into();
        height = f32::from(size.height).into();
    }
    let measured = (width as f32, height as f32);
    // Keep the place of lyrics that are still being read.
    let with_lyrics = lyrics.is_some()
        || ((m.lyrics.loading || m.lyrics.reserved) && m.playback_view().state().subs_visible);
    // A local file opens within a few frames. Its name would only flash before the title.
    let unnamed = m.is_opening()
        && m.playback_view()
            .current()
            .is_some_and(|path| path.is_absolute());
    let info = if unnamed {
        m.lyrics.info.borrow().clone().unwrap_or(info)
    } else {
        m.lyrics.info.replace(Some(info.clone()));
        info
    };
    // Without lyrics to scroll, a subtitle track shows its current line under the card.
    let cue_lines = u8::from(m.playback_view().selected_track(TrackKind::Sub).is_some())
        + u8::from(m.second_track().is_some());
    let cue_room = if !with_lyrics && m.playback_view().state().subs_visible && cue_lines > 0 {
        let line = f32::from(t.text_lg) * subtitle_scale(m) * 1.4;
        line * f32::from(cue_lines) + CUE_PAD * 2. + CUE_GAP
    } else {
        0.
    };
    let height = height as f32 - bottom_clearance - cue_room;
    let layout = Layout::new(width as f32, height, with_lyrics, t.ui_scale);
    let s = layout.scale;
    let info_lines = |centered: bool| {
        let width = if centered {
            width as f32 - 40. * s
        } else if layout.side_by_side {
            layout.cover
        } else {
            width as f32 - 54. * s - layout.cover
        };
        info_lines(info, s, width, centered, window, t, cx).when(unnamed, |d| d.opacity(0.))
    };
    let cover = cover(m).render(layout.cover, t);
    let card = card
        .pb(px(bottom_clearance + cue_room))
        .flex()
        .justify_center()
        // The size above comes from the previous frame. Draw again after a resize.
        .child(
            canvas(
                move |bounds, window, _| {
                    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    if (w - measured.0).abs() > 0.5 || (h - measured.1).abs() > 0.5 {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
    if !with_lyrics {
        return card
            .flex_col()
            .items_center()
            .gap(px((14. * s).round()))
            .child(cover)
            .child(info_lines(true).w_full().px(px(20. * s)))
            .children(cue_bubble(m, current_cue(m), bottom_clearance + CUE_GAP, t))
            .into_any_element();
    }
    let lyrics_h = if layout.side_by_side {
        height - 72. * s
    } else {
        height - 58. * s - layout.cover
    };
    // A short list keeps its current line clear of the fades.
    let fade = (40. * s).min(lyrics_h * 0.18).max(0.);
    let panel = match lyrics {
        Some(lyrics) => render_lyrics(model, m, lyrics, s, fade, t),
        None => lyrics_panel(),
    };
    let body = if layout.side_by_side {
        div()
            .flex()
            .size_full()
            .max_w(px(900. * s))
            .p(px(36. * s))
            .gap(px(36. * s))
            .items_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(layout.cover))
                    .gap(px((14. * s).round()))
                    .child(cover)
                    .child(info_lines(false).w_full()),
            )
            .child(panel.h_full())
    } else {
        div()
            .flex()
            .flex_col()
            .size_full()
            .p(px(20. * s))
            .gap(px(18. * s))
            .child(
                hstack(14. * s)
                    .flex_none()
                    .child(cover)
                    .child(info_lines(false).flex_1()),
            )
            .child(panel)
    };
    card.child(body).into_any_element()
}

fn render_lyrics(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    (lyrics, rows): &LyricsList,
    scale: f32,
    fade_h: f32,
    t: ThemeTokens,
) -> Div {
    let size = scale * subtitle_scale(m);
    let current = m.current_lyric_line();
    let state = &m.lyrics;
    let timed = matches!(**lyrics, Lyrics::Timed(_));
    // Half a view above and below lets the first and last lines reach the middle.
    let spacer = if timed {
        (rows.viewport_bounds().size.height * 0.5).ceil()
    } else {
        px(fade_h)
    };
    let rows = {
        let (model, lyrics) = (model.clone(), lyrics.clone());
        let second = second_cue(m).map(str::to_owned);
        list(rows.clone(), move |item, _, _| {
            let index = item.checked_sub(1);
            let second = second.as_deref().filter(|_| index == current);
            render_lyric(&model, &lyrics, index, current, second, size, t)
                .unwrap_or_else(|| div().h(spacer).into_any_element())
        })
        .size_full()
    };
    let fade = |angle: f32| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .h(px(fade_h))
            .bg(gpui::linear_gradient(
                angle,
                gpui::linear_color_stop(t.window_bg, 0.),
                gpui::linear_color_stop(
                    Rgba {
                        a: 0.,
                        ..t.window_bg
                    },
                    1.,
                ),
            ))
    };
    let follow = {
        let model = model.downgrade();
        canvas(
            move |_, window, cx| {
                let Some(model) = model.upgrade() else { return };
                let shell = model.read(cx);
                if !shell.lyrics.browsing
                    && shell
                        .lyrics
                        .follow(shell.current_lyric_line(), Instant::now())
                {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_0()
    };
    lyrics_panel()
        .child(
            div()
                .id("audio-lyrics")
                .size_full()
                .when(timed && !state.placed.get(), |d| d.opacity(0.))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(rows),
        )
        .when(timed, |d| d.child(follow))
        .child(fade(180.).top_0())
        .child(fade(0.).bottom_0())
        .when(state.browsing, |d| {
            d.child(
                div().absolute().right_0().bottom_0().child(
                    Button::text(
                        "lyrics-follow",
                        m.ui_locale().pick("回到当前句", "Back to Current Line"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .stop_mouse_down(MouseButton::Left)
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.resume_lyrics(cx);
                    })),
                ),
            )
        })
}

fn lyrics_panel() -> Div {
    div()
        .relative()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_hidden()
}

fn render_lyric(
    model: &Entity<WindowShell>,
    lyrics: &Lyrics,
    index: Option<usize>,
    current: Option<usize>,
    second: Option<&str>,
    size: f32,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let index = index?;
    let row = div()
        .w_full()
        .text_size(px((15. * size).round()))
        .line_height(relative(1.5));
    Some(match lyrics {
        Lyrics::Timed(lines) => {
            let text = &lines.get(index)?.text;
            row.id(("lyric", index))
                .py(px(8. * size))
                .cursor_pointer()
                .map(|d| {
                    if current == Some(index) {
                        d.text_size(px((19. * size).round()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                    } else {
                        d.text_color(t.text_dim)
                            .hover(|d| d.text_color(t.text_muted))
                    }
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.seek_to_lyric(index, cx);
                }))
                .child(SharedString::from(
                    with_second(text, second).unwrap_or_else(|| "♪".into()),
                ))
                .into_any_element()
        }
        Lyrics::Plain(lines) => row
            .py(px(4. * size))
            .min_h(px(16. * size))
            .text_color(t.text_muted)
            .child(SharedString::from(lines.get(index)?.clone()))
            .into_any_element(),
    })
}

fn cover_caption(info: Info, bottom_clearance: f32, t: ThemeTokens) -> impl IntoElement {
    div()
        .absolute()
        .left(px(EDGE_PAD))
        .right(px(EDGE_PAD))
        .bottom(px(bottom_clearance + COVER_CAPTION_GAP))
        .flex()
        .justify_start()
        .child(
            div()
                .max_w(relative(0.94))
                .px(px(12.))
                .py(px(6.))
                .rounded(t.radius_md)
                .bg(t.overlay)
                .border_1()
                .border_color(t.line)
                .flex()
                .gap(px(8.))
                .items_center()
                .child(
                    ellipsis_text(info.title)
                        .max_w_full()
                        .text_size(t.text_md)
                        .text_color(t.text),
                )
                .children(info.artist.map(|artist| {
                    ellipsis_text(artist)
                        .max_w_full()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                })),
        )
}

fn subtitle_scale(m: &WindowShell) -> f32 {
    (m.settings().sub_scale as f32).clamp(0.75, 1.8)
}

/// One line at a time: over a full cover, or for tracks only mpv can read.
fn current_cue(m: &WindowShell) -> Option<SharedString> {
    let state = m.playback_view().state();
    let first = match m.visible_lyrics().map(|(text, _)| text.as_ref()) {
        Some(Lyrics::Timed(lines)) => m
            .current_lyric_line()
            .and_then(|line| Some(lines.get(line)?.text.as_str())),
        _ => state
            .subs_visible
            .then_some(state.current_sub_text.as_deref())
            .flatten(),
    };
    with_second(first.unwrap_or_default(), second_cue(m)).map(Into::into)
}

/// Current line of the second subtitle track when only mpv can read that track.
fn second_cue(m: &WindowShell) -> Option<&str> {
    let state = m.playback_view().state();
    m.second_track()
        .filter(|_| state.subs_visible && !m.lyrics.second_read)
        .and(state.secondary_sub_text.as_deref())
}

/// Puts the second line below the first. `None` when both are empty.
fn with_second(first: &str, second: Option<&str>) -> Option<String> {
    match (first.trim(), second.unwrap_or_default().trim()) {
        ("", "") => None,
        (line, "") | ("", line) => Some(line.to_owned()),
        (first, second) => Some([first, second].join("\n")),
    }
}

// Divide only the space left after laying out the wrapped cue. Audio has no
// lower letterbox, so positions above 100% stay above the controls.
fn cue_spacing(position: i64) -> (f32, f32) {
    let above = position.clamp(0, 100) as f32 / 100.;
    (above, 1. - above)
}

fn cue_bubble(
    m: &WindowShell,
    cue: Option<SharedString>,
    bottom: f32,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let (above, below) = cue_spacing(m.settings().sub_pos);
    Some(
        div()
            .id("audio-subtitle-cue")
            .absolute()
            .left(px(EDGE_PAD))
            .right(px(EDGE_PAD))
            .top(px(CUE_GAP))
            .bottom(px(bottom))
            .flex()
            .flex_col()
            .items_center()
            .overflow_hidden()
            .child(div().flex_grow(above))
            .child(
                div()
                    .max_w(relative(1.))
                    .px(px(14.))
                    .py(px(CUE_PAD))
                    .rounded(t.radius_md)
                    .bg(t.overlay)
                    .border_1()
                    .border_color(t.line)
                    .text_center()
                    .text_size(t.text_lg * subtitle_scale(m))
                    .line_height(relative(1.4))
                    .text_color(t.text)
                    .child(cue?),
            )
            .child(div().flex_grow(below))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_timed_text_tracks_are_read_in_full() {
        let source = |codec: &str, path: Option<&str>| {
            LyricsSource::of_track(&Track {
                id: 1,
                kind: TrackKind::Sub,
                title: String::new(),
                lang: String::new(),
                codec: codec.into(),
                selected: true,
                external: path.is_some(),
                external_path: path.map(Into::into),
                is_text_codec: true,
            })
        };
        let file = std::env::temp_dir().join("song.lrc");
        let path = file.to_str().unwrap();
        for codec in ["text", "subrip", "webvtt"] {
            assert_eq!(
                source(codec, Some(path)),
                Some(LyricsSource::File(file.clone()))
            );
        }
        for codec in ["ass", "sami", "microdvd", "hdmv_pgs_subtitle"] {
            assert_eq!(source(codec, Some(path)), None, "{codec}");
        }
        assert_eq!(
            source("subrip", Some("memory://line")),
            Some(LyricsSource::Inline("line".into()))
        );
        assert_eq!(
            source("text", Some("MeMoRy://歌词 https://example.com")),
            Some(LyricsSource::Inline("歌词 https://example.com".into()))
        );
        assert!(matches!(
            source("webvtt", Some("http://127.0.0.1:5000/a.vtt")),
            Some(LyricsSource::Served(_))
        ));
        assert_eq!(source("webvtt", Some("https://example.com/a.vtt")), None);
        assert_eq!(source("subrip", None), None);
    }

    #[test]
    fn second_track_joins_the_lyrics_or_follows_mpv() {
        let timed = |text: &str| Lyrics::parse(&format!("[00:01.00]{text}")).unwrap();
        let plain = Lyrics::parse("words").unwrap();
        assert!(matches!(plain, Lyrics::Plain(_)));
        assert_eq!(
            join_lyrics(Some(timed("a")), Some(timed("b"))),
            (Some(timed("a").with_translation(&timed("b"))), true)
        );
        assert_eq!(
            join_lyrics(Some(plain.clone()), Some(timed("b"))),
            (Some(timed("b")), true)
        );
        assert_eq!(join_lyrics(Some(plain.clone()), None), (Some(plain), false));
        assert_eq!(
            join_lyrics(None, Some(timed("b"))),
            (Some(timed("b")), true)
        );
        assert_eq!(join_lyrics(None, None), (None, false));

        assert_eq!(with_second("a", Some(" b ")).as_deref(), Some("a\nb"));
        assert_eq!(with_second("", Some("b")).as_deref(), Some("b"));
        assert_eq!(with_second("a", None).as_deref(), Some("a"));
        assert_eq!(with_second(" ", Some("")), None);
    }

    #[test]
    fn cue_tracks_the_available_height() {
        assert_eq!(cue_spacing(0), (0., 1.));
        assert_eq!(cue_spacing(50), (0.5, 0.5));
        assert_eq!(cue_spacing(100), (1., 0.));
        assert_eq!(cue_spacing(150), (1., 0.));
    }

    #[test]
    fn credit_line_omits_missing_and_duplicate_tags() {
        assert_eq!(credit(None, Some(" "), UiLocale::En), None);
        assert_eq!(
            credit(Some(" band "), Some("band"), UiLocale::En).as_deref(),
            Some("band")
        );
        assert_eq!(
            credit(Some(" A "), Some("B"), UiLocale::En).as_deref(),
            Some("A, B")
        );
        assert_eq!(
            credit(Some("甲"), Some("乙"), UiLocale::ZhHans).as_deref(),
            Some("甲，乙")
        );
    }

    #[test]
    fn layout_steps_with_the_area_and_never_outgrows_it() {
        let wide = Layout::new(860., 480., true, 1.);
        assert_eq!(
            (wide.scale, wide.side_by_side, wide.cover),
            (1., true, 280.)
        );
        let narrow = Layout::new(400., 560., true, 1.);
        assert_eq!((narrow.side_by_side, narrow.cover), (false, 72.));
        assert_eq!(Layout::new(400., 560., false, 1.).cover, 310.);
        assert_eq!(Layout::new(1280., 720., true, 1.).scale, 1.3);
        assert_eq!(Layout::new(1728., 1000., true, 1.).scale, 1.6);
        for width in [320., 480., 640., 900., 1200., 1920.] {
            for height in [230., 300., 420., 700., 1080.] {
                for scale in [0.85, 1., 1.5] {
                    let layout = Layout::new(width, height, false, scale);
                    let text = 66. * layout.scale;
                    assert!(
                        layout.cover + text <= height || layout.cover <= 72. * layout.scale,
                        "{width}x{height} at {scale}: {layout:?}"
                    );
                    assert!(layout.cover <= width);
                }
            }
        }
    }

    #[test]
    fn glide_reaches_the_line_without_overshooting() {
        let (mut offset, mut frames) = (0., 0);
        while offset != -120. {
            let next = glide(offset, -120., 1. / 60.);
            assert!((-120. ..offset).contains(&next));
            (offset, frames) = (next, frames + 1);
        }
        assert!((15..45).contains(&frames), "{frames}");
        // A stalled frame does not turn the motion into a jump.
        assert!(glide(0., -120., 3.) > -60.);
    }
}
