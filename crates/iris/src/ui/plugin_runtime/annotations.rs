use super::super::{WindowShell, actions::RatePhoto, window_manager::WindowManager};
use crate::ui::strings::feedback;
#[cfg(any(debug_assertions, feature = "devtools"))]
use gpui::px;
use gpui::{ClipboardItem, Context, ParentElement, Styled};
use iris_app::{PendingHostAnnotation, PhotoFilter, PhotoHistoryAction, PluginBatchOutcome};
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
        self.catalog_ui.dir_focus = None;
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
            self.show_toast(feedback::open_photo_first(loc), cx);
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
            self.show_toast(feedback::cannot_mark_photo(self.ui_locale()), cx);
            return;
        }
        let Some(uri) = self.app.visible_annotation_uri() else {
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
            .app
            .visible_annotation_uri()
            .and_then(|u| self.catalog().store().annotations(&u));
        unique_quick_marker_id(
            |id| existing.is_some_and(|ann| ann.markers.contains_key(id)),
            position_ms,
        )
    }

    pub(in crate::ui) fn refresh_annotations(&mut self, cx: &mut Context<Self>) {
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
        self.run_host_annotation(job, None, cx);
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
        self.run_host_annotation(job, None, cx);
    }

    pub(in crate::ui) fn run_host_annotation(
        &mut self,
        job: Result<Option<PendingHostAnnotation>, PluginBatchOutcome>,
        saved_osd: Option<String>,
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
            let ok = result.is_ok();
            let _ = this.update(cx, |this, cx| {
                let completed = this.app.finish_host_annotation(job_id, saving, result);
                this.apply_plugin_outcome(completed.outcome, None, cx);
                if ok && let Some(osd) = saved_osd {
                    this.show_osd(osd, cx);
                }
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

    fn current_markers_and_chapters(&self) -> (String, Vec<TimeMarker>, std::sync::Arc<[Chapter]>) {
        let view = self.playback_view();
        let chapters = view.state().chapters.clone();
        let uri = self.app.visible_annotation_uri();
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
            self.show_toast(feedback::no_markers_or_chapters(loc), cx);
            return;
        }
        let md = format_markers_markdown(&title, &markers, &chapters);
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        self.show_toast(feedback::markers_copied(loc), cx);
    }

    pub(in crate::ui) fn copy_markers_ffmetadata(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (_, markers, chapters) = self.current_markers_and_chapters();
        if markers.is_empty() && chapters.is_empty() {
            self.show_toast(feedback::no_markers_or_chapters(loc), cx);
            return;
        }
        let meta = format_markers_ffmetadata(&markers, &chapters);
        cx.write_to_clipboard(ClipboardItem::new_string(meta));
        self.show_toast(feedback::chapters_copied(loc), cx);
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
