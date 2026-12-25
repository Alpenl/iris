//! Window-local interaction and texture state for the audio page.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, ObjectFit, ParentElement,
    PathPromptOptions, RenderImage, Styled, StyledImage, Window, div, img, prelude::FluentBuilder,
    px,
};
use iris_core::audio_source::AudioLyricsState;
use iris_core::locale::UiLocale;
use iris_core::lyrics::{LyricsContent, LyricsSource, current_lyric_line};

use super::state::LiveImageSet;
use super::views::model_listener;
use super::{WindowShell, kit::Button, kit::ButtonSize, kit::ButtonVariant, kit::ellipsis_text};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

#[derive(Default)]
pub(in crate::ui) struct AudioPageUiState {
    cover: Option<Arc<RenderImage>>,
    desired_revision: Option<u64>,
    decoded_revision: Option<u64>,
    pending_revision: Option<u64>,
    cover_epoch: u64,
    cover_images_rev: u64,
    pub(in crate::ui) manual_lyrics_path: Option<PathBuf>,
    manual_lyrics_audio: Option<PathBuf>,
}

pub(in crate::ui) struct CoverDecodeRequest {
    pub revision: u64,
    pub epoch: u64,
    pub bytes: Arc<[u8]>,
}

impl AudioPageUiState {
    pub(in crate::ui) fn prepare_cover(
        &mut self,
        revision: Option<u64>,
        cover: Option<Arc<[u8]>>,
    ) -> Option<CoverDecodeRequest> {
        if self.desired_revision != revision {
            self.clear_cover();
            self.desired_revision = revision;
        }
        let revision = revision?;
        let Some(cover) = cover else {
            if self.decoded_revision != Some(revision) {
                self.clear_cover();
                self.decoded_revision = Some(revision);
            }
            return None;
        };
        if self.decoded_revision == Some(revision) || self.pending_revision == Some(revision) {
            return None;
        }
        if self.cover.is_some() {
            self.clear_cover();
        }
        self.pending_revision = Some(revision);
        Some(CoverDecodeRequest {
            revision,
            epoch: self.cover_epoch,
            bytes: cover,
        })
    }

    pub(in crate::ui) fn finish_cover(
        &mut self,
        revision: u64,
        epoch: u64,
        image: Option<Arc<RenderImage>>,
    ) -> bool {
        if self.desired_revision != Some(revision)
            || self.pending_revision != Some(revision)
            || self.cover_epoch != epoch
        {
            return false;
        }
        self.pending_revision = None;
        self.decoded_revision = Some(revision);
        if self.cover.is_some() || image.is_some() {
            self.cover = image;
            self.bump_images();
            return true;
        }
        false
    }

    pub(in crate::ui) fn clear_privacy(&mut self) {
        self.clear_cover();
        self.desired_revision = None;
        self.decoded_revision = None;
        self.pending_revision = None;
    }

    pub(in crate::ui) fn note_audio_path(&mut self, path: Option<&std::path::Path>) {
        if self.manual_lyrics_audio.as_deref() != path {
            self.manual_lyrics_path = None;
            self.manual_lyrics_audio = path.map(ToOwned::to_owned);
        }
    }

    pub(in crate::ui) fn cover(&self) -> Option<Arc<RenderImage>> {
        self.cover.clone()
    }

    fn clear_cover(&mut self) {
        self.cover_epoch = self.cover_epoch.wrapping_add(1);
        self.pending_revision = None;
        self.decoded_revision = None;
        if self.cover.take().is_some() {
            self.bump_images();
        }
    }

    fn bump_images(&mut self) {
        self.cover_images_rev = self.cover_images_rev.wrapping_add(1);
    }
}

impl LiveImageSet for AudioPageUiState {
    fn live_image_revision(&self) -> u64 {
        self.cover_images_rev
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        if let Some(cover) = &self.cover {
            f(cover);
        }
    }
}

impl WindowShell {
    pub(super) fn choose_audio_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(identity) = self.current_audio_identity() else {
            return;
        };
        let loc = self.ui_locale();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(loc.pick("选择本地歌词", "Choose Local Lyrics").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.current_audio_identity() != Some(identity) {
                    return;
                }
                if !path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("lrc"))
                {
                    this.show_toast(
                        this.ui_locale()
                            .pick("请选择 .lrc 歌词文件", "Choose an .lrc lyrics file"),
                        cx,
                    );
                    return;
                }
                this.submit_selected_audio_lyrics(path, cx);
            });
        })
        .detach();
    }

    fn current_audio_identity(&self) -> Option<(PathBuf, u64)> {
        let view = self.playback_view();
        Some((view.current()?.to_owned(), view.audio_source_generation()?))
    }

    fn submit_selected_audio_lyrics(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(audio_path) = self.playback_view().current().map(ToOwned::to_owned) else {
            return;
        };
        let Some(request) = self
            .app
            .playback_mut()
            .request_selected_audio_lyrics(path.clone())
        else {
            return;
        };
        self.audio_page.manual_lyrics_path = Some(path.clone());
        self.audio_page.manual_lyrics_audio = Some(audio_path);
        let work = cx.background_executor().spawn(async move {
            (
                request.ticket,
                iris_core::audio_source::read_selected_lyrics(&path),
            )
        });
        cx.spawn(async move |this, cx| {
            let (ticket, result) = work.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .app
                    .playback_mut()
                    .complete_selected_audio_lyrics(ticket, result)
                {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn retry_audio_lyrics(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.audio_page.manual_lyrics_path.clone() {
            self.submit_selected_audio_lyrics(path, cx);
        } else {
            self.retry_audio_presentation(cx);
        }
    }
}

fn lyrics_source_label(loc: UiLocale, source: &LyricsSource) -> String {
    let name = |path: &std::path::Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned()
    };
    match (loc, source) {
        (UiLocale::ZhHans, LyricsSource::Sidecar(path)) => {
            format!("同目录 LRC · {}", name(path))
        }
        (UiLocale::En, LyricsSource::Sidecar(path)) => {
            format!("Sidecar LRC · {}", name(path))
        }
        (UiLocale::ZhHans, LyricsSource::EmbeddedSynced) => "内嵌同步歌词".into(),
        (UiLocale::En, LyricsSource::EmbeddedSynced) => "Embedded synced lyrics".into(),
        (UiLocale::ZhHans, LyricsSource::EmbeddedUnsync) => "内嵌歌词".into(),
        (UiLocale::En, LyricsSource::EmbeddedUnsync) => "Embedded lyrics".into(),
        (UiLocale::ZhHans, LyricsSource::UserSelected(path)) => {
            format!("本地选择的歌词 · {}", name(path))
        }
        (UiLocale::En, LyricsSource::UserSelected(path)) => {
            format!("Selected local lyrics · {}", name(path))
        }
    }
}

fn render_cover(image: Option<Arc<RenderImage>>, size: f32, t: ThemeTokens) -> gpui::Div {
    let mut frame = div()
        .size(px(size))
        .flex_none()
        .rounded(t.radius_lg)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center();
    if let Some(image) = image {
        frame = frame.child(img(image).size_full().object_fit(ObjectFit::Contain));
    } else {
        frame = frame.child(super::kit::icon_px(
            Icon::Music,
            px((size * 0.28).max(22.)),
            t.accent,
        ));
    }
    frame
}

fn render_track_header(title: String, artists: String, album: String, t: ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4. * t.ui_scale))
        .child(
            ellipsis_text(title)
                .w_full()
                .text_center()
                .text_size(px(f32::from(t.text_lg) * 1.25))
                .text_color(t.text),
        )
        .when(!artists.is_empty(), |d| {
            d.child(
                ellipsis_text(artists)
                    .w_full()
                    .text_center()
                    .text_size(t.text_md)
                    .text_color(t.text_dim),
            )
        })
        .when(!album.is_empty(), |d| {
            d.child(
                ellipsis_text(album)
                    .w_full()
                    .text_center()
                    .text_size(t.text_sm)
                    .text_color(t.text_muted),
            )
        })
}

fn render_lyrics_actions(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    state: Option<&AudioLyricsState>,
    t: ThemeTokens,
) -> gpui::Div {
    let choose = || {
        Button::text(
            "audio-choose-lyrics",
            loc.pick("选择本地歌词", "Choose Local Lyrics"),
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, |this, _, _, cx| {
            this.choose_audio_lyrics(cx);
        }))
    };
    let mut row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(8. * t.ui_scale));
    match state {
        Some(AudioLyricsState::Loading) => {
            row = row.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("正在读取歌词…", "Reading lyrics…")),
            );
        }
        Some(AudioLyricsState::Failed) => {
            row = row
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("歌词读取失败", "Could not read lyrics")),
                )
                .child(
                    Button::text(
                        "audio-retry-lyrics",
                        loc.pick("重新读取", "Retry"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.retry_audio_lyrics(cx);
                    })),
                )
                .child(choose());
        }
        Some(AudioLyricsState::Missing) | None => {
            row = row.child(choose());
        }
        Some(AudioLyricsState::Ready(_)) => {}
    }
    row
}

fn render_lyrics_area(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    state: Option<&AudioLyricsState>,
    current_line: Option<&str>,
    privacy_mode: bool,
    t: ThemeTokens,
) -> gpui::Div {
    let scale = t.ui_scale;
    let slot_h = f32::from(t.text_lg) * 1.2 * 1.4;
    let mut area = div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6. * scale));
    if privacy_mode {
        return area.child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(loc.pick(
                    "隐私模式下不显示封面与歌词",
                    "Cover art and lyrics are hidden in Privacy Mode",
                )),
        );
    }
    let Some(lyrics) = state.and_then(|state| match state {
        AudioLyricsState::Ready(lyrics) => Some(lyrics),
        _ => None,
    }) else {
        return area.child(render_lyrics_actions(model, loc, state, t));
    };
    area = area.child(
        ellipsis_text(lyrics_source_label(loc, &lyrics.source))
            .w_full()
            .text_center()
            .text_size(t.text_xs)
            .text_color(t.text_muted),
    );
    if let Some(line) = current_line {
        return area.child(
            div()
                .w_full()
                .h(px(slot_h))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    ellipsis_text(line.to_owned())
                        .w_full()
                        .text_center()
                        .text_size(px(f32::from(t.text_lg) * 1.2))
                        .line_height(gpui::relative(1.4))
                        .text_color(t.text),
                ),
        );
    }
    let placeholder = matches!(lyrics.content, LyricsContent::Plain(_)).then(|| {
        div()
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(loc.pick("无同步歌词", "No synced lyrics"))
    });
    area.child(
        div()
            .w_full()
            .h(px(slot_h))
            .flex()
            .items_center()
            .justify_center()
            .children(placeholder),
    )
}

pub(in crate::ui) fn render_audio_page(
    model: &Entity<WindowShell>,
    window: &Window,
    bottom_clearance: f32,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let view = m.playback_view();
    let facts = view.audio_source_facts();
    let state = view.state();
    let current_ms = (state.time_pos.max(0.) * 1_000.).min(u64::MAX as f64) as u64;
    let scale = t.ui_scale;
    let title = facts
        .and_then(|facts| facts.presentation.title.clone())
        .or_else(|| {
            view.current()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
        })
        .or_else(|| view.current_title().map(str::to_owned))
        .unwrap_or_else(|| loc.pick("音频", "Audio").into());
    let artists = facts
        .map(|facts| facts.presentation.artists.join(" / "))
        .unwrap_or_default();
    let album = facts
        .and_then(|facts| facts.presentation.album.clone())
        .unwrap_or_default();
    let lyrics = facts.and_then(|facts| match &facts.lyrics {
        AudioLyricsState::Ready(lyrics) => Some(lyrics),
        _ => None,
    });
    let lyrics_state = facts.map(|facts| &facts.lyrics);
    let current_line = lyrics.and_then(|lyrics| current_lyric_line(&lyrics.content, current_ms));
    let privacy_mode = m.settings().privacy_mode;
    let cover = (!privacy_mode).then(|| m.audio_page.cover()).flatten();

    // One centered layout for every window size. Estimate the media area the same
    // way the info panel does, so the cover only takes space the page actually has.
    let vp = window.viewport_size();
    let pres = m.shell_presentation();
    let sidebar_w = m.docked_sidebar_width(f32::from(vp.width));
    let available_w = (f32::from(vp.width) - sidebar_w).max(0.);
    let docked_titlebar_h = if pres.titlebar == super::chrome::TitlebarState::Docked {
        f32::from(t.titlebar_h)
    } else {
        0.
    };
    let docked_dock_h = if pres.dock == super::chrome::DockState::Docked {
        m.effective_dock_height(t)
    } else {
        0.
    };
    let panels = m.panel_insets(
        f32::from(vp.width),
        (f32::from(vp.height) - docked_titlebar_h).max(0.),
    );
    let available_h = (f32::from(vp.height)
        - docked_titlebar_h
        - docked_dock_h
        - panels.top
        - panels.bottom
        - bottom_clearance)
        .max(0.);
    let pad = (28. * scale).max(18.);
    let top_pad = (22. * scale).max(16.);
    let content_w = (available_w - pad * 2.).max(0.);
    let header_h = f32::from(t.text_lg) * 1.25 * 1.4
        + f32::from(t.text_md) * 1.4
        + f32::from(t.text_sm) * 1.4
        + 8. * scale;
    let lyrics_h = f32::from(t.text_xs) * 1.4 + f32::from(t.text_lg) * 1.2 * 1.4 + 6. * scale;
    let reserved_h = top_pad * 2. + header_h + lyrics_h + 48. * scale;
    let cover_budget = (available_h - reserved_h).max(0.);
    let cover_size = (content_w * 0.68)
        .min(cover_budget)
        .min(720. * scale)
        .max(0.);

    div()
        .id("audio-page")
        .size_full()
        .overflow_hidden()
        .bg(t.window_bg)
        .px(px(pad))
        .pt(px(top_pad))
        .pb(px(top_pad))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(16. * scale))
        .child(render_track_header(title, artists, album, t))
        .child(render_cover(cover, cover_size, t))
        .child(render_lyrics_area(
            model,
            loc,
            lyrics_state,
            current_line,
            privacy_mode,
            t,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Arc<RenderImage> {
        Arc::new(RenderImage::new([image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]))
    }

    #[test]
    fn cover_decodes_once_per_revision_and_late_results_are_rejected() {
        let mut ui = AudioPageUiState::default();
        let bytes: Arc<[u8]> = Arc::from(&b"cover"[..]);
        let first = ui.prepare_cover(Some(1), Some(Arc::clone(&bytes))).unwrap();
        assert!(
            ui.prepare_cover(Some(1), Some(Arc::clone(&bytes)))
                .is_none()
        );
        assert!(ui.finish_cover(first.revision, first.epoch, Some(image())));
        assert!(ui.cover().is_some());
        assert!(
            ui.prepare_cover(Some(1), Some(Arc::clone(&bytes)))
                .is_none()
        );

        let second = ui.prepare_cover(Some(2), Some(Arc::clone(&bytes))).unwrap();
        assert!(ui.cover().is_none());
        assert!(!ui.finish_cover(first.revision, first.epoch, Some(image())));
        assert!(ui.finish_cover(second.revision, second.epoch, Some(image())));

        ui.clear_privacy();
        assert!(ui.cover().is_none());
        let regenerated = ui.prepare_cover(Some(2), Some(bytes)).unwrap();
        assert!(!ui.finish_cover(second.revision, second.epoch, Some(image())));
        assert!(ui.finish_cover(regenerated.revision, regenerated.epoch, Some(image())));
    }

    #[test]
    fn confirmed_missing_cover_is_not_retried_on_every_render() {
        let mut ui = AudioPageUiState::default();
        assert!(ui.prepare_cover(Some(7), None).is_none());
        assert!(ui.prepare_cover(Some(7), None).is_none());
        assert!(ui.cover().is_none());
    }
}
