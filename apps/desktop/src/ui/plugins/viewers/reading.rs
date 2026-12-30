//! Only the already displayed, validated page is available here. Paragraph
//! navigation does not run a guest and cannot manufacture a page key.
mod actions;
pub(super) mod export;
mod find;
mod navigation;
mod paragraph;
mod search;
pub(super) mod storage;
#[cfg(test)]
mod tests;
mod viewport;

use super::{Action, Profile};
use crate::ui::kit::Appearance;
use iris_app::resources::ResourceId;
use iris_base::fs_util::new_file::checkpoint_digest;
use iris_plugin_host::runner::ViewerResult;
pub(super) use navigation::scroll;
use navigation::{Anchor, Position, Visits};
pub(in crate::ui) use paragraph::Bookmark;
pub(super) use paragraph::Chapter;
use paragraph::{Mismatch, Passage, Sections};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Start,
    Full,
    Previous,
    Next,
    Smaller,
    Larger,
    Remember,
    Save,
    Locate,
    Forget,
    Annotate,
    ExportSummary,
    ExportSummaryText,
    Find,
    FindNext,
    FindPrevious,
    CloseFind,
}

impl Control {
    pub fn label(self, a: Appearance, remembered: bool) -> (&'static str, &'static str) {
        use Control::*;
        let (id, zh, en) = match self {
            Start => (
                "viewer-reading-start",
                "从当前段阅读",
                "Read from the visible passage",
            ),
            Full => ("viewer-reading-full", "显示整页", "Show full page"),
            Previous => ("viewer-reading-previous", "上一段", "Previous passage"),
            Next => ("viewer-reading-next", "下一段", "Next passage"),
            Smaller => ("viewer-reading-smaller", "缩小字号", "Smaller text"),
            Larger => ("viewer-reading-larger", "放大字号", "Larger text"),
            Find => ("viewer-find", "查找本页", "Find on this page"),
            FindNext => ("viewer-find-next", "下一处", "Next match"),
            FindPrevious => ("viewer-find-previous", "上一处", "Previous match"),
            CloseFind => ("viewer-find-close", "关闭查找", "Close find"),
            Save if remembered => (
                "viewer-reading-save",
                "替换本机书签与字号",
                "Replace local bookmark and text size",
            ),
            Save => (
                "viewer-reading-save",
                "保存本机书签与字号",
                "Save local bookmark and text size",
            ),
            Remember if remembered => (
                "viewer-reading-remember",
                "用本段替换书签",
                "Replace bookmark with this passage",
            ),
            Remember => (
                "viewer-reading-remember",
                "在本窗口记住本段",
                "Bookmark passage in this window",
            ),
            Locate => (
                "viewer-reading-locate",
                "在本页找回书签",
                "Find bookmark on this page",
            ),
            Forget => ("viewer-reading-forget", "清除书签", "Clear bookmark"),
            Annotate => (
                "viewer-reading-annotate",
                "转到本机笔记批注…",
                "Annotate in local notes…",
            ),
            ExportSummary => (
                "viewer-reading-export-summary",
                "复制批注摘要 (Markdown)",
                "Copy annotation summary (Markdown)",
            ),
            ExportSummaryText => (
                "viewer-reading-export-summary-text",
                "复制批注摘要 (纯文本)",
                "Copy annotation summary (Plain text)",
            ),
        };
        (id, a.label(zh, en))
    }
}

#[derive(Default, Clone)]
enum Bookmarks {
    #[default]
    Window,
    Loading,
    Local(Box<storage::Slot>),
    Unavailable,
}

#[derive(Default)]
pub(super) struct State {
    sections: Sections,
    search: Option<search::Search>,
    visits: Visits,
    changed: bool,
    pub(super) viewport: viewport::Viewport,
    storage: Bookmarks,
    pub remembered: bool,
    pub busy: bool,
    pub status: Option<&'static str>,
}

impl State {
    pub fn new(saved: Option<&Bookmark>, profile: Profile) -> Self {
        Self {
            remembered: saved.is_some_and(|mark| mark.owned(profile)),
            ..Self::default()
        }
    }

    pub fn load(&mut self, text: &str) {
        self.visits = Visits::default();
        self.reset_page(text);
    }

    fn reset_page(&mut self, text: &str) {
        self.search = None;
        self.sections.reset(text);
        self.changed = false;
        self.viewport = viewport::Viewport::default();
        self.storage = Bookmarks::Window;
        self.busy = false;
        self.status = None;
    }

    pub(super) fn leave_page(&mut self) {
        self.visits.leave(Position {
            section: self.sections.index(),
            anchor: self.viewport.anchor(),
        });
        self.reset_page("");
    }

    /// Only after a fresh, independently authorized guest result. The
    /// picker itself never outlives its profile, window or source token.
    pub(super) fn enter_page(
        &mut self,
        source: ResourceId,
        package: [u8; 32],
        locator: &str,
        title: &str,
        text: &str,
    ) {
        let key = checkpoint_digest(&[
            &source.profile.to_le_bytes(),
            &source.account.to_le_bytes(),
            &source.source.to_le_bytes(),
            &source.object.to_le_bytes(),
            &source.revision.to_le_bytes(),
            &source.representation.to_le_bytes(),
            &package,
            locator.as_bytes(),
        ]);
        let rendering = checkpoint_digest(&[title.as_bytes(), text.as_bytes()]);
        let saved = self.visits.enter(key, rendering);
        self.reset_page(text);
        if let Some(saved) = saved {
            self.sections.select(saved.section);
            self.viewport = viewport::Viewport::resume(saved.anchor);
        } else {
            self.changed = true;
        }
    }

    pub(super) fn notice(&self, a: Appearance) -> Option<&'static str> {
        if self.changed && !self.busy && !matches!(self.storage, Bookmarks::Unavailable) {
            Some(a.label(
                "页面内容已变，已从页首显示。原有书签未改。",
                "Page contents changed. Showing the start of the page. Saved bookmarks are unchanged.",
            ))
        } else {
            self.status
        }
    }

    pub(super) fn source_range(&self, page: &ViewerResult) -> Option<std::ops::Range<usize>> {
        let ViewerResult::Display { text, .. } = page else {
            return None;
        };
        Some(self.sections.span().unwrap_or(0..text.len()))
    }

    pub(super) fn checking(&mut self, a: Appearance) {
        self.storage = Bookmarks::Loading;
        self.remembered = false;
        self.status = Some(a.label("正在查找本机书签…", "Looking up the local bookmark…"));
    }

    pub(super) fn opened(&mut self, result: storage::Reply, locator: &str, a: Appearance) {
        self.storage = result.map_or(Bookmarks::Unavailable, |slot| {
            Bookmarks::Local(Box::new(slot))
        });
        self.remembered = result.is_ok_and(|slot| slot.mark.is_some());
        self.status = match result {
            Err(_) => Some(a.label(
                "本机书签暂不可用。请重新打开原件。",
                "Local bookmarks are unavailable. Reopen the original.",
            )),
            Ok(slot) if slot.mismatch == Some(storage::StorageMismatch::ViewerChanged) => {
                Some(a.label(
                    "查看器已更换或版本不同，原书签和批注已完整保留。切换回原查看器即可恢复位置。",
                    "Viewer changed or version differs. Saved bookmarks and annotations are intact; switch back to restore position.",
                ))
            }
            Ok(slot) if slot.mismatch == Some(storage::StorageMismatch::SourceRevised) => {
                Some(a.label(
                    "原文件已修订，原有书签与批注已保留。可在本页找回唯一匹配段落。",
                    "Source file changed. Saved bookmarks and annotations are intact; locate the passage if it uniquely matches.",
                ))
            }
            Ok(slot) if slot.on_page(locator) => Some(a.label(
                "本页有书签，可找回段落和字号。",
                "Find your bookmarked passage and text size on this page.",
            )),
            Ok(_) if self.remembered => Some(a.label(
                "本机书签在其他页。翻到原页后可找回。",
                "The local bookmark is on another page. Navigate there to restore it.",
            )),
            _ => None,
        };
    }

    pub fn actions(&self, actions: &mut Vec<Action>, local: bool) {
        use Control::*;
        if self.busy {
            return;
        }
        let mut add = |control| actions.push(Action::Read(control));
        if self.search.is_some() {
            add(FindNext);
            add(FindPrevious);
            add(CloseFind);
            return;
        }
        if let Some(i) = self.sections.index() {
            add(Full);
            if i > 0 {
                add(Previous);
            }
            if i + 1 < self.sections.count() {
                add(Next);
            }
            if local {
                match self.storage {
                    Bookmarks::Window => add(Remember),
                    Bookmarks::Local(_) => add(Save),
                    Bookmarks::Loading | Bookmarks::Unavailable => {}
                }
                add(Annotate);
                add(ExportSummary);
                add(ExportSummaryText);
            }
        } else if self.sections.count() != 0 {
            add(Start);
        }
        if self.sections.count() != 0 {
            add(Find);
            if self.sections.size() > 12. {
                add(Smaller);
            }
            if self.sections.size() < 24. {
                add(Larger);
            }
        }
        if local && self.remembered {
            add(Locate);
            add(Forget);
        }
    }

    pub fn size(&self) -> Option<f32> {
        (self.sections.index().is_some() || self.sections.size() != 16.)
            .then_some(self.sections.size())
    }

    pub fn visible(
        &self,
        id: &str,
        version: &str,
        page: &ViewerResult,
        a: Appearance,
    ) -> Option<String> {
        let Some(i) = self.sections.index() else {
            return super::presentation::page_text(id, version, page);
        };
        let ViewerResult::Display {
            title,
            text,
            locator,
            ..
        } = page
        else {
            return None;
        };
        let quote = self.sections.selected(text)?;
        Some(format!(
            "{id} {version} · {locator} · {} {} / {}\n{title}\n\n{quote}",
            a.label("段落", "Passage"),
            i + 1,
            self.sections.count()
        ))
    }

    fn turn(&mut self, control: Control) {
        use Control::*;
        self.changed = false;
        let sections = &mut self.sections;
        if matches!(self.storage, Bookmarks::Window | Bookmarks::Local(_)) {
            self.status = None;
        }
        match control {
            Start => {
                let byte = self.viewport.anchor().map_or(0, |p| p.byte);
                sections.select(sections.at_byte(byte));
                self.viewport = viewport::Viewport::resume(self.viewport.anchor());
            }
            Full => {
                let anchor = self.viewport.anchor().or_else(|| {
                    sections.span().map(|range| Anchor {
                        byte: range.start,
                        clipped: 0.,
                    })
                });
                self.viewport = viewport::Viewport::resume(anchor);
                sections.select(None);
            }
            Previous | Next => {
                let Some(at) = sections.index() else { return };
                let next = if control == Previous {
                    at.checked_sub(1)
                } else {
                    at.checked_add(1)
                };
                if let Some(next) = next.filter(|n| *n < sections.count()) {
                    self.viewport = viewport::Viewport::default();
                    sections.select(Some(next));
                }
            }
            Smaller => sections.zoom(-1),
            Larger => sections.zoom(1),
            _ => {}
        }
    }

    pub(super) fn restore(
        &mut self,
        a: Appearance,
        saved: &Bookmark,
        chapter: &Chapter,
        text: &str,
    ) {
        self.changed = false;
        let result = saved.locate(chapter, &self.sections, text);
        self.apply_location(a, &saved.passage, result);
    }

    fn complete(
        &mut self,
        a: Appearance,
        control: Control,
        reply: storage::Reply,
        chapter: &Chapter,
        text: &str,
    ) {
        self.changed = false;
        self.opened(reply, &chapter.locator, a);
        let Ok(slot) = reply else {
            if matches!(reply, Err(iris_data::db::DbError::Conflict)) {
                self.status = Some(a.label(
                    "另一窗口已更改书签。请重新打开原件，现有书签未被覆盖。",
                    "Another window changed this bookmark. Reopen the original. Nothing was overwritten.",
                ));
            }
            return;
        };
        let Some(mark) = slot.mark else {
            self.status = Some(a.label("本机书签已清除。", "Local bookmark cleared."));
            return;
        };
        if control == Control::Save {
            self.status = Some(a.label(
                "书签和字号已保存到本机。重新授权原件并翻到本页后可找回。",
                "Bookmark and size saved locally. Reopen the original and return to this page to restore them.",
            ));
        } else if control == Control::Locate && slot.on_page(&chapter.locator) {
            let result = mark.passage.locate(chapter.revision, &self.sections, text);
            self.apply_location(a, &mark.passage, result);
        }
    }

    fn apply_location(
        &mut self,
        a: Appearance,
        passage: &Passage,
        result: Result<(usize, bool), Mismatch>,
    ) {
        self.status = Some(match result {
            Ok((index, revised)) => {
                self.sections.select(Some(index));
                self.sections.restore_size(passage);
                self.viewport = viewport::Viewport::default();
                if revised {
                    a.label("原文有修订，已找到唯一相同段落。原书签未改。", "The text changed. One passage matches. The original bookmark is unchanged.")
                } else {
                    a.label(
                        "已回到书签所在段落。",
                        "Returned to the bookmarked passage.",
                    )
                }
            }
            Err(Mismatch::File) => a.label(
                "文件不同。请重新打开原件。",
                "Different file. Reopen the original.",
            ),
            Err(Mismatch::Viewer) => a.label(
                "查看器或版本不同，无法解释原书签。",
                "The viewer or its version differs. The bookmark is incompatible.",
            ),
            Err(Mismatch::Page) => a.label(
                "书签属于其他页面。请自行翻到原页。",
                "The bookmark is on another page. Navigate to it first.",
            ),
            Err(Mismatch::Missing) => a.label(
                "本页没有相同段落，已保留原书签。",
                "No matching passage on this page. The bookmark was kept.",
            ),
            Err(Mismatch::Ambiguous) => a.label(
                "修订后有多处相同文字，请手动核对。原书签未改。",
                "Several passages match. Check them manually. The bookmark is unchanged.",
            ),
        });
    }
}
