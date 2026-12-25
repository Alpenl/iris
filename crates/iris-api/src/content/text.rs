//! Text inputs are explicitly tagged. Only structured spans may ask the host
//! to invoke a plugin action or seek the active media.
use serde::{Deserialize, Serialize};

/// Each Markdown value is a complete document, never a streaming fragment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextContent {
    Plain { text: String },
    Markdown { text: String },
    Blocks { blocks: Vec<TextBlock> },
}

impl TextContent {
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Plain { text: text.into() }
    }

    pub fn markdown(text: impl Into<String>) -> Self {
        Self::Markdown { text: text.into() }
    }

    pub fn spans(&self) -> impl Iterator<Item = &TextSpan> {
        let blocks: &[TextBlock] = match self {
            Self::Blocks { blocks } => blocks,
            _ => &[],
        };
        blocks.iter().flat_map(|block| &block.spans)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextBlock {
    #[serde(default)]
    pub kind: BlockKind,
    pub spans: Vec<TextSpan>,
}

/// Block formatting is relative to the current UI size. List depth starts at one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum BlockKind {
    #[default]
    Paragraph,
    Heading {
        level: u8,
    },
    Quote,
    ListItem {
        depth: u8,
        ordinal: Option<u32>,
    },
    Code,
    Image,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSpan {
    /// Display text, or accessible and copyable alternative text for an image.
    pub text: String,
    #[serde(default, skip_serializing_if = "SpanStyle::is_plain")]
    pub style: SpanStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<InlineImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<TextAction>,
}

impl TextSpan {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpanStyle {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub strike: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mono: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub accent: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// An action keeps the look of the text around it, for a sentence that is
    /// clickable as a whole. Only the pointer shows it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
}

impl SpanStyle {
    fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

/// Dimensions are logical pixels. A missing or denied thumbnail preserves
/// the specified box. The URL never grants permission to fetch an image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineImage {
    pub url: String,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextAction {
    Plugin { action_id: String },
    Link { url: String },
    Seek { seconds: f64 },
}
