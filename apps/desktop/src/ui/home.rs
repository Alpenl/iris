//! The view before anything plays: the film the user left fills the picture
//! area with the frame it stopped on, and the column lists the ones before it.
use super::{Desktop, ShortcutCommand, jump::format_clock, kit, startup};
use gpui::{
    Context, Div, FocusHandle, MouseButton, ObjectFit, RenderImage, SharedString, Stateful,
    TextAlign, Window, div, img, linear_color_stop, linear_gradient, prelude::*, px, relative, rgb,
    rgba,
};
use iris_app::resume::{MediaKey, Progress};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use iris_data::{db::Recent, library::LibraryIndex};
use kit::{Glyph, ThemeTokens};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// The frame covers the picture area. The largest windows enlarge it a little.
const FRAME: (u32, u32) = (1920, 1080);
/// Twice the layout size, for high-density displays.
const SMALL: (u32, u32) = (232, 132);
const RECENT: usize = 12;
const MARGIN: f32 = 40.;

struct Item {
    title: String,
    path: PathBuf,
    stamp: FileStamp,
    progress: Option<Progress>,
    still: Still,
    focus: FocusHandle,
}

/// The frame a file stopped on. A file without a picture has none.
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
    /// The button that goes on with the first item.
    resume: Option<FocusHandle>,
    /// One lifetime for a history read, file checks, frames and their buttons.
    request: CancelToken,
    /// Active background `iris_media::resume_frame` tasks awaiting libmpv exit.
    drains: Vec<async_channel::Receiver<()>>,
}

impl Home {
    fn reset(&mut self) -> Vec<Item> {
        self.request.cancel();
        self.request = CancelToken::new();
        self.resume = None;
        self.drains.retain(|rx| !rx.is_closed());
        std::mem::take(&mut self.items)
    }

    pub(super) fn take_drains(&mut self) -> Vec<async_channel::Receiver<()>> {
        self.request.cancel();
        self.drains.drain(..).filter(|rx| !rx.is_closed()).collect()
    }
}

fn recent_items_allowed(
    mode: startup::Mode,
    resume_playback: bool,
    is_reference: bool,
    phase: iris_app::Phase,
) -> bool {
    mode == startup::Mode::Normal
        && resume_playback
        && !is_reference
        && phase != iris_app::Phase::Closed
}

impl Drop for Home {
    fn drop(&mut self) {
        self.request.cancel();
    }
}

/// The extension tells nothing about the film. Sanitize bidi/control characters.
pub(super) fn title(path: &Path) -> String {
    let stem = path
        .file_stem()
        .filter(|s| !s.is_empty())
        .or_else(|| path.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .replace(iris_base::text::is_control_or_bidi, "");
    if !stem.trim().is_empty() || path.file_name().is_none() {
        return stem;
    }
    // A name made entirely of stripped characters still needs a spoken label.
    let name = startup::file_title(path);
    if name.trim().is_empty() {
        "�".into()
    } else {
        name
    }
}

fn recent_item(
    (media, record): (MediaKey, Recent),
) -> Option<(String, PathBuf, Option<Progress>, FileStamp)> {
    let path = Path::new(&record.path);
    if !path.is_absolute() {
        return None;
    }
    let stamp = FileStamp::read(path).ok()??;
    if !record.matches(media, stamp) || !crate::library::matches_file(path, stamp) {
        return None;
    }
    // Clearing playback positions leaves the list intact. A corrupt record
    // is not evidence of an intentional reset.
    let progress = match &record.progress {
        Some(bytes) => Some(iris_app::resume::saved(bytes)?),
        None => None,
    };
    Some((title(path), path.to_owned(), progress, stamp))
}

/// A queued decode may start long after the history query. Check on both
/// sides so replacing the file during a decode also discards that result.
fn with_recent_file<T>(
    path: &Path,
    stamp: FileStamp,
    stop: &CancelToken,
    read: impl FnOnce() -> T,
) -> Option<T> {
    let current = || !stop.is_cancelled() && FileStamp::verify(path, Some(&stamp)).is_ok();
    if !current() {
        return None;
    }
    let value = read();
    current().then_some(value)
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
    pub(super) fn shown_title(&self) -> String {
        if self.source_playback.is_some() {
            self.title.clone()
        } else {
            title(Path::new(&self.title))
        }
    }

    pub(super) fn clear_recent_items(&mut self, cx: &mut Context<Self>) {
        let items = self.home.reset();
        if !items.is_empty() {
            cx.notify();
        }
        for item in items {
            if let Still::Ready(image) = item.still {
                cx.drop_image(image, None);
            }
        }
    }

    pub(super) fn shows_recent_items(&self) -> bool {
        recent_items_allowed(
            self.mode,
            self.local_preferences.resume_playback,
            self.reference.is_some(),
            self.player.phase(),
        )
    }

    pub(super) fn refresh_recent_items(&mut self, cx: &mut Context<Self>) {
        // A new request supersedes even a slow lookup that has not reached
        // the decoder yet. Invalidate its buttons before waiting for the DB.
        self.clear_recent_items(cx);
        if !self.shows_recent_items() {
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        let Ok(reply) = client.submit(|db| LibraryIndex::recent(db)) else {
            return;
        };
        let stop = self.home.request.clone();
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(records)) = reply.recv().await else {
                return;
            };
            // A sleeping network volume may hold up the file checks.
            let scan = stop.clone();
            let found = cx
                .background_executor()
                .spawn(async move {
                    records
                        .into_iter()
                        .take_while(|_| !scan.is_cancelled())
                        .filter_map(recent_item)
                        .take(RECENT)
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                if stop.is_cancelled() || !view.shows_recent_items() || found.is_empty() {
                    return;
                }
                view.home.items = found
                    .into_iter()
                    .map(|(title, path, progress, stamp)| Item {
                        title,
                        path,
                        stamp,
                        progress,
                        still: if progress.is_some() {
                            Still::Loading
                        } else {
                            Still::Missing
                        },
                        focus: cx.focus_handle().tab_index(0).tab_stop(true),
                    })
                    .collect();
                view.home.resume = Some(cx.focus_handle().tab_index(0).tab_stop(true));
                view.load_stills(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// One file after another, so that a slow disk reads for one at a time.
    fn load_stills(&mut self, cx: &mut Context<Self>) {
        let frames: Vec<_> = (self.home.items.iter().enumerate())
            .filter_map(|(index, item)| {
                let progress = item.progress?;
                // The last frame of a finished file is usually black.
                let at = if progress.effective() {
                    progress.position
                } else {
                    progress.duration / 10
                };
                let size = if index == 0 { FRAME } else { SMALL };
                Some((index, item.path.clone(), item.stamp, at, size))
            })
            .collect();
        if frames.is_empty() {
            return;
        }
        let stop = self.home.request.clone();
        cx.spawn(async move |weak, cx| {
            for (index, path, stamp, at, size) in frames {
                if stop.is_cancelled() {
                    return;
                }
                let (done_tx, done_rx) = async_channel::bounded::<()>(1);
                let registered = weak.update(cx, |view, _| {
                    if stop.is_cancelled() || !view.shows_recent_items() {
                        return false;
                    }
                    view.home.drains.retain(|rx| !rx.is_closed());
                    view.home.drains.push(done_rx);
                    true
                });
                if !registered.unwrap_or(false) {
                    return;
                }
                let worker = stop.clone();
                let decode = cx.background_executor().spawn(async move {
                    let _done = done_tx;
                    with_recent_file(&path, stamp, &worker, || {
                        let still = iris_media::resume_frame(&path, at, size, &worker).ok()?;
                        let pixels =
                            image::RgbaImage::from_raw(still.width, still.height, still.bgra)?;
                        Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
                    })
                });
                let still = decode.await;
                let live = weak.update(cx, |view, cx| {
                    view.home.drains.retain(|rx| !rx.is_closed());
                    if stop.is_cancelled() || !view.shows_recent_items() {
                        return false;
                    }
                    let Some(still) = still else {
                        view.refresh_recent_items(cx);
                        return false;
                    };
                    if let Some(item) = view.home.items.get_mut(index) {
                        item.still = still.map_or(Still::Missing, Still::Ready);
                    }
                    cx.notify();
                    true
                });
                if !live.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn open_recent(
        &self,
        path: PathBuf,
        stamp: FileStamp,
    ) -> impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static + use<> {
        let stop = self.home.request.clone();
        move |view, window, cx| {
            if stop.is_cancelled()
                || !view.shows_recent_items()
                || !view.at_home()
                || view.modal_open()
                || view.choosing
            {
                return;
            }
            let request = view.inputs.request();
            let path = path.clone();
            let stop = stop.clone();
            let check = stop.clone();
            let work = cx.background_executor().spawn(async move {
                if check.is_cancelled() {
                    None
                } else {
                    crate::library::verified_batch(path, stamp)
                }
            });
            cx.spawn_in(window, async move |view, cx| {
                let selection = work.await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if stop.is_cancelled()
                        || !view.shows_recent_items()
                        || !view.inputs.current(request)
                        || !view.at_home()
                        || view.modal_open()
                        || view.choosing
                    {
                        return;
                    }
                    if let Some(batch) = selection {
                        view.accept_inputs(batch, window, cx);
                    } else {
                        view.refresh_recent_items(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Opens the search over everything the app can do.
    pub(super) fn home_search(&self, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let t = a.tokens();
        let label = a.label("搜索", "Search");
        let key = self.key_hint(ShortcutCommand::OpenPalette);
        let button = kit::command_button(
            "home-search",
            label,
            &self.home_search_focus,
            cx,
            Self::begin_palette,
        );
        kit::style_round_button(button, Glyph::Search, t).tooltip(kit::tooltip_view(t, label, key))
    }

    fn home_feature(
        &self,
        item: &Item,
        focus: &FocusHandle,
        a: kit::Appearance,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Div {
        let t = a.tokens();
        let (action, line) = match item.progress {
            None => (a.label("播放", "Play"), None),
            Some(p) if p.effective() => {
                let left = time_left(p.duration.saturating_sub(p.position), a);
                let at = format_clock(p.position);
                (
                    a.label("继续播放", "Resume"),
                    Some(if a.english() {
                        format!("Stopped at {at}, {left}")
                    } else {
                        format!("上次看到 {at}，{left}")
                    }),
                )
            }
            Some(p) => (
                a.label("重新播放", "Play again"),
                Some(format!(
                    "{} · {}",
                    a.label("已看完", "Finished"),
                    format_clock(p.duration)
                )),
            ),
        };
        let size = if narrow { 26. } else { 40. };
        let height = px((40. * t.ui_scale.max(1.)).round());
        let button = kit::command_button(
            "home-feature",
            format!("{action} {}", item.title),
            focus,
            cx,
            self.open_recent(item.path.clone(), item.stamp),
        )
        .flex_none()
        .h(height)
        .pl(px(16.))
        .pr(px(20.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(height / 2.)
        .border_2()
        .border_color(rgba(0))
        .bg(rgb(0xffffff))
        .text_size(t.text_lg)
        .map(|el| kit::strong(el, a))
        .text_color(rgb(0x0f1419))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0xe6e8ea)))
        .focus_visible(move |s| s.border_color(t.accent))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(kit::icons::render_px(Glyph::Play, px(16.), rgb(0x0f1419)))
        .child(action);
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .child(
                kit::ellipsis_text_lines(item.title.clone(), 2)
                    .max_w_full()
                    .text_size(px((size * t.ui_scale).round()))
                    .line_height(relative(1.25))
                    .map(|el| kit::strong(el, a)),
            )
            .when_some(line, |v, line| {
                v.child(
                    div()
                        .mt(px(8.))
                        .text_size(t.text_lg)
                        .text_color(rgba(0xffffffc7))
                        .child(line),
                )
            })
            .child(button.mt(px(20.)))
    }

    /// The first visit has no film to show, so the same place says what to do.
    fn home_welcome(a: kit::Appearance, t: ThemeTokens) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .text_align(TextAlign::Center)
            .gap(px(12.))
            .child(
                div()
                    .text_size(px((32. * t.ui_scale).round()))
                    .line_height(relative(1.25))
                    .map(|el| kit::strong(el, a))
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

    /// The picture area while nothing is played.
    pub(super) fn render_home(
        &self,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let t = a.tokens();
        let note = self.home_mode_note(a, t);
        let whole = div().absolute().inset_0().flex().flex_col();
        let feature = self.home.items.first().zip(self.home.resume.as_ref());
        let Some((item, focus)) = feature else {
            return whole
                .items_center()
                .justify_center()
                .p(px(MARGIN))
                .gap(px(24.))
                .child(Self::home_welcome(a, t))
                .children(note);
        };
        let frame = match &item.still {
            Still::Ready(image) => Some(image.clone()),
            _ => None,
        };
        let shade = |from: u32, at: f32, to: u32, until: f32| {
            linear_gradient(
                180.,
                linear_color_stop(rgba(from), at),
                linear_color_stop(rgba(to), until),
            )
        };
        whole
            .when_some(frame, |v, image| {
                v.child(
                    img(image)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(shade(0x00000000, 0.3, 0x000000b8, 1.)),
                )
            })
            .justify_end()
            .p(px(MARGIN))
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .children(note)
                    .child(self.home_feature(
                        item,
                        focus,
                        a,
                        self.tools.room(window)[0] < 640.,
                        cx,
                    )),
            )
    }

    /// The same files as a list in the column.
    pub(super) fn home_recent(&self, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let list = div()
            .id("home-recent")
            .flex_1()
            .min_h_0()
            .w_full()
            .px(px(12.))
            .overflow_y_scroll();
        if self.home.items.is_empty() {
            let kept = self.mode == startup::Mode::Normal && self.local_preferences.resume_playback;
            return list.when(kept, |list| {
                list.px(px(20.)).pt(px(4.)).child(
                    div()
                        .text_size(t.text_lg)
                        .line_height(px(24. * scale))
                        .text_color(t.text_dim)
                        .child(a.label(
                            "看过的影片会列在这里。",
                            "Films you have watched are listed here.",
                        )),
                )
            });
        }
        list.children(self.home.items.iter().enumerate().map(|(index, item)| {
            let (resumes, share) = item.progress.map(resume_progress_share).unwrap_or_default();
            let time = item.progress.map(|p| {
                if resumes {
                    format!(
                        "{} / {}",
                        format_clock(p.position),
                        format_clock(p.duration)
                    )
                } else {
                    format_clock(p.duration)
                }
            });
            let art = div()
                .relative()
                .flex_none()
                .w(px(116.))
                .h(px(66.))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(t.hover)
                .flex()
                .items_center()
                .justify_center()
                .map(|art| match &item.still {
                    Still::Ready(image) => art.child(
                        img(image.clone())
                            .size_full()
                            .rounded(px(10.))
                            .object_fit(ObjectFit::Cover),
                    ),
                    Still::Missing => {
                        art.child(kit::icons::render_px(Glyph::Music, px(20.), t.text_dim))
                    }
                    Still::Loading => art,
                })
                .when(resumes, |art| {
                    art.child(
                        div()
                            .absolute()
                            .left_0()
                            .bottom_0()
                            .h(px(3.))
                            .w(relative(share))
                            .bg(t.accent),
                    )
                });
            kit::command_button(
                SharedString::from(format!("home-recent-{index}")),
                item.title.clone(),
                &item.focus,
                cx,
                self.open_recent(item.path.clone(), item.stamp),
            )
            .w_full()
            .h(px(80.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(14.))
            .rounded(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .active(move |s| s.bg(t.selected))
            .focus_visible(move |s| s.bg(t.hover))
            .child(art)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        kit::ellipsis_text_lines(item.title.clone(), 2)
                            .text_size(t.text_lg)
                            .line_height(px(22. * scale))
                            .text_color(t.text)
                            .when(index == 0, |el| kit::strong(el, a)),
                    )
                    .when_some(time, |v, time| {
                        v.child(
                            div()
                                .text_size(t.text_md)
                                .line_height(px(20. * scale))
                                .text_color(if index == 0 { t.accent } else { t.text_dim })
                                .child(time),
                        )
                    }),
            )
        }))
    }
}

/// What is left of a film, in the words one would use.
fn time_left(left: Duration, a: kit::Appearance) -> String {
    let minutes = left.as_secs() / 60;
    let (hours, rest) = (minutes / 60, minutes % 60);
    if a.english() {
        match (hours, rest) {
            (0, 0) => "less than a minute left".to_owned(),
            (0, rest) => format!("{rest} min left"),
            (hours, 0) => format!("{hours} h left"),
            (hours, rest) => format!("{hours} h {rest} min left"),
        }
    } else {
        match (hours, rest) {
            (0, 0) => "还剩不到 1 分钟".to_owned(),
            (0, rest) => format!("还剩 {rest} 分钟"),
            (hours, 0) => format!("还剩 {hours} 小时"),
            (hours, rest) => format!("还剩 {hours} 小时 {rest} 分"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_home_window_cancels_its_outstanding_work() {
        let home = Home::default();
        let job = home.request.clone();
        drop(home);
        assert!(job.is_cancelled());
    }

    #[test]
    fn clearing_a_list_rejects_a_late_read_even_after_resume_is_reenabled() {
        let mut home = Home::default();
        let slow = home.request.clone();
        let other_window = Home::default();
        home.reset();
        let fresh = home.request.clone();
        assert!(slow.is_cancelled());
        assert!(!fresh.is_cancelled());
        assert!(!other_window.request.is_cancelled());
    }

    #[test]
    fn clearing_progress_keeps_the_name_without_a_resume_time_or_frame() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().canonicalize().unwrap().join("A film.mp4");
        std::fs::write(&file, b"film").unwrap();
        let stamp = FileStamp::follow(&file).unwrap();
        let path = file.to_str().unwrap().to_owned();
        let key = MediaKey::loose(iris_app::resume::ProfileId(1), &path, stamp.revision_key());
        let make = |path, progress| {
            (
                key,
                Recent {
                    media: iris_app::resume::progress_key(key)
                        .strip_prefix("progress/")
                        .unwrap()
                        .to_owned(),
                    path,
                    progress,
                    version: iris_base::text::hex_encode(&stamp.revision_key()),
                },
            )
        };
        let (name, found, progress, version) = recent_item(make(path.clone(), None)).unwrap();
        assert_eq!(
            (name.as_str(), found, progress, version),
            ("A film", file, None, stamp)
        );
        assert!(recent_item(make(path, Some(vec![1, 7]))).is_none());
        assert!(recent_item(make(dir.path().to_str().unwrap().into(), None)).is_none());
        assert!(recent_item(make("relative.mp4".into(), None)).is_none());
    }

    fn save_film(db: &mut iris_data::db::Database<'_>, path: &Path, indexed: bool) -> MediaKey {
        use iris_data::{
            db::{Change, Collection, RecentFile},
            library::VerifiedFile,
        };
        let version = FileStamp::follow(path).unwrap().revision_key();
        let media = if indexed {
            let cancel = CancelToken::new();
            let verified = VerifiedFile::read(path.to_owned(), &cancel).unwrap();
            LibraryIndex::open(db)
                .unwrap()
                .add(db, verified, &cancel)
                .unwrap()
        } else {
            MediaKey::loose(
                iris_app::resume::ProfileId(db.profile_id()),
                path.to_str().unwrap(),
                version,
            )
        };
        let mut bytes = [0_u8; 153];
        bytes[0] = 1;
        bytes[1..9].copy_from_slice(&137u64.to_le_bytes());
        bytes[13..21].copy_from_slice(&900u64.to_le_bytes());
        let position = Change {
            collection: Collection::Progress,
            key: &iris_app::resume::progress_key(media),
            expected: None,
            value: &bytes,
        };
        let recent = RecentFile {
            path: path.to_str().unwrap(),
            version,
            time: 123,
        };
        db.commit_progress(db.session_id(), position, Some(recent), || Ok(()))
            .unwrap();
        media
    }

    #[test]
    fn same_length_replacement_cannot_supply_a_recent_frame_or_resume_position_after_restart() {
        use iris_data::{Profile, ProfileMode, db::Database};
        use std::fs::{self, File, FileTimes};
        for indexed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
            let path = root.join("film.mp4");
            let replacement = root.join("replacement.mp4");
            fs::write(&path, b"cut-A").unwrap();
            fs::write(&replacement, b"cut-B").unwrap();
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            File::options()
                .write(true)
                .open(&replacement)
                .unwrap()
                .set_times(FileTimes::new().set_modified(time))
                .unwrap();
            let mut db = Database::open(&profile).unwrap();
            let media = save_film(&mut db, &path, indexed);
            let revision = db.revision().unwrap();
            let mut records = LibraryIndex::recent(&db).unwrap();
            assert_eq!(records.len(), 1);
            let (_, _, progress, stamp) = recent_item(records.pop().unwrap()).unwrap();
            assert_eq!(progress.unwrap().position.as_secs(), 137);
            let delayed = LibraryIndex::recent(&db).unwrap().pop().unwrap();
            let stop = CancelToken::new();
            assert_eq!(
                with_recent_file(&path, stamp, &stop, || {
                    fs::rename(&path, root.join("original.mp4")).unwrap();
                    fs::rename(&replacement, &path).unwrap();
                    42
                }),
                None
            );
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);
            assert!(recent_item(delayed).is_none());
            assert!(
                with_recent_file(&path, stamp, &stop, || panic!(
                    "replacement reached decoder"
                ))
                .is_none()
            );
            drop(db);
            let db = Database::open_current(&profile).unwrap();
            let stored = LibraryIndex::recent(&db).unwrap().pop().unwrap();
            assert_eq!(stored.0, media);
            assert!(recent_item(stored).is_none());
            assert_eq!(db.revision(), Ok(revision));
        }
    }

    #[test]
    fn verified_relink_keeps_the_same_recent_cut_at_its_new_location_after_restart() {
        use iris_data::{Profile, ProfileMode, db::Database, library::AuthorizedFile};
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let folder = root.join("original");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("first.mp4");
        let renamed = root.join("second.mp4");
        fs::write(&path, b"verified cut").unwrap();
        let mut db = Database::open(&profile).unwrap();
        let media = save_film(&mut db, &path, true);
        let mut library = LibraryIndex::open(&db).unwrap();
        fs::rename(&path, &renamed).unwrap();
        library
            .disconnect(&mut db, library.revision(), &folder)
            .unwrap();
        assert!(LibraryIndex::recent(&db).unwrap().is_empty());
        let cancel = CancelToken::new();
        let approved = library
            .preview_relink(
                media,
                AuthorizedFile {
                    path: renamed.clone(),
                    captured: None,
                },
            )
            .unwrap()
            .recheck(&cancel)
            .unwrap();
        let before = db.revision().unwrap();
        library
            .confirm_verified_relink(&mut db, approved, &cancel)
            .unwrap();
        drop(db);
        let db = Database::open_current(&profile).unwrap();
        assert_eq!(db.revision(), Ok(before + 1));
        let mut restored = LibraryIndex::recent(&db).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].0, media);
        let (_, path, progress, stamp) = recent_item(restored.pop().unwrap()).unwrap();
        assert_eq!(path, renamed);
        assert_eq!(progress.unwrap().position.as_secs(), 137);
        let stop = CancelToken::new();
        assert_eq!(
            with_recent_file(&path, stamp, &stop, || fs::read(&path).unwrap()),
            Some(b"verified cut".to_vec())
        );
        stop.cancel();
        assert!(with_recent_file(&path, stamp, &stop, || panic!("cancelled")).is_none());
    }

    #[test]
    fn a_sanitized_recent_item_always_has_a_spoken_name() {
        for path in ["\u{202e}.mp4", "   .mp4", "\t.mov"] {
            let name = title(Path::new(path));
            assert!(!name.trim().is_empty());
            assert!(!name.contains(iris_base::text::is_control_or_bidi));
        }
    }

    #[test]
    fn the_rest_of_a_film_reads_like_speech() {
        let zh = kit::Appearance::default();
        let left = |minutes: u64| time_left(Duration::from_secs(minutes * 60 + 20), zh);
        assert_eq!(left(0), "还剩不到 1 分钟");
        assert_eq!(left(5), "还剩 5 分钟");
        assert_eq!(left(60), "还剩 1 小时");
        assert_eq!(left(65), "还剩 1 小时 5 分");
    }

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

    #[test]
    fn ir098_reference_and_restricted_windows_never_allow_recent_items() {
        use iris_app::Phase;
        use startup::Mode;
        assert!(recent_items_allowed(
            Mode::Normal,
            true,
            false,
            Phase::Empty
        ));
        assert!(!recent_items_allowed(
            Mode::Normal,
            true,
            true,
            Phase::Empty
        ));
        assert!(!recent_items_allowed(
            Mode::Normal,
            false,
            false,
            Phase::Empty
        ));
        assert!(!recent_items_allowed(
            Mode::Normal,
            true,
            false,
            Phase::Closed
        ));
        assert!(!recent_items_allowed(Mode::Safe, true, false, Phase::Empty));
        assert!(!recent_items_allowed(
            Mode::Private,
            true,
            false,
            Phase::Empty
        ));
    }

    #[test]
    fn ir054_home_reset_cancels_request_and_retains_active_decode_drains_until_exit() {
        let mut home = Home::default();
        let old_token = home.request.clone();
        let (done_tx, done_rx) = async_channel::bounded::<()>(1);
        let (finished_tx, finished_rx) = async_channel::bounded::<()>(1);
        drop(finished_tx);
        home.drains.push(done_rx);
        home.drains.push(finished_rx);

        // Reset cancels the token and prunes finished drains, but keeps
        // still-running decode drains so window shutdown can await them.
        assert!(home.reset().is_empty());
        assert!(old_token.is_cancelled());
        assert!(!home.request.is_cancelled());
        assert_eq!(home.drains.len(), 1);

        let drains = home.take_drains();
        assert_eq!(drains.len(), 1);
        assert!(home.request.is_cancelled());
        assert!(!drains[0].is_closed());
        drop(done_tx);
        assert!(drains[0].is_closed());
    }
}
