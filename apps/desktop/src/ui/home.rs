//! The view before anything plays: the film the user left, with the frame it
//! stopped on, next to plain ways to open something else.
use super::{Desktop, ShortcutCommand, jump::format_clock, kit, startup};
use gpui::{
    Context, Div, FocusHandle, FontWeight, MouseButton, ObjectFit, RenderImage, SharedString,
    Stateful, Window, div, img, prelude::*, px, relative,
};
use iris_app::resume::Progress;
use iris_base::rt::CancelToken;
use kit::ThemeTokens;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const FEATURE: &str = "home-feature";
/// Twice the largest layout size, for high-density displays.
const FRAME: (u32, u32) = (880, 495);
const FEATURE_WIDTH: f32 = 440.;
const SIDE_WIDTH: f32 = 248.;
const GAP: f32 = 48.;
const MARGIN: f32 = 32.;
const OTHERS: usize = 3;

struct Item {
    title: String,
    path: PathBuf,
    progress: Progress,
    focus: FocusHandle,
}

/// The feature keeps its place while the frame decodes, and gives it up when
/// the file has no picture.
#[derive(Default)]
enum Still {
    #[default]
    Loading,
    Ready(Arc<RenderImage>),
    Missing,
}

#[derive(Default)]
pub(super) struct Home {
    items: Vec<Item>,
    still: Still,
    decode: Option<CancelToken>,
}

/// The extension tells nothing about the film. Sanitize bidi/control characters.
fn title(path: &Path) -> String {
    path.file_stem()
        .filter(|s| !s.is_empty())
        .or_else(|| path.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .replace(iris_base::text::is_control_or_bidi, "")
}

fn resume_progress_share(progress: Progress) -> (bool, f32) {
    let resumes = progress.effective();
    let total = progress.duration.as_secs_f32();
    let done = if resumes && total.is_finite() && total > 0. {
        (progress.position.as_secs_f32() / total).clamp(0., 1.)
    } else {
        0.
    };
    (resumes, done)
}

impl Desktop {
    pub(super) fn clear_recent_items(&mut self, cx: &mut Context<Self>) {
        if let Some(decode) = self.home.decode.take() {
            decode.cancel();
        }
        self.home.items.clear();
        if let Still::Ready(image) = std::mem::take(&mut self.home.still) {
            cx.drop_image(image, None);
        }
    }

    pub(super) fn refresh_recent_items(&mut self, cx: &mut Context<Self>) {
        if self.mode != startup::Mode::Normal
            || !self.local_preferences.resume_playback
            || self.reference.is_some()
        {
            self.clear_recent_items(cx);
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        let Ok(reply) = client.submit(|db| db.recent()) else {
            return;
        };
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(records)) = reply.recv().await else {
                return;
            };
            // A sleeping network volume may hold up the file checks.
            let found = cx
                .background_executor()
                .spawn(async move {
                    records
                        .into_iter()
                        .filter_map(|(path, record)| {
                            let progress = iris_app::resume::saved(&record?)?;
                            let path = PathBuf::from(path);
                            (path.is_absolute() && path.exists())
                                .then(|| (title(&path), path, progress))
                        })
                        .take(OTHERS + 1)
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                view.clear_recent_items(cx);
                if view.mode != startup::Mode::Normal || !view.local_preferences.resume_playback {
                    return;
                }
                view.home.items = found
                    .into_iter()
                    .map(|(title, path, progress)| Item {
                        title,
                        path,
                        progress,
                        focus: cx.focus_handle(),
                    })
                    .collect();
                view.load_still(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn load_still(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.home.items.first() else {
            return;
        };
        // The last frame of a finished file is usually black.
        let at = if item.progress.effective() {
            item.progress.position
        } else {
            item.progress.duration / 10
        };
        let path = item.path.clone();
        let stop = CancelToken::new();
        self.home.decode = Some(stop.clone());
        let worker = stop.clone();
        let decode = cx.background_executor().spawn(async move {
            let still = iris_media::resume_frame(&path, at, FRAME, &worker).ok()?;
            let pixels = image::RgbaImage::from_raw(still.width, still.height, still.bgra)?;
            Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
        });
        cx.spawn(async move |weak, cx| {
            let still = decode.await;
            let _ = weak.update(cx, |view, cx| {
                if stop.is_cancelled() {
                    return;
                }
                view.home.still = still.map_or(Still::Missing, Still::Ready);
                cx.notify();
            });
        })
        .detach();
    }

    /// Hover and focus fill past the column, so the text itself stays aligned
    /// with the headings and the frame.
    fn home_row(row: Stateful<Div>, t: ThemeTokens) -> Stateful<Div> {
        row.h(t.control_h_md)
            .mx(px(-8.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(16.))
            .rounded(t.r_sm)
            .text_size(t.text_md)
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .active(move |s| s.bg(t.selected))
            .focus_visible(move |s| s.bg(t.hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    fn home_note(text: impl Into<SharedString>, a: kit::Appearance, t: ThemeTokens) -> Div {
        div()
            .flex_none()
            .font_family(a.mono())
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(text.into())
    }

    fn home_entry<F>(
        id: &'static str,
        label: &'static str,
        key: Option<SharedString>,
        focus: &FocusHandle,
        a: kit::Appearance,
        cx: &Context<Self>,
        invoke: F,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    {
        let t = a.tokens();
        let button = kit::command_button(id, label, focus, cx, invoke);
        Self::home_row(button, t)
            .child(kit::ellipsis_text(label).flex_1())
            .when_some(key, |row, key| row.child(Self::home_note(key, a, t)))
    }

    fn home_entries(&self, a: kit::Appearance, _t: ThemeTokens, cx: &Context<Self>) -> Div {
        let normal = self.mode == startup::Mode::Normal;
        div()
            .flex()
            .flex_col()
            .child(Self::home_entry(
                "open",
                a.label("打开文件", "Open file"),
                self.key_hint(ShortcutCommand::OpenFile),
                &self.open_focus,
                a,
                cx,
                |view, window, cx| view.activate_open(false, window, cx),
            ))
            .child(Self::home_entry(
                "empty-open-folder",
                a.label("打开文件夹", "Open folder"),
                self.key_hint(ShortcutCommand::OpenFolder),
                &self.empty_folder_focus,
                a,
                cx,
                |view, window, cx| view.activate_open(true, window, cx),
            ))
            .when(normal, |rows| {
                rows.child(Self::home_entry(
                    "empty-manage-sources",
                    a.label("管理来源", "Manage sources"),
                    None,
                    &self.empty_sources_focus,
                    a,
                    cx,
                    Self::begin_sources,
                ))
            })
            .child(Self::home_entry(
                "empty-palette",
                a.label("命令面板", "Command palette"),
                self.key_hint(ShortcutCommand::OpenPalette),
                &self.empty_palette_focus,
                a,
                cx,
                Self::begin_palette,
            ))
    }

    fn open_recent(
        path: PathBuf,
    ) -> impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static {
        move |view, window, cx| {
            view.prepare_inputs(startup::Selection::Paths(vec![path.clone()]), window, cx);
        }
    }

    fn home_feature(
        &self,
        item: &Item,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Progress {
            position, duration, ..
        } = item.progress;
        let (resumes, done) = resume_progress_share(item.progress);
        let action = if resumes {
            a.label("继续播放", "Resume")
        } else {
            a.label("重新播放", "Play again")
        };
        let time = if resumes {
            format!("{} / {}", format_clock(position), format_clock(duration))
        } else {
            format_clock(duration)
        };
        let picture = match &self.home.still {
            Still::Missing => None,
            Still::Loading => Some(None),
            Still::Ready(image) => Some(Some(image.clone())),
        };
        kit::command_button(
            "home-feature",
            format!("{action} {}", item.title),
            &item.focus,
            cx,
            Self::open_recent(item.path.clone()),
        )
        .group(FEATURE)
        .flex()
        .flex_col()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when_some(picture, |card, image| {
            card.child(
                div()
                    .w_full()
                    .aspect_ratio(16. / 9.)
                    .mb(px(16.))
                    .rounded(t.r_lg)
                    .overflow_hidden()
                    .bg(t.surface)
                    .when_some(image, |frame, image| {
                        frame.child(
                            img(image)
                                .size_full()
                                .rounded(t.r_lg)
                                .object_fit(ObjectFit::Cover),
                        )
                    }),
            )
        })
        .child(
            kit::ellipsis_text_lines(item.title.clone(), 2)
                .text_size(px((22. * t.ui_scale).round()))
                .line_height(relative(1.3))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text),
        )
        .child(
            div()
                .mt(px(12.))
                .w_full()
                .h(px(2.))
                .bg(t.track)
                .child(div().h_full().w(relative(done)).bg(t.accent)),
        )
        .child(
            div()
                .mt(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.accent)
                        .group_hover(FEATURE, |s| s.underline())
                        .child(action),
                )
                .child(Self::home_note(time, a, t).text_color(t.text_muted)),
        )
    }

    /// The first visit has no film to show, so the same place says what to do.
    fn home_welcome(a: kit::Appearance, t: ThemeTokens) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px((32. * t.ui_scale).round()))
                    .line_height(relative(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(a.label("把影片拖到这里", "Drop a film here")),
            )
            .child(
                div()
                    .text_size(t.text_md)
                    .text_color(t.text_muted)
                    .child(a.label(
                        "音频、照片和整个文件夹也可以",
                        "Audio, photos and whole folders work too",
                    )),
            )
    }

    fn home_mode_note(&self, a: kit::Appearance, t: ThemeTokens) -> Option<Div> {
        let (dot, note) = match self.mode {
            startup::Mode::Safe => (
                t.danger,
                a.label(
                    "安全模式：仅播放本地媒体，插件与第三方主题已禁用",
                    "Safe mode: local playback only; plugins and third-party themes are off",
                ),
            ),
            startup::Mode::Private => (
                t.accent,
                a.label(
                    "隐私窗口：不写入播放历史、进度或本机诊断",
                    "Private window: history, progress and local diagnostics are not saved",
                ),
            ),
            _ => return None,
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(div().flex_none().size(px(6.)).rounded(t.r_pill).bg(dot))
                .child(note),
        )
    }

    pub(super) fn render_home(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let feature = self.home.items.first();
        let others = self.home.items.get(1..).unwrap_or_default();
        let scaled = |width: f32| px((width * t.ui_scale).round());
        // Side by side, the feature takes the slack. Stacked, both columns share one width.
        let mut main = div()
            .flex_1()
            .min_w(scaled(300.))
            .max_w(scaled(FEATURE_WIDTH))
            .map(|main| match feature {
                Some(item) => main.child(self.home_feature(item, a, t, cx)),
                None => main.child(Self::home_welcome(a, t)),
            })
            .children(self.home_mode_note(a, t).map(|note| note.mt(px(24.))));
        main.style().flex_grow = Some(1000.);
        let side = div()
            .flex_1()
            .min_w(scaled(SIDE_WIDTH))
            .max_w(scaled(FEATURE_WIDTH))
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(self.home_entries(a, t, cx))
            .when(!others.is_empty(), |side| {
                side.child(
                    div()
                        .id("home-recent")
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .pb(px(4.))
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(a.label("最近播放", "Recent")),
                        )
                        .children(others.iter().enumerate().map(|(index, item)| {
                            let button = kit::command_button(
                                SharedString::from(format!("home-recent-{index}")),
                                item.title.clone(),
                                &item.focus,
                                cx,
                                Self::open_recent(item.path.clone()),
                            );
                            let time = if item.progress.effective() {
                                item.progress.position
                            } else {
                                item.progress.duration
                            };
                            Self::home_row(button, t)
                                .child(kit::ellipsis_text(item.title.clone()).flex_1())
                                .child(Self::home_note(format_clock(time), a, t))
                        })),
                )
            });
        div()
            .id("empty-state-scroll")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .max_w(scaled(FEATURE_WIDTH + SIDE_WIDTH) + px(GAP + 2. * MARGIN))
                    .flex_none()
                    .m_auto()
                    .p(px(MARGIN))
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_x(px(GAP))
                    .gap_y(px(32.))
                    .child(main)
                    .child(side),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn zero_duration_progress_never_produces_nan_and_titles_strip_bidi_overrides() {
        let mk = |pos, dur| Progress {
            position: Duration::from_secs(pos),
            duration: Duration::from_secs(dur),
            watched: Default::default(),
        };
        let (_, share_zero) = resume_progress_share(mk(15, 0));
        assert!(share_zero.is_finite() && share_zero == 0.);
        let (resumes, share_half) = resume_progress_share(mk(45, 90));
        assert!(resumes && (share_half - 0.5).abs() < 1e-5);
        assert_eq!(title(Path::new("/movies/spoof\u{202e}4pm.mkv")), "spoof4pm");
        assert_eq!(title(Path::new("/movies/.hidden")), ".hidden");
    }
}
