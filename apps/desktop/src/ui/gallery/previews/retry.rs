//! Only the selected failed tile offers a retry. Each failed attempt owns
//! a distinct GPUI node, even if the next attempt fails for the same file.
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Retry {
    pub focus: FocusHandle,
    error: Error,
}

impl Retry {
    pub fn new(error: Error, cx: &Context<Desktop>) -> Self {
        Self {
            focus: cx.focus_handle().tab_index(LIST_TAB + 1).tab_stop(true),
            error,
        }
    }
}

impl Gallery {
    pub(super) fn selected_failure(&self) -> Option<&Retry> {
        if !self.previews.owner.same(&self.mount) {
            return None;
        }
        // A video without a readable frame simply keeps its icon.
        let row = self.rows.selected().filter(|row| row.photo)?;
        self.previews.queue.failure(row.id)
    }

    pub(in crate::ui::gallery) fn retry_focused(&self, window: &Window) -> bool {
        self.selected_failure()
            .is_some_and(|retry| retry.focus.is_focused(window))
    }
}

impl Desktop {
    pub(in crate::ui::gallery) fn preview_label(&self, row: Row) -> &'static str {
        let a = self.appearance;
        if !row.photo {
            return "";
        }
        let gallery = &self.gallery;
        let previews = &gallery.previews;
        if previews.owner.same(&gallery.mount) {
            if previews.queue.failure(row.id).is_some() {
                return a.label("，缩略图不可用", ", Thumbnail unavailable");
            }
            if previews.queue.verified(row.id) && previews.tiles.get(row.id).is_some() {
                return a.label("，缩略图已就绪", ", Thumbnail ready");
            }
        }
        a.label("，缩略图加载中", ", Loading thumbnail")
    }

    fn retry_preview(
        &mut self,
        owner: &Mount,
        row: Row,
        ticket: &Retry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gallery = &self.gallery;
        if !self.previews_enabled(window)
            || !gallery.mount.same(owner)
            || !gallery.previews.owner.same(owner)
            || !gallery
                .rows
                .cursor
                .is_some_and(|index| owner.contains(index))
            || gallery.rows.selected() != Some(row)
        {
            return;
        }
        if self.gallery.previews.queue.retry(row, ticket) {
            self.gallery.focus_list(window, cx);
            self.start_previews(window, cx);
            cx.notify();
        }
    }

    pub(in crate::ui::gallery) fn gallery_retry_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers.shift {
            return false;
        }
        let Some(ticket) = self.gallery.selected_failure().cloned() else {
            return false;
        };
        if !event.is_held
            && let Some(row) = self.gallery.rows.selected()
        {
            self.retry_preview(&self.gallery.mount.clone(), row, &ticket, window, cx);
        }
        true
    }

    pub(in crate::ui::gallery) fn gallery_retry_button(
        &self,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.gallery_stale() {
            return None;
        }
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let owner = self.gallery.mount.clone();
        let row = self.gallery.rows.selected()?;
        let failure = self.gallery.selected_failure()?;
        let ticket = failure.clone();
        let hint = match failure.error {
            Error::ImageProfile if self.gallery.source.is_some() => a.label(
                "无法读取图片的 ICC 色彩配置。更换文件后请重新扫描目录。",
                "Cannot read the ICC color profile. Rescan the folder after replacing the file.",
            ),
            Error::ImageLimit if self.gallery.source.is_some() => a.label(
                "图片超过预览上限。更换文件后请重新扫描目录。",
                "Image exceeds the preview limit. Rescan the folder after replacing the file.",
            ),
            Error::ImageUnsupported if self.gallery.source.is_some() => a.label(
                "此图片格式暂不支持缩略图预览。可继续浏览其他项目。",
                "This image format is not supported for thumbnail preview. You can continue browsing other items.",
            ),
            _ if self.gallery.source.is_some() => a.label(
                "按 R 重试原文件。如文件已更改，请重新扫描目录。",
                "Press R to retry the original file. Rescan the folder if it changed.",
            ),
            Error::ImageProfile => a.label(
                "无法读取图片的 ICC 色彩配置。更换文件后按 R 重试。",
                "Cannot read the embedded ICC color profile. Replace the file and press R to retry.",
            ),
            Error::ImageLimit => a.label(
                "图片超过预览上限。更换文件后按 R 重试。",
                "Image exceeds the preview limit. Replace the file and press R to retry.",
            ),
            Error::ImageUnsupported => a.label(
                "此图片格式暂不支持缩略图预览。可继续浏览其他项目。",
                "This image format is not supported for thumbnail preview. You can continue browsing other items.",
            ),
            _ => a.label(
                "按 R 再次读取所选图片的缩略图。当前播放保持不变。",
                "Press R to retry the selected thumbnail without changing playback.",
            ),
        };
        Some(
            command_button(
                "gallery-preview-retry",
                a.label("重试缩略图", "Retry thumbnail"),
                &failure.focus,
                cx,
                move |view, window, cx| view.retry_preview(&owner, row, &ticket, window, cx),
            )
            .group("gallery-retry")
            .aria_description(hint)
            .h(px(22.))
            .px(px(6.))
            .min_w_0()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .bg(t.danger_tint)
            .text_color(t.danger)
            .text_size(t.text_xs)
            .rounded(t.r_sm)
            .border_1()
            .border_color(t.danger)
            .cursor_pointer()
            .hover(move |el| el.bg(t.danger).text_color(t.bg))
            .focus_visible(move |el| el.border_color(t.accent))
            .child(
                kit::icons::render_px(Glyph::Refresh, px(12.), t.danger)
                    .group_hover("gallery-retry", move |s| s.text_color(t.bg)),
            )
            .child(div().truncate().child(a.label("重试 R", "Retry R"))),
        )
    }
}
