//! Document presentation owns one committed page and at most one pending render.
//! Only a successful render changes the displayed image, page number and jump field.
use crate::ui::strings::feedback;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::WindowShell;
use super::actions::ContentIntent;
use super::content_control::{Content, ContentControl};
use super::kit::{
    Button, ButtonSize, ButtonVariant, hstack,
    text_field::{TextFieldSpec, render_text_field},
};
use super::state::DOCUMENT_PAGE_FIELD;
use super::views::model_listener;
use gpui::{
    App, Context, Entity, InteractiveElement, ObjectFit, ParentElement, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Window, div, img, prelude::FluentBuilder, px,
};
use iris_base::rt::CancelToken;
use iris_core::document::{DocumentError, PreparedDocument};

use crate::platform;

// Start at 5 seconds and cycle through the choices in order.
const PAGE_INTERVAL_CHOICES: [u64; 5] = [5, 10, 15, 30, 3];

struct Page {
    pdf: Arc<PreparedDocument>,
    index: usize,
    count: usize,
    image: Arc<gpui::RenderImage>,
}

#[derive(Default)]
pub(super) struct DocumentViewerState {
    source: Option<PathBuf>,
    page: Option<Page>,
    loading: bool,
    error: Option<DocumentError>,
    pub(super) controls_hidden: bool,
    interval: usize,
    cancel: CancelToken,
    autoplay: Option<gpui::Task<()>>,
}

impl DocumentViewerState {
    pub(super) fn reset(&mut self) {
        self.cancel.cancel();
        *self = Self::default();
    }

    pub(super) fn is_open(&self) -> bool {
        self.source.is_some()
    }

    pub(super) fn playing(&self) -> bool {
        self.autoplay.is_some()
    }

    pub(super) fn position_label(&self) -> Option<String> {
        self.page
            .as_ref()
            .map(|page| format!("{} / {}", page.index + 1, page.count))
    }

    pub(super) fn controls(&self) -> Option<Content> {
        self.is_open().then(|| Content::Document {
            index: self.index(),
            count: self.count(),
            loading: self.loading,
            playing: self.playing(),
        })
    }

    pub(super) fn title(&self) -> Option<String> {
        self.source
            .as_deref()?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }

    pub(super) fn image(&self) -> Option<&Arc<gpui::RenderImage>> {
        self.page.as_ref().map(|page| &page.image)
    }

    pub(super) fn page_field_visible(&self) -> bool {
        !self.controls_hidden && self.page.is_some() && !self.loading
    }

    fn count(&self) -> usize {
        self.page.as_ref().map_or(0, |page| page.count)
    }

    fn index(&self) -> usize {
        self.page.as_ref().map_or(0, |page| page.index)
    }

    pub(super) fn pause(&mut self) {
        self.autoplay = None;
    }

    fn cycle_interval(&mut self) {
        self.interval = (self.interval + 1) % PAGE_INTERVAL_CHOICES.len();
    }

    fn interval_secs(&self) -> u64 {
        PAGE_INTERVAL_CHOICES[self.interval]
    }
}

fn page_target(input: &str, count: usize) -> Option<usize> {
    let number = input.trim().parse::<usize>().ok()?;
    (1..=count).contains(&number).then(|| number - 1)
}

impl WindowShell {
    pub(super) fn window_occupancy(&self) -> iris_app::WindowOccupancy {
        use iris_app::WindowOccupancy;
        let document = &self.document_viewer;
        if !document.is_open() {
            self.app.window_occupancy()
        } else if document.loading {
            WindowOccupancy::Loading
        } else if document.page.is_none() {
            WindowOccupancy::Failed
        } else {
            WindowOccupancy::Document
        }
    }

    pub(super) fn open_document(&mut self, source: PathBuf, cx: &mut Context<Self>) {
        self.cancel_media_loads();
        self.save_progress_sync();
        if !self.advance_plugin_media(cx) {
            return;
        }
        self.end_photo_peek(None, cx);
        self.close_plugin_browse();
        self.overlays.close_menus();
        let had_media = self.playback_view().current_media_uri().is_some();
        if self.app.stop_to_idle().is_err() {
            self.show_toast(feedback::stop_failed(self.ui_locale()), cx);
            return;
        }
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.gallery.reset();
        self.chrome.feedback.dismiss_media_toast();
        self.on_playback_stopped_ui(cx);
        if had_media {
            let closed = self.app.broadcast_plugin_media_closed(Instant::now());
            self.apply_plugin_outcome(closed, None, cx);
        }
        self.broadcast_workspace_changed_now(None, cx);
        self.document_viewer.reset();
        self.document_viewer.source = Some(source);
        self.document_viewer.controls_hidden = self.is_fullscreen();
        self.text_inputs.form_fields.remove(DOCUMENT_PAGE_FIELD);
        self.load_document_page(0, cx);
    }

    pub(super) fn close_document(&mut self, cx: &mut Context<Self>) {
        if self.document_viewer.is_open() {
            self.document_viewer.reset();
            self.chrome.feedback.dismiss_media_toast();
            self.text_inputs.form_fields.remove(DOCUMENT_PAGE_FIELD);
            self.notify_ui(cx);
        }
    }

    pub(super) fn first_document_page(&mut self, cx: &mut Context<Self>) {
        self.select_document_page(0, cx);
    }

    pub(super) fn last_document_page(&mut self, cx: &mut Context<Self>) {
        self.select_document_page(self.document_viewer.count().saturating_sub(1), cx);
    }

    pub(super) fn select_document_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let doc = &mut self.document_viewer;
        doc.pause();
        if index < doc.count() && index != doc.index() && !doc.loading {
            self.load_document_page(index, cx);
        } else {
            self.notify_ui(cx);
        }
    }

    pub(super) fn cancel_document_jump(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.text_inputs.active_form_key() != Some(DOCUMENT_PAGE_FIELD)
            || !self.text_inputs.form_focused_here(window)
        {
            return false;
        }
        self.text_inputs.clear_active_form();
        self.set_form_value(
            DOCUMENT_PAGE_FIELD,
            (self.document_viewer.index() + 1).to_string(),
        );
        self.focus_surface(window, cx);
        self.notify_ui(cx);
        true
    }

    fn jump_document_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.document_viewer.count();
        let target = page_target(self.form_value(DOCUMENT_PAGE_FIELD), count);
        self.cancel_document_jump(window, cx);
        if let Some(index) = target {
            self.select_document_page(index, cx);
        } else {
            let msg = match self.ui_locale() {
                iris_core::locale::UiLocale::ZhHans => format!("请输入 1–{count} 之间的页码"),
                iris_core::locale::UiLocale::En => {
                    format!("Enter a page number between 1 and {count}")
                }
            };
            self.show_media_toast(msg, false, cx);
        }
    }

    fn cycle_document_interval(&mut self, cx: &mut Context<Self>) {
        let doc = &mut self.document_viewer;
        doc.cycle_interval();
        if doc.autoplay.is_some() {
            self.schedule_document_turn(cx);
        }
        self.notify_ui(cx);
    }

    fn toggle_document_controls(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.controls_hidden = !self.document_viewer.controls_hidden;
        self.notify_ui(cx);
    }

    fn load_document_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let doc = &mut self.document_viewer;
        let Some(source) = doc.source.clone() else {
            return;
        };
        doc.loading = true;
        let pdf = doc.page.as_ref().map(|p| p.pdf.clone());
        let cancel = doc.cancel.clone();
        let worker = cx.background_executor().spawn(async move {
            let pdf = match pdf {
                Some(pdf) => pdf,
                None => Arc::new(PreparedDocument::open(&source, &cancel)?),
            };
            anyhow::ensure!(!cancel.is_cancelled(), "Presentation closed");
            let (count, image) = platform::render_pdf_page(pdf.path(), index)?;
            Ok::<_, anyhow::Error>(Page {
                pdf,
                index,
                count,
                image,
            })
        });
        let cancel = doc.cancel.clone();
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |this, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                let doc = &mut this.document_viewer;
                doc.loading = false;
                match result {
                    Ok(page) => {
                        if doc.page.replace(page).is_some() {
                            this.chrome.feedback.dismiss_media_toast();
                        }
                        if doc.autoplay.is_some() {
                            this.schedule_document_turn(cx);
                        }
                    }
                    Err(error) => {
                        doc.pause();
                        let error = error
                            .downcast::<DocumentError>()
                            .unwrap_or(DocumentError::Render);
                        if doc.page.is_some() {
                            this.show_media_toast(error.message(this.ui_locale()), true, cx);
                        } else {
                            doc.error = Some(error);
                        }
                    }
                }
                if let Some(page) = &this.document_viewer.page {
                    this.set_form_value(DOCUMENT_PAGE_FIELD, (page.index + 1).to_string());
                }
                this.notify_ui(cx);
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn toggle_document_playback(&mut self, cx: &mut Context<Self>) {
        let doc = &mut self.document_viewer;
        if doc.autoplay.take().is_none() {
            if doc.index() + 1 == doc.count() {
                self.load_document_page(0, cx);
            }
            self.schedule_document_turn(cx);
        }
        self.notify_ui(cx);
    }

    // A full interval starts when the page is visible. Dropping the task cancels a pending turn.
    fn schedule_document_turn(&mut self, cx: &mut Context<Self>) {
        let doc = &mut self.document_viewer;
        if !doc.loading && doc.index() + 1 >= doc.count() {
            doc.pause();
            return;
        }
        let delay = Duration::from_secs(doc.interval_secs());
        doc.autoplay = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                let doc = &this.document_viewer;
                if !doc.loading && doc.index() + 1 < doc.count() {
                    this.load_document_page(doc.index() + 1, cx);
                }
            });
        }));
    }
}

pub(super) fn render_overlay(
    model: &Entity<WindowShell>,
    shell: &WindowShell,
    theme: crate::theme::ThemeTokens,
    controls_top: f32,
    window: &Window,
    cx: &App,
) -> impl gpui::IntoElement {
    use ButtonVariant::{Chip, Primary, Secondary};

    let document = &shell.document_viewer;
    let locale = shell.ui_locale();
    let title = document.title().unwrap_or_default();
    let previous = shell.content_step(-1);
    let next = shell.content_step(1);
    let play = shell.content_control(ContentIntent::Pause);
    let count = document.count();
    let loading = document.loading;
    let playing = !play.paused(shell);
    let controls_hidden = document.controls_hidden;
    type Action = fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>);
    let button = |id: &'static str, label: SharedString, variant, disabled, action: Action| {
        Button::text(id, label, variant, ButtonSize::Sm, theme)
            .disabled(disabled)
            .on_click(model_listener(model, move |this, _, window, cx| {
                action(this, window, cx)
            }))
    };
    let control_button = |id, label: &'static str, variant, control: ContentControl| {
        Button::text(
            control.element_id(id),
            label,
            variant,
            ButtonSize::Sm,
            theme,
        )
        .disabled(!control.enabled())
        .tooltip(shell.act_tip(label, control.hint_id()))
        .on_click(model_listener(model, move |this, _, window, cx| {
            this.activate_control(control, window, true, cx);
        }))
    };
    let show_hide = |label: &'static str| {
        button(
            "document-toggle-controls",
            label.into(),
            Secondary,
            false,
            |this, _, cx| this.toggle_document_controls(cx),
        )
    };
    div()
        .id("document-viewer-overlay")
        .occlude()
        .overflow_hidden()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .bg(theme.window_bg)
        .when(!controls_hidden, |d| {
            let fullscreen = if window.is_fullscreen() {
                locale.pick("退出全屏", "Exit fullscreen")
            } else {
                locale.pick("全屏", "Fullscreen")
            };
            d.pt(px(controls_top)).child(
                div()
                    .flex_wrap()
                    .py(px(8.))
                    .px(px(18.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.line)
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .text_size(theme.text_md)
                            .text_color(theme.text)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        hstack(8.)
                            .child(show_hide(locale.pick("隐藏控制栏", "Hide controls")))
                            .child(button(
                                "document-fullscreen",
                                fullscreen.into(),
                                Secondary,
                                false,
                                WindowShell::toggle_fullscreen,
                            ))
                            .child(button(
                                "document-close",
                                locale.pick("关闭", "Close").into(),
                                Secondary,
                                false,
                                |this, _, cx| this.close_document(cx),
                            )),
                    ),
            )
        })
        .child(
            div()
                .id(next.element_id("document-page"))
                .flex_1()
                .min_h(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .py(px(10.))
                .on_click(model_listener(model, move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.activate_control(next, window, true, cx);
                }))
                .on_scroll(model_listener(
                    model,
                    move |this, ev: &ScrollEvent, window, cx| {
                        let delta = ev.delta.pixel_delta(px(20.)).y;
                        if delta < px(0.) {
                            this.activate_control(next, window, true, cx);
                        } else if delta > px(0.) {
                            this.activate_control(previous, window, true, cx);
                        }
                        cx.stop_propagation();
                    },
                ))
                .when_some(document.image().cloned(), |d, image| {
                    d.child(img(image).size_full().object_fit(ObjectFit::Contain))
                })
                .when(loading && document.page.is_none(), |d| {
                    d.child(
                        div()
                            .text_color(theme.text_dim)
                            .text_size(theme.text_md)
                            .child(locale.pick("正在加载页面…", "Loading page…")),
                    )
                })
                .when_some(document.error, |d, error| {
                    d.child(
                        div()
                            .max_w(px(720.))
                            .px(px(18.))
                            .py(px(14.))
                            .rounded(theme.radius_lg)
                            .bg(theme.overlay)
                            .text_color(theme.text)
                            .child(error.message(locale)),
                    )
                }),
        )
        .when(!controls_hidden && count > 0, |d| {
            let first = !previous.enabled();
            let last = !next.enabled();
            let play_label = if playing {
                locale.pick("暂停", "Pause")
            } else {
                locale.pick("播放", "Play")
            };
            d.child(
                hstack(8.)
                    .flex_wrap()
                    .py(px(8.))
                    .px(px(12.))
                    .justify_center()
                    .border_t_1()
                    .border_color(theme.line)
                    .child(button(
                        "document-first",
                        locale.pick("首页", "First").into(),
                        Secondary,
                        first,
                        |this, _, cx| this.first_document_page(cx),
                    ))
                    .child(control_button(
                        "document-previous",
                        locale.pick("上一页", "Previous"),
                        Secondary,
                        previous,
                    ))
                    .child(control_button("document-play", play_label, Primary, play))
                    .child(control_button(
                        "document-next",
                        locale.pick("下一页", "Next"),
                        Secondary,
                        next,
                    ))
                    .child(button(
                        "document-last",
                        locale.pick("末页", "Last").into(),
                        Secondary,
                        last,
                        |this, _, cx| this.last_document_page(cx),
                    ))
                    .child(button(
                        "document-interval",
                        format!("{}s", document.interval_secs()).into(),
                        Chip,
                        count < 2,
                        |this, _, cx| this.cycle_document_interval(cx),
                    ))
                    .child(
                        div()
                            .w(px(112.))
                            .when(document.page_field_visible(), |field| {
                                field.child(render_text_field(
                                    model,
                                    TextFieldSpec::form(
                                        DOCUMENT_PAGE_FIELD.into(),
                                        None,
                                        locale.pick("页码", "Page"),
                                        false,
                                        Some(std::rc::Rc::new(WindowShell::jump_document_page)),
                                    ),
                                    Some(window),
                                    cx,
                                ))
                            }),
                    )
                    .child(button(
                        "document-jump",
                        locale.pick("跳转", "Go").into(),
                        Secondary,
                        loading,
                        WindowShell::jump_document_page,
                    ))
                    .child(
                        div()
                            .min_w(px(74.))
                            .text_size(theme.text_sm)
                            .text_color(theme.text_dim)
                            .child(document.position_label().unwrap_or_default()),
                    ),
            )
        })
        .when(controls_hidden, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(controls_top.max(16.)))
                    .right(px(16.))
                    .child(show_hide(locale.pick("显示控制栏", "Show controls"))),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_or_closing_a_document_invalidates_pending_work() {
        let mut state = DocumentViewerState {
            source: Some("a.pdf".into()),
            ..Default::default()
        };
        let worker = state.cancel.clone();
        assert!(state.is_open());
        assert!(!state.page_field_visible());
        state.reset();
        assert!(worker.is_cancelled());
        assert!(!state.cancel.is_cancelled());
        assert!(!state.is_open());
        assert!(!state.page_field_visible());
    }

    #[test]
    fn jump_uses_one_based_page_numbers_and_rejects_out_of_range_input() {
        assert_eq!(page_target(" 1 ", 3), Some(0));
        assert_eq!(page_target("3", 3), Some(2));
        for input in ["", "0", "4", "-1", "1.5", "18446744073709551616"] {
            assert_eq!(page_target(input, 3), None);
        }
        assert_eq!(page_target("1", 0), None);
    }

    #[test]
    fn page_interval_defaults_to_five_seconds_and_cycles() {
        let mut state = DocumentViewerState::default();
        for expected in [5, 10, 15, 30, 3, 5] {
            assert_eq!(state.interval_secs(), expected);
            state.cycle_interval();
        }
    }
}
