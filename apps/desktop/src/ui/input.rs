//! Shared single-line editing for navigation, time jumps and guest feedback.
mod draft;

use crate::ui::kit::{self, Appearance};
use accesskit::{
    Action as AccessibilityAction, ActionData, Node, NodeId, TextPosition, TextSelection,
};
use draft::{Draft, grapheme_selection};
use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Global, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Role, ShapedLine, TextRun,
    UTF16Selection, Window, WindowId, canvas, div, fill, point, prelude::*, px, size,
};
use std::{cell::Cell, collections::HashMap, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
struct WindowAppearances(HashMap<WindowId, Appearance>);
impl Global for WindowAppearances {}

/// Track each window's active appearance so standalone `SingleLine` inputs
/// automatically follow the hosting window's theme and UI scale across dark
/// and light themes without leaking across peers.
pub(super) fn sync_window_appearance(window: &Window, appearance: Appearance, cx: &mut App) {
    let id = window.window_handle().window_id();
    if !cx.has_global::<WindowAppearances>() {
        cx.set_global(WindowAppearances::default());
    }
    cx.global_mut::<WindowAppearances>()
        .0
        .insert(id, appearance);
}

pub(super) fn forget_window_appearance(window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    if cx.has_global::<WindowAppearances>() {
        cx.global_mut::<WindowAppearances>().0.remove(&id);
    }
}

fn window_appearance(window: &Window, cx: &App) -> Appearance {
    let id = window.window_handle().window_id();
    cx.try_global::<WindowAppearances>()
        .and_then(|map| map.0.get(&id).copied())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Default)]
pub(super) enum Purpose {
    #[default]
    Time,
    Search {
        english: bool,
    },
    Source {
        english: bool,
    },
    Feedback {
        english: bool,
    },
    Study,
    PlaylistName {
        english: bool,
    },
    ViewerSearch {
        english: bool,
    },
    NoteSearch {
        english: bool,
    },
    FeedDraft {
        english: bool,
    },
    NoteEdit {
        english: bool,
    },
}

pub(crate) struct SingleLine {
    pub focus: FocusHandle,
    pub draft: Draft,
    layout: Option<(ShapedLine, Point<Pixels>)>,
    ime_caret: Option<Bounds<Pixels>>,
    #[cfg(feature = "devtools")]
    pub(crate) caret_queried: bool,
}

impl SingleLine {
    pub(super) fn new(purpose: Purpose, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            draft: Draft {
                purpose,
                ..Draft::default()
            },
            layout: None,
            ime_caret: None,
            #[cfg(feature = "devtools")]
            caret_queried: false,
        }
    }

    fn change(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.layout = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Return marked keys to the input method. In particular, space, arrows
        // and enter must never reach transport while a composition is active.
        let key = &event.keystroke;
        let mods = key.modifiers;
        if self.draft.mark.is_some() || mods.alt {
            return;
        }
        let command = mods.control || mods.platform;
        let mut edited = false;
        match (command, key.key.as_str()) {
            (true, "a") => self.draft.set_selection(0..self.draft.text.len()),
            (true, "c" | "x") => {
                let selection = self.draft.selection();
                if !selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.draft.text[selection].to_owned(),
                    ));
                    if key.key == "x" {
                        self.draft.edit(None, "", false, None);
                        edited = true;
                    }
                }
            }
            (true, "v") => {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.draft.edit(None, &value, false, None);
                    edited = true;
                }
            }
            (_, "left" | "right" | "home" | "end") => self.draft.navigate(
                matches!(key.key.as_str(), "right" | "end"),
                mods.shift,
                command || matches!(key.key.as_str(), "home" | "end"),
            ),
            (_, "backspace" | "delete") => {
                if self.draft.selection().is_empty() {
                    self.draft.navigate(key.key == "delete", true, command);
                }
                self.draft.edit(None, "", false, None);
                edited = true;
            }
            _ => return,
        }
        if edited {
            self.change(window, cx);
        } else {
            window.notify_text_selection_changed(&self.focus);
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn index(&self, mouse: Point<Pixels>) -> Option<usize> {
        let (line, origin) = self.layout.as_ref()?;
        Some(line.closest_index_for_x(mouse.x - origin.x))
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, cx.entity()),
            cx,
        );
        let appearance = window_appearance(window, cx);
        let t = appearance.tokens();
        let style = window.text_style();
        let text = &self.draft.text;
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color: t.text.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text.clone().into(), t.text_md, &[run], None);
        let at = line.x_for_index(self.draft.caret);
        let offset = (at + px(2.) - bounds.size.width).max(px(0.));
        let origin = point(bounds.left() - offset, bounds.top());
        let selection = self.draft.selection();
        let span = |range: Range<usize>, y, height| {
            let x = line.x_for_index(range.start);
            let width = (line.x_for_index(range.end) - x).max(px(1.));
            Bounds::new(point(origin.x + x, y), size(width, height))
        };
        let height = bounds.size.height;
        if !selection.is_empty() {
            let sel_fill = kit::tokens::with_alpha(t.accent, if t.is_light { 0.24 } else { 0.34 });
            window.paint_quad(fill(span(selection, origin.y, height), sel_fill));
        }
        if !text.is_empty() {
            let _ = line.paint(origin, height, gpui::TextAlign::Left, None, window, cx);
        }
        if let Some(mark) = self.draft.mark.clone() {
            window.paint_quad(fill(span(mark, bounds.bottom() - px(1.), px(1.)), t.accent));
        }
        let caret = self
            .focus
            .is_focused(window)
            .then(|| Bounds::new(point(origin.x + at, origin.y), size(px(1.5), height)));
        self.layout = Some((line, origin));
        if let Some(bounds) = caret {
            window.paint_quad(fill(bounds, t.accent));
            // GPUI queries the current input handler on the next frame. Wait
            // for a laid-out caret, and don't enqueue work on each video tick.
            if self.ime_caret != caret {
                window.invalidate_character_coordinates();
            }
        }
        self.ime_caret = caret;
    }
}

// AccessKit needs a text run even for an empty, single-line edit. Its positions
// count selectable characters, not the UTF-16 offsets used by the input method.
fn text_run(text: String, id: NodeId, anchor: usize, caret: usize) -> (Node, TextSelection) {
    let (anchor, caret) = grapheme_selection(&text, anchor, caret);
    let at = |i| TextPosition {
        node: id,
        character_index: text[..i].graphemes(true).count(),
    };
    let selection = TextSelection {
        anchor: at(anchor),
        focus: at(caret),
    };
    let mut run = Node::new(Role::TextRun);
    // Draft rejects any edit that would overflow an AccessKit character length.
    run.set_character_lengths(
        text.graphemes(true)
            .map(|g| g.len() as u8)
            .collect::<Vec<_>>(),
    );
    run.set_value(text);
    (run, selection)
}

fn set_text(draft: &mut Draft, data: Option<&ActionData>) -> bool {
    let Some(ActionData::Value(value)) = data else {
        return false;
    };
    if draft.mark.is_some() {
        return false;
    }
    let end = draft.text.encode_utf16().count();
    draft.edit(Some(0..end), value, false, None);
    true
}

fn select_text(draft: &mut Draft, id: NodeId, selection: TextSelection) -> bool {
    if draft.mark.is_some() {
        return false;
    }
    let offset = |p: TextPosition| {
        if p.node != id {
            return None;
        }
        draft
            .text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .chain([draft.text.len()])
            .nth(p.character_index)
    };
    let (Some(anchor), Some(caret)) = (offset(selection.anchor), offset(selection.focus)) else {
        return false;
    };
    draft.anchor = anchor;
    draft.caret = caret;
    true
}

impl Render for SingleLine {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = window_appearance(window, cx);
        let t = appearance.tokens();
        let field = cx.entity();
        let target = cx.weak_entity();
        let editor = target.clone();
        let (text, anchor, caret) = (self.draft.text.clone(), self.draft.anchor, self.draft.caret);
        let run_id = Rc::new(Cell::new(None));
        let published = run_id.clone();
        let (id, label, hint, hint_id, run_name) = match self.draft.purpose {
            Purpose::Time => (
                "seek-field",
                "跳转时间",
                "示例  01:30、90、45%、+30、-15",
                "time-hint",
                "jump-text",
            ),
            Purpose::Search { english } => (
                "palette-search",
                if english {
                    "Search commands and settings"
                } else {
                    "搜索命令和设置"
                },
                if english {
                    "Search in English or Chinese · ↑↓ Select · Enter Run · F6 Switch regions · Esc Back"
                } else {
                    "中英文搜索 · ↑↓ 选择 · Enter 执行 · F6 切换区域 · Esc 返回"
                },
                "palette-hint",
                "palette-query",
            ),
            Purpose::Source { english } => (
                "source-address",
                if english {
                    "WebDAV folder or direct media URL"
                } else {
                    "WebDAV 目录或媒体直链"
                },
                if english {
                    "Use HTTPS for public hosts, or an IP address and port on your local network. Checking does not connect. Never put an account, password or query in the address."
                } else {
                    "公网使用 HTTPS，内网填写 IP 地址和端口。检查地址时不会连接。请勿在地址里填写账号、密码或查询参数。"
                },
                "source-address-hint",
                "source-address-text",
            ),
            Purpose::Feedback { english } => (
                "feedback-field",
                if english { "Feedback" } else { "反馈内容" },
                if english {
                    "One line, up to 4,000 characters. Omit paths, accounts and credentials."
                } else {
                    "单行，最多 4,000 字。请勿填写路径、账号或凭据。"
                },
                "feedback-hint",
                "feedback-text",
            ),
            Purpose::Study => (
                "study-field",
                "学习笔记",
                "填写一段文字，最多 4,000 字。只有确认后才会写入所选笔记。",
                "study-hint",
                "study-text",
            ),
            Purpose::PlaylistName { english } => (
                "playlist-name",
                if english {
                    "Playlist name"
                } else {
                    "播放列表名称"
                },
                if english {
                    "One line, up to 256 bytes. Enter creates the playlist."
                } else {
                    "单行名称，最多 256 字节。回车创建。"
                },
                "playlist-name-hint",
                "playlist-name-text",
            ),
            Purpose::ViewerSearch { english } => (
                "viewer-find-field",
                if english {
                    "Find in this page's text"
                } else {
                    "查找本页正文"
                },
                if english {
                    "Exact text, up to 240 bytes · Enter next · Shift+Enter previous · Esc close"
                } else {
                    "精确查找，最多 240 字节 · 回车下一处 · Shift+回车上一处 · Esc 关闭"
                },
                "viewer-find-hint",
                "viewer-find-text",
            ),
            Purpose::NoteSearch { english } => (
                "notes-search-field",
                if english {
                    "Search saved notes"
                } else {
                    "搜索已保存笔记"
                },
                if english {
                    "Enter to search, Esc to go back. Up to 240 bytes."
                } else {
                    "回车搜索，Esc 返回。搜索词最多 240 字节。"
                },
                "notes-search-hint",
                "notes-search-text",
            ),
            Purpose::FeedDraft { english } => (
                "feed-draft-field",
                if english {
                    "Private draft for this row"
                } else {
                    "当前转帖的临时草稿"
                },
                if english {
                    "One line, up to 512 bytes. Enter or Esc keeps it in this window."
                } else {
                    "单行最多 512 字节。回车或 Esc 在此窗口保留草稿。"
                },
                "feed-draft-hint",
                "feed-draft-text",
            ),
            Purpose::NoteEdit { english } => (
                "notes-edit-field",
                if english { "Note text" } else { "笔记文字" },
                if english {
                    "One line, up to 4,000 characters. Enter saves this note."
                } else {
                    "请输入单行文字，最多 4,000 字。按回车保存作品。"
                },
                "notes-edit-hint",
                "notes-edit-text",
            ),
        };
        let message = self.draft.error.unwrap_or(hint);
        // The palette frames its own search field and names what it searches.
        let search = matches!(self.draft.purpose, Purpose::Search { .. });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .id(id)
                    .role(Role::TextInput)
                    .accessibility_id(id)
                    .aria_label(label)
                    .aria_description(message)
                    .a11y_synthetic_children(move |tree| {
                        let id = tree.synthetic_node_id(run_name);
                        let (run, selection) = text_run(text, id, anchor, caret);
                        if tree.push_child(id, run) {
                            tree.parent_node().set_text_selection(selection);
                            published.set(Some(id));
                        }
                    })
                    .on_a11y_action(
                        AccessibilityAction::SetTextSelection,
                        move |data, window, cx| {
                            if let (Some(id), Some(ActionData::SetTextSelection(s))) =
                                (run_id.get(), data)
                            {
                                let _ = target.update(cx, |field, cx| {
                                    if select_text(&mut field.draft, id, *s) {
                                        window.notify_text_selection_changed(&field.focus);
                                        cx.notify();
                                    }
                                });
                            }
                        },
                    )
                    .on_a11y_action(AccessibilityAction::SetValue, move |data, window, cx| {
                        let _ = editor.update(cx, |field, cx| {
                            if set_text(&mut field.draft, data) {
                                field.change(window, cx);
                            }
                        });
                    })
                    .track_focus(&self.focus)
                    .map(|v| {
                        if search {
                            v.h(t.control_h_md - px(2.)).py(px(3.))
                        } else {
                            v.h(t.control_h_md + px(4.))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(t.r_sm)
                                .border_1()
                                .border_color(if self.draft.error.is_some() {
                                    t.danger
                                } else {
                                    t.line_strong
                                })
                                .bg(t.bg)
                                .focus(move |v| v.border_color(t.accent))
                        }
                    })
                    .font_family(appearance.font())
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .cursor_text()
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, event: &MouseDownEvent, window, cx| {
                            crate::ui::window_drag::keep_press();
                            window.focus(&view.focus, cx);
                            if view.draft.mark.is_none()
                                && let Some(index) = view.index(event.position)
                            {
                                view.draft.set_selection(index..index);
                                window.notify_text_selection_changed(&view.focus);
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div().size_full().overflow_hidden().child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, (), window, cx| {
                                    field.update(cx, |field, cx| field.paint(bounds, window, cx))
                                },
                            )
                            .size_full(),
                        ),
                    ),
            )
            .when(!search || self.draft.error.is_some(), |v| {
                v.child(
                    div()
                        .id(hint_id)
                        .role(Role::Status)
                        .aria_label(message)
                        .when(
                            matches!(self.draft.purpose, Purpose::Feedback { .. })
                                && self.draft.error.is_some(),
                            |v| {
                                v.accessibility_id(hint_id).a11y_synthetic_children(|tree| {
                                    tree.parent_node().set_live(accesskit::Live::Polite)
                                })
                            },
                        )
                        .text_size(t.text_sm)
                        .text_color(if self.draft.error.is_some() {
                            t.danger
                        } else {
                            t.text_dim
                        })
                        .child(message),
                )
            })
    }
}

impl EntityInputHandler for SingleLine {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.draft.bytes(range);
        *adjusted = Some(self.draft.units(range.clone()));
        Some(self.draft.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.units(self.draft.selection()),
            reversed: self.draft.caret < self.draft.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        units: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.set_selection(self.draft.bytes(units));
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.draft.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft.mark.clone().map(|mark| self.draft.units(mark))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.unmark() {
            self.change(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.edit(range, text, false, None);
        self.change(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.edit(range, text, true, selection);
        self.change(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        units: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin) = self.layout.as_ref()?;
        let r = self.draft.bytes(units);
        let x = |index| (origin.x + line.x_for_index(index)).clamp(bounds.left(), bounds.right());
        let rect = Bounds::from_corners(
            point(x(r.start), bounds.top()),
            point(x(r.end), bounds.bottom()),
        );
        #[cfg(feature = "devtools")]
        if r.is_empty()
            && rect.size.height > px(0.)
            && self
                .ime_caret
                .is_some_and(|caret| caret.origin == rect.origin)
        {
            self.caret_queried = true;
        }
        Some(rect)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.index(point)?;
        Some(self.draft.units(0..index).end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessible_edit_uses_the_same_validation_and_respects_composition() {
        let mut draft = Draft::default();
        draft.edit(None, "时间", true, None);
        let value = ActionData::Value("00:06".into());
        assert!(!set_text(&mut draft, Some(&value)));
        assert_eq!(draft.text, "时间");
        assert_eq!(draft.mark, Some(0..6));
        assert!(draft.unmark());
        assert!(!set_text(&mut draft, Some(&ActionData::NumericValue(6.))));
        assert!(set_text(&mut draft, Some(&value)));
        assert_eq!(draft.text, "00:06");
        for bad in [
            "8\n0".to_string(),
            "\u{2028}8".to_string(),
            "8\u{2029}".to_string(),
            "7".repeat(65),
        ] {
            assert!(set_text(&mut draft, Some(&ActionData::Value(bad.into()))));
            assert!(draft.error.is_some());
            assert_eq!(draft.text, "00:06");
        }
    }

    #[test]
    fn a_partial_composition_selection_exposes_a_whole_grapheme_in_either_direction() {
        for (anchor, caret, expected) in [(1, 3, (0, 1)), (3, 1, (1, 0)), (1, 1, (1, 1))] {
            let (_, selection) = text_run("e\u{301}8".into(), NodeId(10), anchor, caret);
            assert_eq!(
                (
                    selection.anchor.character_index,
                    selection.focus.character_index
                ),
                expected
            );
        }
    }

    #[test]
    fn accessible_selection_preserves_graphemes_and_direction() {
        let sample = "时e\u{301}👩‍💻";
        let mut draft = Draft::default();
        draft.edit(None, sample, false, None);
        let id = NodeId(10);
        let (run, mut selection) = text_run(draft.text.clone(), id, sample.len(), 3);
        assert_eq!(run.value(), Some(sample));
        assert_eq!(run.character_lengths(), &[3, 3, 11]);
        assert_eq!(selection.anchor.character_index, 3);
        assert_eq!(selection.focus.character_index, 1);
        assert!(select_text(&mut draft, id, selection));
        assert_eq!((draft.anchor, draft.caret), (sample.len(), 3));
        assert!(!select_text(&mut draft, NodeId(11), selection));
        selection.focus.character_index = 4;
        assert!(!select_text(&mut draft, id, selection));
        draft.mark = Some(0..3);
        selection.focus.character_index = 0;
        assert!(!select_text(&mut draft, id, selection));
        assert_eq!((draft.anchor, draft.caret), (sample.len(), 3));
        let (empty, at_zero) = text_run(String::new(), id, 0, 0);
        assert!(empty.character_lengths().is_empty());
        assert!(select_text(&mut Draft::default(), id, at_zero));
    }
}
