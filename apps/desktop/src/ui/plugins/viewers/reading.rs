//! Only the already displayed, validated page is available here. Paragraph
//! navigation does not run a guest and cannot manufacture a page key.
mod actions;
mod paragraph;
#[cfg(test)]
mod tests;

use super::{Action, Profile};
use crate::ui::kit::Appearance;
use iris_plugin_host::runner::ViewerResult;
pub(in crate::ui) use paragraph::Bookmark;
use paragraph::{Chapter, Mismatch, Sections};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Start,
    Full,
    Previous,
    Next,
    Smaller,
    Larger,
    Remember,
    Locate,
    Forget,
    Annotate,
}

impl Control {
    pub fn label(self, a: Appearance, remembered: bool) -> (&'static str, &'static str) {
        use Control::*;
        let (id, zh, en) = match self {
            Start => (
                "viewer-reading-start",
                "从首段阅读",
                "Read from first passage",
            ),
            Full => ("viewer-reading-full", "显示整页", "Show full page"),
            Previous => ("viewer-reading-previous", "上一段", "Previous passage"),
            Next => ("viewer-reading-next", "下一段", "Next passage"),
            Smaller => ("viewer-reading-smaller", "缩小字号", "Smaller text"),
            Larger => ("viewer-reading-larger", "放大字号", "Larger text"),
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
        };
        (id, a.label(zh, en))
    }
}

#[derive(Default)]
pub(super) struct State {
    sections: Sections,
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
        self.sections.reset(text);
        self.busy = false;
        self.status = None;
    }

    pub fn actions(&self, actions: &mut Vec<Action>, local: bool) {
        use Control::*;
        if self.busy {
            return;
        }
        let mut add = |control| actions.push(Action::Read(control));
        if let Some(i) = self.sections.index() {
            add(Full);
            if i > 0 {
                add(Previous);
            }
            if i + 1 < self.sections.count() {
                add(Next);
            }
            if self.sections.size() > 12. {
                add(Smaller);
            }
            if self.sections.size() < 24. {
                add(Larger);
            }
            if local {
                add(Remember);
                add(Annotate);
            }
        } else if self.sections.count() != 0 {
            add(Start);
        }
        if local && self.remembered {
            add(Locate);
            add(Forget);
        }
    }

    pub fn size(&self) -> Option<f32> {
        self.sections.index().map(|_| self.sections.size())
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
        let sections = &mut self.sections;
        self.status = None;
        match control {
            Start => sections.select(Some(0)),
            Full => sections.select(None),
            Previous => sections.select(sections.index().and_then(|n| n.checked_sub(1))),
            Next => sections.select(sections.index().map(|n| n + 1)),
            Smaller => sections.zoom(-1),
            Larger => sections.zoom(1),
            _ => {}
        }
    }

    fn restore(&mut self, a: Appearance, saved: &Bookmark, chapter: &Chapter, text: &str) {
        let result = saved.locate(chapter, &self.sections, text);
        self.status = Some(match result {
            Ok((index, revised)) => {
                self.sections.select(Some(index));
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
