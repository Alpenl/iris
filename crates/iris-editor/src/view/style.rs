//! Everything the host decides about looks and wording.
use gpui::{Font, Hsla, Pixels, SharedString, font, px, rgb, rgba};

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub font: Font,
    pub ui_font: Font,
    pub code_font: Font,
    pub size: Pixels,
    pub line_height: Pixels,
    pub line_numbers: bool,
    /// How much larger than the text a first-level heading is. Lower levels
    /// come closer to the text.
    pub heading: f32,
    /// The widest the text gets. Wider views center it.
    pub measure: Option<Pixels>,
    pub background: Hsla,
    pub raised: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub dim: Hsla,
    pub code: Hsla,
    pub link: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    pub current_line: Hsla,
    pub matched: Hsla,
}

impl Default for Style {
    fn default() -> Self {
        let mono = if cfg!(target_os = "macos") {
            "Menlo"
        } else if cfg!(target_os = "windows") {
            "Consolas"
        } else {
            "monospace"
        };
        Self {
            font: font(mono),
            code_font: font(mono),
            ui_font: font(".SystemUIFont"),
            size: px(14.),
            line_height: px(26.),
            line_numbers: true,
            heading: 1.,
            measure: None,
            background: rgb(0x1b1a18).into(),
            raised: rgb(0x22211d).into(),
            border: rgb(0x35332e).into(),
            text: rgb(0xe9e5dd).into(),
            dim: rgb(0x8d887e).into(),
            code: rgb(0xc9b99a).into(),
            link: rgb(0xf0743e).into(),
            caret: rgb(0xf0743e).into(),
            selection: rgba(0xf0743e4d).into(),
            current_line: rgba(0xffffff08).into(),
            matched: rgba(0xf0743e33).into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Labels {
    pub editor: SharedString,
    pub find: SharedString,
    pub replace: SharedString,
    pub replace_all: SharedString,
    pub previous: SharedString,
    pub next: SharedString,
    pub close: SharedString,
    pub no_match: SharedString,
    /// Follows the number of folded lines.
    pub folded: SharedString,
}

impl Labels {
    pub fn chinese() -> Self {
        Self {
            editor: "正文".into(),
            find: "查找".into(),
            replace: "替换".into(),
            replace_all: "全部替换".into(),
            previous: "上一个".into(),
            next: "下一个".into(),
            close: "关闭".into(),
            no_match: "没有找到".into(),
            folded: "行".into(),
        }
    }

    pub fn english() -> Self {
        Self {
            editor: "Text".into(),
            find: "Find".into(),
            replace: "Replace".into(),
            replace_all: "Replace all".into(),
            previous: "Previous".into(),
            next: "Next".into(),
            close: "Close".into(),
            no_match: "No results".into(),
            folded: "lines".into(),
        }
    }
}
