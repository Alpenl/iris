//! Decode Markdown on the control actor before any command reaches a slot,
//! including component projections. Output uses exactly the structured-text
//! validator and renderer. No parser, network I/O or URL dispatch in paint.
use crate::url_resolver::{TransportKind, normalize_url};
use iris_api::{
    content::{BlockKind, InlineImage, SpanStyle, TextAction, TextBlock, TextContent, TextSpan},
    v2::{ErrorCode, MESSAGE_LIMIT},
};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

const SOURCE_BYTES: usize = 16 * 1024;
const EXPANDED_BYTES: usize = 32 * 1024;
const BLOCKS: usize = 128;
const SPANS: usize = 512;
const LINES: usize = 1024;
const LINKS: usize = 64;
const IMAGES: usize = 32;
const DEPTH: usize = 16;
const URL_BYTES: usize = 4096;
const ALT_BYTES: usize = 512;

fn address(url: &str) -> Result<(), ErrorCode> {
    super::single_line(url, URL_BYTES)?;
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(ErrorCode::InvalidArgument);
    };
    if !matches!(scheme, "https" | "http") || rest.starts_with(['/', '?', '#']) {
        return Err(ErrorCode::Denied);
    }
    normalize_url(url, TransportKind::Http).map(|_| ())
}

/// A single reply may contain many independent documents. Its raw input is
/// already bounded by the ABI. Limit the *new* typed bodies to one message
/// in aggregate, including repeated destinations, style records and escapes.
/// This budget is shared before a reply splits into component and UI queues.
pub(super) struct Expansion {
    remaining: usize,
    pub(super) rejected: Option<ErrorCode>,
}

impl Expansion {
    pub(super) fn new() -> Self {
        Self {
            remaining: MESSAGE_LIMIT,
            rejected: None,
        }
    }

    pub(super) fn admit(&mut self, content: &mut TextContent) -> Result<(), ErrorCode> {
        // An earlier rejected document rules out publishing the reply. Avoid
        // further expansion, but still validate explicit actions and URLs.
        if self.rejected.is_some() && matches!(content, TextContent::Markdown { .. }) {
            return Ok(());
        }
        match self.prepare(content) {
            Err(code @ (ErrorCode::QuotaExceeded | ErrorCode::InvalidArgument)) => {
                self.rejected.get_or_insert(code);
                Ok(())
            }
            other => other,
        }
    }

    fn prepare(&mut self, content: &mut TextContent) -> Result<(), ErrorCode> {
        if let TextContent::Markdown { text } = content {
            let parsed = parse(text)?;
            validate(&parsed)?;
            let bytes = crate::json_len(&parsed, self.remaining)?;
            self.remaining -= bytes;
            *content = parsed;
            Ok(())
        } else {
            validate(content)
        }
    }
}

fn validate(content: &TextContent) -> Result<(), ErrorCode> {
    match content {
        TextContent::Plain { text } => {
            super::text(text, SOURCE_BYTES)?;
            if text.matches('\n').count() >= LINES {
                return Err(ErrorCode::QuotaExceeded);
            }
            Ok(())
        }
        TextContent::Markdown { .. } => Err(ErrorCode::BadState),
        TextContent::Blocks { blocks } => {
            if blocks.len() > BLOCKS {
                return Err(ErrorCode::QuotaExceeded);
            }
            let mut budget = Budget::default();
            let mut lines = blocks.len();
            for block in blocks {
                match block.kind {
                    BlockKind::Heading { level: 1..=6 }
                    | BlockKind::ListItem { depth: 1..=8, .. }
                    | BlockKind::Paragraph
                    | BlockKind::Code
                    | BlockKind::Quote => {}
                    BlockKind::Image
                        if block.spans.len() == 1 && block.spans[0].image.is_some() => {}
                    _ => return Err(ErrorCode::InvalidArgument),
                }
                for span in &block.spans {
                    budget.charge(span)?;
                    super::text(&span.text, SOURCE_BYTES)?;
                    lines += span.text.matches('\n').count();
                    if lines > LINES {
                        return Err(ErrorCode::QuotaExceeded);
                    }
                    if span.style.accent && span.style.muted {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    if let Some(image) = &span.image {
                        if span.text.trim().is_empty()
                            || !(8..=640).contains(&image.width)
                            || !(8..=480).contains(&image.height)
                        {
                            return Err(ErrorCode::InvalidArgument);
                        }
                        super::single_line(&span.text, ALT_BYTES)?;
                        address(&image.url)?;
                    }
                    if let Some(action) = &span.action {
                        if span.text.trim().is_empty() {
                            return Err(ErrorCode::InvalidArgument);
                        }
                        match action {
                            TextAction::Link { url } => address(url)?,
                            TextAction::Plugin { action_id } => super::identifier(action_id)?,
                            TextAction::Seek { seconds } => {
                                if !seconds.is_finite() || *seconds < 0.0 {
                                    return Err(ErrorCode::InvalidArgument);
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

// Count repeated reference destinations and image alt text in the expanded
// document, not just source bytes. Charge during conversion before retaining.
#[derive(Default)]
struct Budget {
    bytes: usize,
    spans: usize,
    links: usize,
    images: usize,
}
impl Budget {
    fn charge(&mut self, span: &TextSpan) -> Result<(), ErrorCode> {
        self.spans += 1;
        self.bytes += span.text.len();
        if let Some(image) = &span.image {
            self.images += 1;
            self.bytes += image.url.len();
        }
        if let Some(action) = &span.action {
            self.links += 1;
            self.bytes += match action {
                TextAction::Link { url } => url.len(),
                TextAction::Plugin { action_id } => action_id.len(),
                TextAction::Seek { .. } => 8,
            };
        }
        if self.bytes > EXPANDED_BYTES
            || self.spans > SPANS
            || self.links > LINKS
            || self.images > IMAGES
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Document {
    blocks: Vec<TextBlock>,
    current: Option<TextBlock>,
    budget: Budget,
    list: Vec<Option<u32>>,
    quote_depth: usize,
    style: SpanStyle,
    link: Option<String>,
    separate: bool,
}

impl Document {
    fn block(&mut self) -> &mut TextBlock {
        self.current.get_or_insert_with(|| TextBlock {
            kind: if self.quote_depth > 0 {
                BlockKind::Quote
            } else {
                BlockKind::Paragraph
            },
            spans: Vec::new(),
        })
    }

    fn start(&mut self, kind: BlockKind) -> Result<(), ErrorCode> {
        self.finish()?;
        self.current = Some(TextBlock {
            kind,
            spans: Vec::new(),
        });
        Ok(())
    }

    fn finish(&mut self) -> Result<(), ErrorCode> {
        if let Some(mut block) = self.current.take() {
            if self.blocks.len() >= BLOCKS {
                return Err(ErrorCode::QuotaExceeded);
            }
            if block.kind == BlockKind::Paragraph
                && let [only] = block.spans.as_mut_slice()
                && let Some(image) = &mut only.image
            {
                block.kind = BlockKind::Image;
                image.width = 160;
                image.height = 120;
            }
            self.blocks.push(block);
        }
        Ok(())
    }

    fn push(&mut self, text: &str, image: Option<InlineImage>) -> Result<(), ErrorCode> {
        if text.is_empty() {
            return Ok(());
        }
        let style = self.style;
        // Merge parser fragments split by entities, not adjacent link nodes.
        if !self.separate
            && image.is_none()
            && let Some(prev) = self.current.as_mut().and_then(|b| b.spans.last_mut())
            && prev.style == style
            && prev.image.is_none()
        {
            self.budget.bytes += text.len();
            if self.budget.bytes > EXPANDED_BYTES {
                return Err(ErrorCode::QuotaExceeded);
            }
            prev.text.push_str(text);
            return Ok(());
        }
        self.separate = false;
        let span = TextSpan {
            text: text.to_owned(),
            style,
            image,
            action: self.link.clone().map(|url| TextAction::Link { url }),
        };
        self.budget.charge(&span)?;
        self.block().spans.push(span);
        Ok(())
    }
}

fn parse(source: &str) -> Result<TextContent, ErrorCode> {
    super::text(source, SOURCE_BYTES)?;
    let mut doc = Document::default();
    let mut depth = 0usize;
    let mut styles = Vec::new();
    let mut alt: Option<(usize, String, Option<InlineImage>)> = None;
    let events = Parser::new_ext(source, Options::ENABLE_STRIKETHROUGH).into_offset_iter();
    for (event, range) in events {
        match &event {
            Event::Start(_) => {
                depth += 1;
                if depth > DEPTH {
                    return Err(ErrorCode::QuotaExceeded);
                }
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or(ErrorCode::InvalidArgument)?,
            _ => {}
        }
        // Image children are plain alternative text. Never interpret embedded
        // links or images as actions, even in a nested image description.
        if let Some((start, text, _)) = &mut alt {
            match event {
                Event::End(TagEnd::Image) if depth == *start => {
                    let (_, text, image) = alt.take().ok_or(ErrorCode::InvalidArgument)?;
                    let text = if text.trim().is_empty() {
                        "▧"
                    } else {
                        text.as_str()
                    };
                    doc.push(text, image)?;
                }
                Event::Text(value)
                | Event::Code(value)
                | Event::Html(value)
                | Event::InlineHtml(value) => {
                    if text.len() + value.len() > ALT_BYTES {
                        return Err(ErrorCode::QuotaExceeded);
                    }
                    text.push_str(&value);
                }
                Event::HardBreak | Event::SoftBreak => text.push(' '),
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    doc.start(BlockKind::Heading { level: level as u8 })?
                }
                Tag::BlockQuote(_) => {
                    doc.finish()?;
                    doc.quote_depth += 1;
                }
                Tag::CodeBlock(_) => doc.start(BlockKind::Code)?,
                Tag::List(ordinal) => {
                    doc.finish()?;
                    if doc.list.len() >= 8 {
                        return Err(ErrorCode::QuotaExceeded);
                    }
                    doc.list.push(
                        ordinal
                            .map(u32::try_from)
                            .transpose()
                            .map_err(|_| ErrorCode::InvalidArgument)?,
                    );
                }
                Tag::Item => {
                    let ordinal = doc.list.last_mut().ok_or(ErrorCode::InvalidArgument)?;
                    let n = *ordinal;
                    if let Some(i) = ordinal {
                        *i = i.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?;
                    }
                    doc.start(BlockKind::ListItem {
                        depth: doc.list.len() as u8,
                        ordinal: n,
                    })?;
                }
                Tag::Strong | Tag::Emphasis | Tag::Strikethrough => {
                    styles.push(doc.style);
                    match tag {
                        Tag::Strong => doc.style.bold = true,
                        Tag::Emphasis => doc.style.italic = true,
                        _ => doc.style.strike = true,
                    }
                }
                Tag::Image { dest_url, .. } => {
                    let image = address(&dest_url).ok().map(|()| InlineImage {
                        url: dest_url.into_string(),
                        width: 20,
                        height: 20,
                    });
                    alt = Some((depth - 1, String::new(), image));
                }
                Tag::Link { dest_url, .. } => {
                    doc.separate = true;
                    doc.link = address(&dest_url).ok().map(|()| dest_url.into_string());
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::Item
                | TagEnd::HtmlBlock => doc.finish()?,
                TagEnd::BlockQuote(_) => {
                    doc.finish()?;
                    doc.quote_depth = doc
                        .quote_depth
                        .checked_sub(1)
                        .ok_or(ErrorCode::InvalidArgument)?;
                }
                TagEnd::List(_) => {
                    doc.finish()?;
                    doc.list.pop().ok_or(ErrorCode::InvalidArgument)?;
                }
                TagEnd::Link => {
                    doc.link = None;
                    doc.separate = true;
                }
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                    doc.style = styles.pop().ok_or(ErrorCode::InvalidArgument)?;
                }
                _ => {}
            },
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => doc.push(&s, None)?,
            Event::Code(s) => {
                let was_mono = doc.style.mono;
                doc.style.mono = true;
                doc.push(&s, None)?;
                doc.style.mono = was_mono;
            }
            Event::HardBreak | Event::SoftBreak => doc.push("\n", None)?,
            Event::Rule => {
                doc.finish()?;
                doc.push(&source[range], None)?;
                doc.finish()?;
            }
            _ => doc.push(&source[range], None)?,
        }
    }
    doc.finish()?;
    Ok(TextContent::Blocks { blocks: doc.blocks })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(source: &str) -> TextContent {
        let mut content = TextContent::markdown(source);
        Expansion::new().prepare(&mut content).unwrap();
        content
    }

    #[test]
    fn markdown_preserves_runs_images_lists_and_literal_html() {
        let c = prepared(
            "# 中文\n\n> **a** *b* ~~c~~ `d`\n\n1. [one](https://example.org)\n2. ![图](https://img.example.org/i)\n\n<script>alert(1)</script>\n\n~~~\nabc\n~~~",
        );
        let TextContent::Blocks { blocks } = &c else {
            panic!()
        };
        assert_eq!(blocks[0].kind, BlockKind::Heading { level: 1 });
        assert_eq!(blocks[1].kind, BlockKind::Quote);
        assert!(blocks[1].spans[0].style.bold);
        assert!(c.spans().any(|s| s.style.italic && s.text == "b"));
        assert!(c.spans().any(|s| s.style.strike && s.text == "c"));
        assert!(c.spans().any(|s| s.style.mono && s.text == "d"));
        assert_eq!(
            blocks[3].kind,
            BlockKind::ListItem {
                depth: 1,
                ordinal: Some(2)
            }
        );
        assert!(c.spans().any(|s| s.image.is_some() && s.text == "图"));
        assert!(c.spans().any(|s| s.text.contains("<script>")));
        assert_eq!(blocks.last().unwrap().kind, BlockKind::Code);
    }

    #[test]
    fn only_explicit_markdown_resolves_addresses_and_never_creates_guest_actions() {
        let mut literal = TextContent::plain("[read](https://example.org)");
        Expansion::new().prepare(&mut literal).unwrap();
        assert_eq!(literal.spans().count(), 0);
        let c = prepared(
            "[js](javascript&#58;alert) [local](file:///etc) [cmd](iris://seek) ![alt](data:image/png,x) [one](https://a.org)[two](https://a.org)",
        );
        assert_eq!(c.spans().filter(|s| s.action.is_some()).count(), 2);
        for span in c.spans() {
            assert!(span.image.is_none());
            if let Some(action) = &span.action {
                assert!(matches!(action, TextAction::Link { url } if url == "https://a.org"));
                assert!(matches!(span.text.as_str(), "one" | "two"));
            }
        }
    }

    #[test]
    fn expansion_counts_only_new_bodies_at_the_exact_json_limit() {
        let source = "## 字\n\n**\"quoted\"**";
        let mut typed = prepared(source);
        let bytes = serde_json::to_vec(&typed).unwrap().len();
        let mut expansion = Expansion::new();
        expansion.remaining = bytes;
        expansion.prepare(&mut TextContent::plain("abc")).unwrap();
        expansion.prepare(&mut typed).unwrap();
        assert_eq!(expansion.remaining, bytes);
        let mut first = TextContent::markdown(source);
        expansion.prepare(&mut first).unwrap();
        assert_eq!(first, typed);
        assert_eq!(expansion.remaining, 0);
        let mut second = TextContent::markdown(source);
        assert_eq!(
            expansion.prepare(&mut second),
            Err(ErrorCode::QuotaExceeded)
        );
        assert_eq!(second, TextContent::markdown(source));
    }

    #[test]
    fn limits_apply_before_and_after_reference_expansion() {
        assert_eq!(
            validate(&TextContent::plain("\n".repeat(LINES))),
            Err(ErrorCode::QuotaExceeded)
        );
        for source in [
            "x".repeat(SOURCE_BYTES + 1),
            format!("```\n{}\n```", "x\n".repeat(LINES)),
            format!("{}x", "> ".repeat(DEPTH + 1)),
            "x\n\n".repeat(BLOCKS + 1),
            format!(
                "{}\n\n[a]: https://a.org/{}",
                "[a] ".repeat(20),
                "x".repeat(2048)
            ),
            "![alt](https://a.org)".repeat(IMAGES + 1),
        ] {
            let mut content = TextContent::markdown(&source);
            assert_eq!(
                Expansion::new().prepare(&mut content),
                Err(ErrorCode::QuotaExceeded)
            );
            assert_eq!(content, TextContent::markdown(source));
        }
    }

    #[test]
    fn structured_text_rejects_invalid_actions_styles_and_empty_alternatives() {
        let invalid = |span| {
            let c = TextContent::Blocks {
                blocks: vec![TextBlock {
                    kind: BlockKind::Paragraph,
                    spans: vec![span],
                }],
            };
            assert!(validate(&c).is_err());
        };
        invalid(TextSpan {
            text: "t".into(),
            action: Some(TextAction::Seek { seconds: f64::NAN }),
            ..Default::default()
        });
        invalid(TextSpan {
            text: "t".into(),
            action: Some(TextAction::Link {
                url: "file:///x".into(),
            }),
            ..Default::default()
        });
        invalid(TextSpan {
            text: "t".into(),
            style: SpanStyle {
                accent: true,
                muted: true,
                ..Default::default()
            },
            ..Default::default()
        });
        invalid(TextSpan {
            image: Some(InlineImage {
                url: "https://a.org".into(),
                width: 16,
                height: 16,
            }),
            ..Default::default()
        });
    }
}
