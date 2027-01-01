//! Read only dialogue timing and inert text. An Events format is local to
//! its section. Style names, effects, paths and attachments are never run.
use super::{Arena, Clock, Cue, MAX_CUES, push, timestamp};

struct Fields {
    start: usize,
    end: usize,
    text: usize,
}

impl Fields {
    const LEGACY: Self = Self {
        start: 1,
        end: 2,
        text: 9,
    };

    fn parse(format: &str) -> Option<Self> {
        let (mut start, mut end, mut text) = (None, None, None);
        for (index, name) in format.split(',').map(str::trim).enumerate() {
            if text.is_some() || name.is_empty() {
                return None;
            }
            let slot = if name.eq_ignore_ascii_case("Start") {
                &mut start
            } else if name.eq_ignore_ascii_case("End") {
                &mut end
            } else if name.eq_ignore_ascii_case("Text") {
                &mut text
            } else {
                continue;
            };
            if slot.replace(index).is_some() {
                return None;
            }
        }
        Some(Self {
            start: start?,
            end: end?,
            text: text?,
        })
    }

    fn dialogue<'a>(&self, mut rest: &'a str) -> Option<(i64, i64, &'a str)> {
        let (mut start, mut end) = (None, None);
        for index in 0..self.text {
            let comma = rest.as_bytes().iter().position(|&b| b == b',')?;
            let field = &rest[..comma];
            rest = &rest[comma + 1..];
            if index == self.start {
                start = Some(timestamp(field.trim_ascii(), Clock::Ass)?);
            } else if index == self.end {
                end = Some(timestamp(field.trim_ascii(), Clock::Ass)?);
            }
        }
        Some((start?, end?, rest))
    }
}

fn drawing_mode(tags: &str, mut drawing: bool) -> bool {
    let mut depth = 0usize;
    for (index, ch) in tags.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '\\' if depth == 0 => {
                if let Some(after_p) = tags[index + 1..].strip_prefix('p')
                    && !after_p
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic)
                {
                    let arg = after_p.split('\\').next().unwrap_or("").trim_ascii();
                    if arg.is_empty() {
                        drawing = false;
                    } else if let Ok(mode) = arg.parse::<u32>() {
                        drawing = mode > 0;
                    }
                }
            }
            _ => {}
        }
    }
    drawing
}

fn plain_text<'a>(raw: &'a str, plain: &'a mut String) -> &'a str {
    if !raw.as_bytes().contains(&b'{') && !raw.as_bytes().contains(&b'\\') {
        return raw;
    }
    plain.clear();
    let mut chars = raw.chars();
    let mut drawing = false;
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if let Some((tags, rest)) = chars.as_str().split_once('}') {
                    drawing = drawing_mode(tags, drawing);
                    chars = rest.chars();
                } else if !drawing {
                    plain.push('{');
                }
            }
            _ if drawing => {}
            '\\' => match chars.as_str().chars().next() {
                Some(code @ ('n' | 'N' | 'h')) => {
                    chars.next();
                    plain.push(if code == 'h' { ' ' } else { '\n' });
                }
                _ => plain.push('\\'),
            },
            _ => plain.push(ch),
        }
    }
    plain.as_str()
}

pub(super) fn dialogues(text: &str, arena: &mut Arena) -> Option<Vec<Cue>> {
    let mut lines = text.trim().lines().map(super::fast_trim);
    if !lines.next()?.eq_ignore_ascii_case("[Script Info]") {
        return None;
    }
    let mut cues = Vec::with_capacity((text.len() / 48).min(MAX_CUES));
    let mut scratch = String::new();
    let (mut events, mut fields) = (false, Fields::LEGACY);
    for line in lines {
        if line.starts_with('[') {
            if line.eq_ignore_ascii_case("[Fonts]") || line.eq_ignore_ascii_case("[Graphics]") {
                return None;
            }
            events = line.eq_ignore_ascii_case("[Events]");
            fields = Fields::LEGACY;
            continue;
        }
        let Some((tag, value)) = line.split_once(':') else {
            continue;
        };
        let tag = tag.trim_end();
        if tag.eq_ignore_ascii_case("Video File") || tag.eq_ignore_ascii_case("Audio File") {
            return None;
        }
        if events {
            if tag == "Dialogue" || tag.eq_ignore_ascii_case("Dialogue") {
                let (start, end, raw) = fields.dialogue(value)?;
                push(&mut cues, arena, start, end, plain_text(raw, &mut scratch))?;
            } else if tag.eq_ignore_ascii_case("Format") {
                fields = Fields::parse(value)?;
            }
        }
    }
    Some(cues)
}
