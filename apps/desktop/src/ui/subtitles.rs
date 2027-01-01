//! Per-window captions. A picker, background read or stale accessibility
//! callback cannot target a later file even if its path is identical.
mod commands;
mod drop_area;
mod layout;
mod panel;

use super::{Desktop, controls::command_button};
use crate::startup::Selection;
use gpui::{
    Context, Div, ExternalPaths, FocusHandle, FontWeight, PathPromptOptions, Role, SharedString,
    Task, Window, canvas, div, prelude::*, px, relative, rgb, rgba,
};
use iris_app::{Action, LoadId, Phase, SubtitleAction, SubtitleSlot};
use iris_media::{SubtitleSnapshot, SubtitleTrack};
use std::{cell::Cell, path::PathBuf, rc::Rc};

use SubtitleSlot::{Primary, Secondary};

pub(super) struct Subtitles {
    pub(super) settings: FocusHandle,
    pub(super) automatic: Option<SubtitleTrack>,
    pub(super) snapshot: SubtitleSnapshot,
    pub(super) visible: bool,
    pub(super) style: iris_media::SubtitleStyle,
    pub(super) secondary_sub_pos: u16,
    /// The embedded track that the show/hide command switched off.
    rested: Option<u32>,
    layout: layout::Layout,
    panel: Option<Rc<panel::Panel>>,
    reading: [Option<Task<()>>; 2],
    revision: [u64; 2],
    area: Rc<Cell<Option<drop_area::Area>>>,
}

impl Subtitles {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            settings: cx.focus_handle().tab_index(5).tab_stop(true),
            automatic: None,
            snapshot: SubtitleSnapshot::default(),
            visible: true,
            style: iris_media::SubtitleStyle::default(),
            secondary_sub_pos: iris_media::DEFAULT_SECONDARY_SUB_POS,
            rested: None,
            layout: layout::Layout::default(),
            panel: None,
            reading: [None, None],
            revision: [0, 0],
            area: Rc::default(),
        }
    }

    pub(super) fn apply_style(&mut self, style: iris_media::SubtitleStyle) {
        self.style = style;
    }

    pub(super) fn apply_secondary_sub_pos(&mut self, pos: u16) {
        self.secondary_sub_pos = pos.min(iris_media::MAX_SECONDARY_SUB_POS);
    }

    pub(super) fn has_any(&self) -> bool {
        !self.snapshot.tracks.is_empty()
            || !self.snapshot.embedded.is_empty()
            || self.snapshot.primary.is_some()
            || self.snapshot.secondary.is_some()
            || self.rested.is_some()
    }

    pub(super) fn is_shown(&self) -> bool {
        self.snapshot.embedded_selected.is_some()
            || (self.visible && self.snapshot.selected.iter().any(Option::is_some))
    }

    pub(super) fn clear(&mut self) {
        // A late paint of the retired video must not arm the next load.
        self.area = Rc::default();
        self.reading = [None, None];
        self.automatic = None;
        self.panel = None;
        self.snapshot = SubtitleSnapshot::default();
        self.visible = true;
        self.rested = None;
        self.layout = layout::Layout::default();
    }

    /// The words on screen now, wherever they come from.
    pub(super) fn shown_text(&self) -> Option<&str> {
        let shown = &self.snapshot;
        [&shown.primary, &shown.embedded_text, &shown.secondary]
            .into_iter()
            .flatten()
            .map(|text| &**text)
            .find(|text| self.visible && !text.trim().is_empty())
    }

    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(super) fn lyric_scale(&self) -> f32 {
        self.layout.scale()
    }

    pub(super) fn lyric_gap(&self) -> f32 {
        self.layout.spacing()
    }

    pub(super) fn follow_primary(&self) -> bool {
        self.layout.follow
    }
}

impl Desktop {
    pub(super) fn subtitle_owner(&self) -> Option<LoadId> {
        let id = self.media.as_ref()?.id();
        (self.player.is_current(id)
            && !self.player.state().still_image
            && matches!(
                self.player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            ))
        .then_some(id)
    }

    pub(super) fn observe_subtitles(
        &mut self,
        id: LoadId,
        snapshot: SubtitleSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subtitle_owner() != Some(id) {
            return;
        }
        let new_menu = self.subtitles.snapshot.embedded_revision != snapshot.embedded_revision;
        if new_menu {
            self.subtitles.rested = None;
        }
        if self.subtitles.snapshot.tracks != snapshot.tracks || new_menu {
            self.dismiss_subtitles(window, cx);
        }
        if self.subtitles.snapshot.selected != snapshot.selected
            && snapshot.selected.iter().any(Option::is_some)
        {
            self.subtitles.visible = true;
        }
        self.subtitles.snapshot = snapshot;
        // The session refuses controls before the first real observation.
        if let Some(track) = self.subtitles.automatic.take() {
            self.attach_subtitle(id, Primary, track, cx);
        }
    }

    pub(super) fn attach_subtitle(
        &mut self,
        id: LoadId,
        slot: SubtitleSlot,
        track: SubtitleTrack,
        cx: &mut Context<Self>,
    ) {
        if self.subtitle_owner() != Some(id) {
            return;
        }
        let Some(media) = &self.media else {
            return;
        };
        let accepted = self
            .player
            .submit(Action::Subtitle(SubtitleAction::Attach(slot)), |command| {
                media.send_subtitle(command, track).is_ok()
            });
        if !accepted {
            self.message = Some("字幕尚未载入，请稍后重试");
        }
        cx.notify();
    }

    // Measure the same content plane on video and on the audio card, even
    // with subtitles hidden. Header, input bar and controls are siblings.
    pub(super) fn subtitle_surface(&self) -> impl IntoElement + use<> {
        let area = self.subtitles.area.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let size = window.viewport_size();
                area.set(Some(drop_area::Area {
                    viewport: [size.width.into(), size.height.into()],
                    origin: [bounds.origin.x.into(), bounds.origin.y.into()],
                    size: [bounds.size.width.into(), bounds.size.height.into()],
                }));
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub(super) fn subtitle_drop(
        &mut self,
        files: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.modal_open() || self.choosing {
            return false;
        }
        let Some(path) = drop_area::first(files.paths()) else {
            return false;
        };
        let Some(id) = self.subtitle_owner() else {
            return self.player.phase() == Phase::Opening;
        };
        let size = window.viewport_size();
        let point = window.mouse_position();
        if let Some(area) = self.subtitles.area.get()
            && let Some(slot) = area.slot(
                [size.width.into(), size.height.into()],
                [point.x.into(), point.y.into()],
            )
        {
            self.read_subtitle(id, slot, path.to_owned(), window, cx);
        }
        // Outside the content plane, consume the gesture without replacing
        // the input list or reading any files.
        true
    }

    pub(super) fn choose_subtitle(
        &mut self,
        id: LoadId,
        slot: SubtitleSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subtitle_owner() != Some(id) || self.choosing || self.modal_open() {
            return;
        }
        self.choosing = true;
        let prompt = match (slot, self.show_lyrics()) {
            (Primary, true) => "加载主歌词",
            (Secondary, true) => "加载副歌词",
            (Primary, false) => "加载主字幕",
            (Secondary, false) => "加载副字幕",
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = picked.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.choosing = false;
                cx.notify();
                if view.subtitle_owner() != Some(id) {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        view.read_subtitle(id, slot, paths[0].clone(), window, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => view.message = Some("请选择一个本地字幕文件"),
                }
            });
        })
        .detach();
    }

    fn read_subtitle(
        &mut self,
        id: LoadId,
        slot: SubtitleSlot,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = usize::from(slot == Secondary);
        self.subtitles.revision[index] += 1;
        let revision = self.subtitles.revision[index];
        self.message = None;
        let read = cx
            .background_executor()
            .spawn(async move { Selection::subtitle_file(&path) });
        self.subtitles.reading[index] = Some(cx.spawn_in(window, async move |view, cx| {
            let result = read.await;
            let _ = view.update_in(cx, |view, _, cx| {
                if view.subtitle_owner() != Some(id) || view.subtitles.revision[index] != revision {
                    return;
                }
                match result {
                    Some(track) => view.attach_subtitle(id, slot, track, cx),
                    None => {
                        view.message = Some("无法载入字幕，请选择有效的 UTF-8 文本字幕");
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// The player draws embedded captions into the picture, so it has to move
    /// them above the controls itself.
    pub(super) fn lift_embedded_captions(&self, window: &Window) {
        let Some(media) = &self.media else { return };
        let [width, height] = self.tools.room(window);
        let stage_h = f64::from(height);
        let shown = self
            .video
            .layout()
            .and_then(|layout| layout.fit(width.into(), stage_h));
        media.lift_captions(shown.map_or(0, |(_, picture_h)| {
            covered_percent(self.floating_dock(window).into(), stage_h, picture_h)
        }));
    }

    pub(super) fn subtitle_lines(&self, window: &Window) -> Div {
        let layer = div().absolute().inset_0().child(self.subtitle_surface());
        let snapshot = &self.subtitles.snapshot;
        if !self.subtitles.visible || (snapshot.primary.is_none() && snapshot.secondary.is_none()) {
            return layer;
        }
        let layout = self.subtitles.layout;
        // Stay readable above the controls while they lie on the picture.
        let raised = self.floating_dock(window);
        let paired = snapshot.primary.is_some() && snapshot.secondary.is_some();
        let spacing = if paired { layout.spacing() } else { 0. };
        let limit = if paired { (1. - spacing) * 0.5 } else { 1. };
        let style = &self.subtitles.style;
        let bg_alpha = (u32::from(style.background_opacity.min(100)) * 255 + 50) / 100;
        let bg_color = rgba(bg_alpha);
        let custom_font = (!style.font.is_empty()).then(|| style.font.clone());
        let line =
            |id: &'static str, label: &'static str, text: &std::sync::Arc<str>, primary: bool| {
                let shadow = if style.shadow_offset > 0. {
                    let offset = style.shadow_offset.min(10.) as f32;
                    vec![gpui::BoxShadow {
                        color: rgba(0x000000cc).into(),
                        offset: gpui::point(px(offset), px(offset)),
                        blur_radius: px((style.border_size as f32).max(1.)),
                        spread_radius: px(0.),
                        inset: false,
                    }]
                } else {
                    Vec::new()
                };
                div()
                    .id(id)
                    .accessibility_id(id)
                    .role(Role::Status)
                    .aria_label(format!("{label} {text}"))
                    .max_w(relative(0.94))
                    .max_h(relative(limit))
                    .overflow_hidden()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(2.))
                    .text_center()
                    .when_some(custom_font.clone(), |d, family| d.font_family(family))
                    .when(primary, |d| d.font_weight(FontWeight::MEDIUM))
                    .text_size(px(layout.scale() * if primary { 22. } else { 18. }))
                    .text_color(rgb(if primary { 0xffffff } else { 0xffe3b7 }))
                    .bg(bg_color)
                    .when(!shadow.is_empty(), |d| d.shadow(shadow))
                    .child(SharedString::from(text.clone()))
            };
        let sec_pos = if !layout.follow {
            self.subtitles.secondary_sub_pos.min(100)
        } else {
            0
        };
        let top_pad = px(if self.message.is_some() { 56. } else { 16. });
        let bottom_pad = px(16. + raised);
        layer
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pt(top_pad)
            .pb(bottom_pad)
            .when_some(snapshot.secondary.as_ref(), |d, text| {
                let cue = line("secondary-cue", "副字幕", text, false);
                if sec_pos > 0 {
                    let frac = (f32::from(sec_pos) / 100.).clamp(0., 0.8);
                    d.child(
                        super::kit::vstack(0.)
                            .w_full()
                            .items_center()
                            .pt(relative(frac))
                            .child(cue),
                    )
                } else {
                    d.child(cue)
                }
            })
            .when(!layout.follow, |d| d.child(div().flex_1()))
            .when(spacing > 0., |d| {
                d.child(div().flex_none().h(relative(spacing)))
            })
            .when_some(snapshot.primary.as_ref(), |d, text| {
                d.child(line("primary-cue", "主字幕", text, true))
            })
    }
}

/// Share of a centered picture that lies under a dock at the lower edge.
fn covered_percent(dock: f64, stage: f64, picture: f64) -> u32 {
    if dock <= 0. || picture <= 0. {
        return 0;
    }
    let covered = dock - (stage - picture) * 0.5;
    (covered / picture * 100.).ceil().clamp(0., 100.) as u32
}

#[cfg(test)]
mod caption_tests {
    use super::covered_percent;

    #[test]
    fn embedded_captions_clear_only_the_covered_part_of_the_picture() {
        assert_eq!(covered_percent(0., 800., 800.), 0);
        assert_eq!(covered_percent(80., 800., 800.), 10);
        // Bars below the picture already hold part or all of the controls.
        assert_eq!(covered_percent(80., 800., 720.), 6);
        assert_eq!(covered_percent(80., 800., 600.), 0);
        assert_eq!(covered_percent(80., 0., 0.), 0);
    }
}
