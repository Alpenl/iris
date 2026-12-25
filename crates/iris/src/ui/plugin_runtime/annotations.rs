use super::super::{
    WindowShell, actions::RatePhoto, state::BuiltinDialog, views::model_listener,
    window_manager::WindowManager,
};
use crate::{
    assets::Icon,
    theme::ThemeTokens,
    ui::kit::{Button, ellipsis_text, form::chip_button, hstack, tip, vstack},
};
use gpui::{
    App, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_app::{
    PendingHostAnnotation, PhotoColorFilter, PhotoFilter, PhotoHistoryAction, PhotoRatingFilter,
    PluginBatchOutcome,
};
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::Chapter;
use iris_core::store::{
    AnnotationEdit as StoreAnnotationEdit, ColorLabel, TimeMarker, format_markers_ffmetadata,
    format_markers_markdown,
};

pub(in crate::ui) const COLOR_LABELS: &[Option<ColorLabel>] = &[
    None,
    Some(ColorLabel::Red),
    Some(ColorLabel::Orange),
    Some(ColorLabel::Yellow),
    Some(ColorLabel::Green),
    Some(ColorLabel::Blue),
    Some(ColorLabel::Purple),
    Some(ColorLabel::Gray),
];

pub(in crate::ui) const fn color_label_opt_name(
    locale: UiLocale,
    color: Option<ColorLabel>,
) -> &'static str {
    match color {
        None => locale.pick("无", "None"),
        Some(c) => color_label_name(locale, c),
    }
}

const fn color_label_name(locale: UiLocale, color: ColorLabel) -> &'static str {
    match color {
        ColorLabel::Red => locale.pick("红", "Red"),
        ColorLabel::Orange => locale.pick("橙", "Orange"),
        ColorLabel::Yellow => locale.pick("黄", "Yellow"),
        ColorLabel::Green => locale.pick("绿", "Green"),
        ColorLabel::Blue => locale.pick("蓝", "Blue"),
        ColorLabel::Purple => locale.pick("紫", "Purple"),
        ColorLabel::Gray => locale.pick("灰", "Gray"),
    }
}

// These colors identify stored labels, independently of the active theme.
pub(in crate::ui) fn label_swatch(color: ColorLabel) -> gpui::Rgba {
    gpui::rgb(match color {
        ColorLabel::Red => 0xE75654,
        ColorLabel::Orange => 0xEF913A,
        ColorLabel::Yellow => 0xE7BE43,
        ColorLabel::Green => 0x48B683,
        ColorLabel::Blue => 0x528DEA,
        ColorLabel::Purple => 0xA079D7,
        ColorLabel::Gray => 0x94979E,
    })
}

pub(in crate::ui) fn unique_quick_marker_id(
    exists: impl Fn(&str) -> bool,
    position_ms: u64,
) -> String {
    let base = format!("mark-{position_ms}");
    if !exists(&base) {
        return base;
    }
    for n in 2u64.. {
        let candidate = format!("{base}-{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

impl WindowShell {
    pub(in crate::ui) fn change_photo_filter(
        &mut self,
        filter: PhotoFilter,
        cx: &mut Context<Self>,
    ) {
        if !self.app.set_photo_filter(filter) {
            return;
        }
        self.stop_slideshow();
        self.catalog_ui.dir_focus_index = None;
        self.reset_directory_scroll();
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor(cx);
        }
        self.ensure_filmstrip_thumbnails(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn rate_photo(
        &mut self,
        action: &RatePhoto,
        _: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if self.playback_view().kind() != Some(Kind::Photo) {
            self.show_toast(loc.pick("请先打开一张照片", "Open a photo first"), cx);
        } else {
            self.native_annotation(Some(StoreAnnotationEdit::Rating { rating: action.0 }), cx);
        }
    }

    pub(in crate::ui) fn toggle_photo_rejection(
        &mut self,
        displayed: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.gallery_open() || self.photo_open_failed() || !self.app.can_cull_photos() {
            self.show_toast(
                self.ui_locale().pick(
                    "当前照片无法保存标记",
                    "Annotations are unavailable for this photo",
                ),
                cx,
            );
            return;
        }
        let Some(uri) = self.annotation_uri() else {
            return;
        };
        let rejected = self
            .catalog()
            .store()
            .annotations(&uri)
            .is_some_and(|v| v.rejected);
        // A sibling may have fulfilled the intent of a button before its click
        // was delivered. Never turn an old "Reject" click into "Unreject".
        if displayed.is_none_or(|shown| shown == rejected) {
            self.native_annotation(
                Some(StoreAnnotationEdit::Rejected {
                    rejected: !rejected,
                }),
                cx,
            );
        }
    }

    pub(in crate::ui) fn next_quick_marker_id(&self, position_ms: u64) -> String {
        let existing = self
            .annotation_uri()
            .and_then(|u| self.catalog().store().annotations(&u));
        unique_quick_marker_id(
            |id| existing.is_some_and(|ann| ann.markers.contains_key(id)),
            position_ms,
        )
    }

    pub(super) fn annotation_uri(&self) -> Option<MediaUri> {
        self.playback_view()
            .may_share_current_identity()
            .then(|| self.playback_view().current_media_uri())
            .flatten()
    }

    pub(in crate::ui) fn refresh_annotations(&mut self, cx: &mut Context<Self>) {
        self.plugin_ui.reset_marker_page();
        self.native_annotation(None, cx);
    }

    pub(in crate::ui) fn native_annotation(
        &mut self,
        edit: Option<StoreAnnotationEdit>,
        cx: &mut Context<Self>,
    ) {
        if edit.is_some() && (self.gallery_open() || self.photo_open_failed()) {
            return;
        }
        let job = self.app.begin_host_annotation(edit);
        self.run_host_annotation(job, cx);
    }

    pub(in crate::ui) fn replay_photo_edit(
        &mut self,
        action: PhotoHistoryAction,
        cx: &mut Context<Self>,
    ) {
        if self.gallery_open() || self.photo_open_failed() {
            return;
        }
        let job = self.app.begin_photo_history(action);
        self.run_host_annotation(job, cx);
    }

    fn run_host_annotation(
        &mut self,
        job: Result<Option<PendingHostAnnotation>, PluginBatchOutcome>,
        cx: &mut Context<Self>,
    ) {
        let PendingHostAnnotation {
            job_id,
            target,
            uri,
            edit,
            cancel,
            host_job,
        } = match job {
            Ok(Some(args)) => args,
            Ok(None) => return,
            Err(outcome) => {
                self.apply_plugin_outcome(outcome, None, cx);
                return;
            }
        };
        let saving = edit.is_some();
        let job = cx
            .background_executor()
            .spawn(async move { host_job.run(&target, &uri, edit.as_ref(), &cancel) });
        cx.spawn(async move |this, cx| {
            let (result, _lease) = job.await;
            let _ = this.update(cx, |this, cx| {
                let completed = this.app.finish_host_annotation(job_id, saving, result);
                this.apply_plugin_outcome(completed.outcome, None, cx);
                if let Some(snapshot) = completed.shared {
                    let id = this.window_id;
                    cx.defer(move |cx| {
                        WindowManager::broadcast_photo_annotations(id, snapshot, cx)
                    });
                }
                if let Some(action) = completed.advance {
                    this.stop_slideshow();
                    this.apply_step_action(action, true, cx);
                } else if completed.refresh {
                    this.refresh_annotations(cx);
                }
            });
        })
        .detach();
    }

    fn current_markers_and_chapters(&self) -> (String, Vec<TimeMarker>, Vec<Chapter>) {
        let view = self.playback_view();
        let chapters = view.state().chapters.clone();
        let uri = self.annotation_uri();
        let title = view
            .current_title()
            .map(str::to_owned)
            .or_else(|| uri.as_ref().map(MediaUri::display_name))
            .unwrap_or_default();
        let markers = uri
            .as_ref()
            .and_then(|u| self.catalog().store().annotations(u))
            .map(|ann| ann.markers.values().cloned().collect())
            .unwrap_or_default();
        (title, markers, chapters)
    }

    pub(in crate::ui) fn copy_markers_markdown(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (title, markers, chapters) = self.current_markers_and_chapters();
        if markers.is_empty() && chapters.is_empty() {
            self.show_toast(
                loc.pick(
                    "当前媒体暂无可导出的标记或章节",
                    "No markers or chapters to export",
                ),
                cx,
            );
            return;
        }
        let md = format_markers_markdown(&title, &markers, &chapters);
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        self.show_toast(
            loc.pick(
                "已复制 Markdown 时间标记到剪贴板",
                "Copied Markdown markers to clipboard",
            ),
            cx,
        );
    }

    pub(in crate::ui) fn copy_markers_ffmetadata(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (_, markers, chapters) = self.current_markers_and_chapters();
        if markers.is_empty() && chapters.is_empty() {
            self.show_toast(
                loc.pick(
                    "当前媒体暂无可导出的标记或章节",
                    "No markers or chapters to export",
                ),
                cx,
            );
            return;
        }
        let meta = format_markers_ffmetadata(&markers, &chapters);
        cx.write_to_clipboard(ClipboardItem::new_string(meta));
        self.show_toast(
            loc.pick(
                "已复制 FFmetadata 章节元数据到剪贴板",
                "Copied FFmetadata chapters to clipboard",
            ),
            cx,
        );
    }
}

/// Report only visible pieces of real controls. A clipped or offscreen control
/// cannot be clicked by the window harness.
pub(in crate::ui) fn photo_button<B: ParentElement + Styled>(
    m: &WindowShell,
    kind: &'static str,
    index: usize,
    button: B,
) -> B {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let button = {
        let probes = m.chrome.probes.photo_buttons.clone();
        button.relative().child(
            gpui::canvas(
                move |rect, window, _| {
                    let visible = rect.intersect(&window.content_mask().bounds);
                    if visible.size.width > px(0.) && visible.size.height > px(0.) {
                        probes.borrow_mut().push((kind, index, visible));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    };
    #[cfg(not(any(debug_assertions, feature = "devtools")))]
    let _ = (m, kind, index);
    button
}

pub(in crate::ui) fn photo_filters(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    use PhotoColorFilter as Color;
    use PhotoRatingFilter as Rating;
    let m = model.read(cx);
    let loc = m.ui_locale();
    let generation = m.playback().load_generation();
    let current = m.catalog().photo_filter();
    let count = m.app.matching_photo_count();
    let scope = if m.app.is_queue_active_for_current() {
        loc.pick("队列筛选", "Filter queue photos")
    } else {
        loc.pick("筛选照片", "Filter photos")
    };
    let on_filter = |next: PhotoFilter| {
        model_listener(model, move |this, _: &gpui::ClickEvent, _, cx| {
            if this.playback().load_generation() == generation {
                this.change_photo_filter(next, cx);
            }
        })
    };
    let rating_choice = |id: usize, text: String, rating| {
        photo_button(
            m,
            "rating-filter",
            id,
            chip_button(
                ("photo-rating-filter", id),
                text,
                current.rating == rating,
                t,
            ),
        )
        .on_click(on_filter(PhotoFilter { rating, ..current }))
    };
    let row = || hstack(3.).w_full().flex_wrap();
    let all = loc.pick("不限", "Any");
    let color_choices = COLOR_LABELS.iter().copied().enumerate().map(|(id, label)| {
        let color = label.map_or(Color::Unlabelled, Color::Label);
        let selected = current.color == color;
        let id = ("photo-color-filter", id);
        let choice = if let Some(label) = label {
            Button::ghost(id, t)
                .selected(selected)
                .min_w(t.control_h_sm)
                .h(t.control_h_sm)
                .when(selected, |d| d.border_1().border_color(t.text))
                .child(div().size(t.icon_sm).rounded_full().bg(label_swatch(label)))
                .tooltip(tip(color_label_name(loc, label), None))
        } else {
            chip_button(id, loc.pick("无色标", "Unlabelled"), selected, t)
        };
        photo_button(m, "color-filter", id.1, choice)
            .on_click(on_filter(PhotoFilter { color, ..current }))
    });
    vstack(5.)
        .w_full()
        .pt(px(6.))
        .mt(px(4.))
        .border_t_1()
        .border_color(t.line)
        .child(
            row()
                .justify_between()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(format!("{scope} · {count}")),
                )
                .when(current.active(), |d| {
                    d.child(
                        photo_button(
                            m,
                            "clear-filter",
                            0,
                            chip_button(
                                "reset-photo-filter",
                                loc.pick("清除筛选", "Clear filters"),
                                false,
                                t,
                            ),
                        )
                        .on_click(on_filter(PhotoFilter::default())),
                    )
                }),
        )
        .child(
            row()
                .child(rating_choice(0, all.to_owned(), Rating::Any))
                .child(rating_choice(
                    1,
                    loc.pick("未评分", "Unrated").to_owned(),
                    Rating::Unrated,
                ))
                .child(
                    photo_button(
                        m,
                        "hide-rejected",
                        0,
                        chip_button(
                            "photo-hide-rejected",
                            loc.pick("隐藏已淘汰", "Hide rejected"),
                            current.hide_rejected,
                            t,
                        ),
                    )
                    .on_click(on_filter(PhotoFilter {
                        hide_rejected: !current.hide_rejected,
                        ..current
                    })),
                ),
        )
        .child(row().children((1u8..=5).map(|stars| {
            rating_choice(
                1 + usize::from(stars),
                format!("{stars}★"),
                Rating::Exact(stars),
            )
        })))
        .child(row().children((1u8..=5).map(|stars| {
            rating_choice(
                6 + usize::from(stars),
                format!("≥{stars}★"),
                Rating::AtLeast(stars),
            )
        })))
        .child(
            row()
                .child(
                    chip_button("photo-any-color", all, current.color == Color::Any, t).on_click(
                        on_filter(PhotoFilter {
                            color: Color::Any,
                            ..current
                        }),
                    ),
                )
                .children(color_choices),
        )
        .when(current.active() && count == 0, |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("没有匹配的照片", "No matching photos")),
            )
        })
}

struct AnnotationRenderCtx<'a> {
    model: &'a Entity<WindowShell>,
    shell: &'a WindowShell,
    loc: UiLocale,
    photo: bool,
    generation: u64,
    t: ThemeTokens,
}

fn build_rating_buttons(
    rctx: &AnnotationRenderCtx<'_>,
    current_rating: u8,
) -> Vec<gpui::AnyElement> {
    let (model, m, loc, photo, generation, t) = (
        rctx.model,
        rctx.shell,
        rctx.loc,
        rctx.photo,
        rctx.generation,
        rctx.t,
    );
    (0u8..=5)
        .map(|rating| {
            let id = ("rating", rating as usize);
            let label = if rating == 0 && photo {
                loc.pick("清除评分", "Clear rating").to_string()
            } else if rating == 0 {
                loc.pick("清除", "Clear").to_string()
            } else {
                format!("{rating}★")
            };
            let button = if photo {
                let filled = rating > 0 && rating <= current_rating;
                let glyph = if rating == 0 {
                    Icon::Close
                } else if filled {
                    Icon::StarFill
                } else {
                    Icon::Star
                };
                let action = iris_core::keymap::PHOTO_RATING_ACTIONS[usize::from(rating)];
                Button::compact_icon(id, glyph, t)
                    .selected(filled)
                    .accent_when_selected(true)
                    .tooltip(m.act_tip(label, action))
            } else {
                chip_button(id, label, current_rating == rating, t)
            };
            button
                .on_click(model_listener(model, move |this, _, window, cx| {
                    if this.playback().load_generation() != generation {
                        return;
                    }
                    if photo {
                        this.rate_photo(&RatePhoto(rating), window, cx);
                    } else {
                        this.native_annotation(Some(StoreAnnotationEdit::Rating { rating }), cx);
                    }
                }))
                .into_any_element()
        })
        .collect()
}

fn build_color_buttons(
    rctx: &AnnotationRenderCtx<'_>,
    current_color: Option<ColorLabel>,
) -> Vec<gpui::AnyElement> {
    let (model, m, loc, photo, generation, t) = (
        rctx.model,
        rctx.shell,
        rctx.loc,
        rctx.photo,
        rctx.generation,
        rctx.t,
    );
    COLOR_LABELS
        .iter()
        .copied()
        .enumerate()
        .map(|(i, color)| {
            let id = ("color-label", i);
            let name = color_label_opt_name(loc, color);
            let selected = current_color == color;
            let button = if !photo {
                chip_button(id, name, selected, t)
            } else if let Some(color) = color {
                Button::ghost(id, t)
                    .selected(selected)
                    .min_w(t.control_h_sm)
                    .h(t.control_h_sm)
                    .when(selected, |d| d.border_1().border_color(t.text))
                    .child(div().size(t.icon_sm).rounded_full().bg(label_swatch(color)))
                    .tooltip(tip(name, None))
            } else {
                Button::compact_icon(id, Icon::Close, t)
                    .tooltip(tip(loc.pick("清除色标", "Clear color label"), None))
            };
            button
                .when(photo, |d| photo_button(m, "label", i, d))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if this.playback().load_generation() != generation {
                        return;
                    }
                    this.native_annotation(Some(StoreAnnotationEdit::Color { color }), cx);
                }))
                .into_any_element()
        })
        .collect()
}

fn render_photo_annotations_panel(
    rctx: &AnnotationRenderCtx<'_>,
    value: &iris_core::store::Annotations,
    ratings: Vec<gpui::AnyElement>,
    colors: Vec<gpui::AnyElement>,
    cx: &App,
) -> gpui::AnyElement {
    let (model, m, loc, generation, t) =
        (rctx.model, rctx.shell, rctx.loc, rctx.generation, rctx.t);
    let row = |label: &'static str, buttons: gpui::Div| {
        hstack(4.)
            .w_full()
            .justify_between()
            .flex_wrap()
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(label),
            )
            .child(buttons)
    };
    let controls = || hstack(1.).max_w_full().flex_wrap();
    vstack(4.)
        .w_full()
        .flex_none()
        .p(px(10.))
        .border_t_1()
        .border_color(t.line)
        .child(row(
            loc.pick("评分", "Rating"),
            controls().children(ratings),
        ))
        .child(row(loc.pick("色标", "Color"), controls().children(colors)))
        .when(m.app.can_cull_photos(), |panel| {
            let history = [
                (
                    PhotoHistoryAction::Undo,
                    "photo_undo",
                    loc.pick("撤销", "Undo"),
                ),
                (
                    PhotoHistoryAction::Redo,
                    "photo_redo",
                    loc.pick("重做", "Redo"),
                ),
            ]
            .map(|(action, id, label)| {
                let enabled = m.app.can_replay_photo_edit(action);
                photo_button(m, id, 0, chip_button(id, label, false, t))
                    .disabled_with_tip(
                        !enabled,
                        match action {
                            PhotoHistoryAction::Undo => {
                                loc.pick("当前无法撤销照片更改", "No photo edit available to undo")
                            }
                            PhotoHistoryAction::Redo => {
                                loc.pick("当前无法重做照片更改", "No photo edit available to redo")
                            }
                        },
                        m.act_tip(label, id),
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if this.playback().load_generation() == generation
                            && this.app.can_replay_photo_edit(action)
                        {
                            this.replay_photo_edit(action, cx);
                        }
                    }))
            });
            let rejected = value.rejected;
            let label = if rejected {
                loc.pick("取消淘汰", "Unreject")
            } else {
                loc.pick("淘汰", "Reject")
            };
            let reject = photo_button(
                m,
                "photo_reject",
                0,
                chip_button("photo_reject", label, rejected, t),
            )
            .tooltip(m.act_tip(label, "photo_reject"))
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.playback().load_generation() == generation {
                    this.toggle_photo_rejection(Some(rejected), cx);
                }
            }));
            let auto = m.app.photo_auto_advance();
            panel
                .child(row(
                    loc.pick("标记", "Marks"),
                    controls().child(reject).children(history),
                ))
                .child(row(
                    loc.pick("评分后自动下一张", "Advance after rating"),
                    controls().child(photo_button(
                        m,
                        "auto",
                        0,
                        crate::ui::kit::form::toggle(
                            "photo-auto-advance",
                            auto,
                            t,
                            None,
                            model_listener(model, move |this, &next, _, cx| {
                                if this.playback().load_generation() == generation
                                    && this.app.can_cull_photos()
                                {
                                    this.app.set_photo_auto_advance(next);
                                    this.notify_ui(cx);
                                }
                            }),
                        ),
                    )),
                ))
                .when(
                    m.catalog().active_source().is_local() || m.app.is_queue_active_for_current(),
                    |p| p.child(photo_filters(model, t, cx)),
                )
        })
        .into_any_element()
}

fn render_marker_row(
    model: &Entity<WindowShell>,
    index: usize,
    generation: u64,
    marker: TimeMarker,
    loc: UiLocale,
    t: ThemeTokens,
) -> gpui::Div {
    let time = marker.position_ms as f64 / 1000.;
    let edit_id = marker.id.clone();
    let edit_pos = marker.position_ms;
    let edit_label = marker.label.clone();
    let edit_color = marker.color;
    let remove_id = marker.id;
    let seek_text = if let Some(color) = marker.color {
        format!(
            "{} · [{}] {}",
            iris_core::player::format_time(time),
            color_label_name(loc, color),
            marker.label
        )
    } else {
        format!(
            "{} · {}",
            iris_core::player::format_time(time),
            marker.label
        )
    };
    hstack(4.)
        .w_full()
        .min_w(px(0.))
        .child(
            div()
                .id(("marker-seek", index))
                .flex_1()
                .min_w(px(0.))
                .h(t.control_h_sm)
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(t.radius_sm)
                .cursor_pointer()
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .active(|s| s.bg(t.selected))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .tooltip(tip(seek_text.clone(), None))
                .child(
                    hstack(0.)
                        .w_full()
                        .min_w(px(0.))
                        .child(ellipsis_text(seek_text).flex_1()),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if this.playback().load_generation() != generation {
                        return;
                    }
                    let out = this.app.playback_mut().seek_absolute(time);
                    this.apply_playback_action(out, cx);
                })),
        )
        .child(
            chip_button(("marker-edit", index), loc.pick("编辑", "Edit"), false, t).on_click(
                model_listener(model, move |this, _, w, cx| {
                    if this.playback().load_generation() != generation {
                        return;
                    }
                    this.open_builtin_dialog(
                        BuiltinDialog::EditTimeMarker {
                            id: edit_id.clone(),
                            position_ms: edit_pos,
                            label: edit_label.clone(),
                            color: edit_color,
                        },
                        w,
                        cx,
                    );
                }),
            ),
        )
        .child(
            chip_button(
                ("marker-remove", index),
                loc.pick("移除", "Remove"),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.playback().load_generation() != generation {
                    return;
                }
                this.native_annotation(
                    Some(StoreAnnotationEdit::RemoveMarker {
                        id: remove_id.clone(),
                    }),
                    cx,
                );
            })),
        )
}

fn render_media_markers_panel(
    rctx: &AnnotationRenderCtx<'_>,
    value: &iris_core::store::Annotations,
    ratings: Vec<gpui::AnyElement>,
    colors: Vec<gpui::AnyElement>,
) -> gpui::AnyElement {
    let (model, m, loc, generation, t) =
        (rctx.model, rctx.shell, rctx.loc, rctx.generation, rctx.t);
    let marker_count = value.markers.len();
    let has_chapters = !m.playback_view().state().chapters.is_empty();
    let pages = marker_count.div_ceil(8).max(1);
    let page = m.plugin_ui.marker_page_for(generation).min(pages - 1);
    let mut all_markers: Vec<TimeMarker> = value.markers.values().cloned().collect();
    all_markers.sort_by(|a, b| a.position_ms.cmp(&b.position_ms).then(a.id.cmp(&b.id)));
    let marker_rows = all_markers
        .into_iter()
        .skip(page * 8)
        .take(8)
        .enumerate()
        .map(|(i, marker)| render_marker_row(model, i, generation, marker, loc, t));
    let header_text = match loc {
        UiLocale::ZhHans => format!("个人标记 · {marker_count} 个时间标记"),
        UiLocale::En => format!("Annotations · {marker_count} marker(s)"),
    };
    vstack(6.)
        .p(px(10.))
        .border_t_1()
        .border_color(t.line)
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(header_text),
        )
        .child(div().flex().flex_wrap().gap(px(3.)).children(ratings))
        .child(div().flex().flex_wrap().gap(px(3.)).children(colors))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .child(
                    chip_button(
                        "add-time-marker",
                        loc.pick("标记当前时间", "Add Marker Here"),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if this.playback().load_generation() != generation {
                            return;
                        }
                        let position =
                            (this.playback_view().state().time_pos.max(0.) * 1000.).round() as u64;
                        let id = this.next_quick_marker_id(position);
                        this.native_annotation(
                            Some(StoreAnnotationEdit::UpsertMarker {
                                marker: TimeMarker {
                                    id,
                                    position_ms: position,
                                    label: iris_core::player::format_time(position as f64 / 1000.),
                                    color: None,
                                },
                            }),
                            cx,
                        );
                    })),
                )
                .when(marker_count > 0 || has_chapters, |d| {
                    d.child(
                        chip_button(
                            "copy-markers-md",
                            loc.pick("复制 Markdown", "Copy Markdown"),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                if this.playback().load_generation() != generation {
                                    return;
                                }
                                this.copy_markers_markdown(cx);
                            },
                        )),
                    )
                    .child(
                        chip_button(
                            "copy-markers-ffmeta",
                            loc.pick("复制 FFmetadata", "Copy FFmetadata"),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                if this.playback().load_generation() != generation {
                                    return;
                                }
                                this.copy_markers_ffmetadata(cx);
                            },
                        )),
                    )
                }),
        )
        .children(marker_rows)
        .when(pages > 1, |d| {
            d.child(
                hstack(4.)
                    .child(
                        chip_button("marker-prev-page", loc.pick("上一页", "Prev"), false, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                if this.playback().load_generation() != generation {
                                    return;
                                }
                                this.plugin_ui
                                    .set_marker_page(generation, page.saturating_sub(1));
                                this.notify_ui(cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .child(format!("{} / {pages}", page + 1)),
                    )
                    .child(
                        chip_button("marker-next-page", loc.pick("下一页", "Next"), false, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                if this.playback().load_generation() != generation {
                                    return;
                                }
                                this.plugin_ui
                                    .set_marker_page(generation, (page + 1).min(pages - 1));
                                this.notify_ui(cx);
                            })),
                    ),
            )
        })
        .into_any_element()
}

pub(in crate::ui) fn render_personal_annotations(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let m = model.read(cx);
    let photo = m.playback_view().kind() == Some(Kind::Photo);
    if photo && (m.media_load_pending() || !m.app.can_access_photo_annotations()) {
        return None;
    }
    let uri = m.annotation_uri()?;
    let empty = iris_core::store::Annotations::default();
    let value = m.catalog().store().annotations(&uri).unwrap_or(&empty);
    let rctx = AnnotationRenderCtx {
        model,
        shell: m,
        loc: m.ui_locale(),
        photo,
        generation: m.playback().load_generation(),
        t,
    };
    let ratings = build_rating_buttons(&rctx, value.rating);
    let colors = build_color_buttons(&rctx, value.color);
    if photo {
        Some(render_photo_annotations_panel(
            &rctx, value, ratings, colors, cx,
        ))
    } else {
        Some(render_media_markers_panel(&rctx, value, ratings, colors))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::unique_quick_marker_id;

    #[test]
    fn quick_marker_id_adds_unique_suffix_when_position_already_marked() {
        let mut ids = BTreeSet::new();
        assert_eq!(
            unique_quick_marker_id(|id| ids.contains(id), 12_500),
            "mark-12500"
        );
        ids.insert("mark-12500".to_string());
        assert_eq!(
            unique_quick_marker_id(|id| ids.contains(id), 12_500),
            "mark-12500-2"
        );
        ids.insert("mark-12500-2".to_string());
        assert_eq!(
            unique_quick_marker_id(|id| ids.contains(id), 12_500),
            "mark-12500-3"
        );
    }
}
