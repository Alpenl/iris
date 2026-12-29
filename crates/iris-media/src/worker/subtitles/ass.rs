//! Read only dialogue timing and inert text. An Events format is local to
//! its section. Style names, effects, paths and attachments are never run.
use super::{Clock, Cue, push, timestamp};

struct Fields {
    start: usize,
    end: usize,
    text: usize,
}

impl Fields {
    // Headerless event lists use the original ten-column ASS/SSA layout.
    const LEGACY: Self = Self {
        start: 1,
        end: 2,
        text: 9,
    };

    fn parse(format: &str) -> Option<Self> {
        let (mut start, mut end, mut text) = (None, None, None);
        for (index, name) in format.split(',').map(str::trim).enumerate() {
            // The final field owns every remaining comma in the dialogue.
            if text.is_some() || name.is_empty() {
                return None;
            }
            let field = if name.eq_ignore_ascii_case("Start") {
                &mut start
            } else if name.eq_ignore_ascii_case("End") {
                &mut end
            } else if name.eq_ignore_ascii_case("Text") {
                &mut text
            } else {
                continue;
            };
            if field.replace(index).is_some() {
                return None;
            }
        }
        Some(Self {
            start: start?,
            end: end?,
            text: text?,
        })
    }

    fn dialogue<'a>(&self, value: &'a str) -> Option<(i64, i64, &'a str)> {
        let mut fields = value.splitn(self.text + 1, ',');
        let (mut start, mut end) = (None, None);
        for index in 0..self.text {
            let field = fields.next()?;
            if index == self.start {
                start = Some(timestamp(field.trim(), Clock::Ass)?);
            } else if index == self.end {
                end = Some(timestamp(field.trim(), Clock::Ass)?);
            }
        }
        Some((start?, end?, fields.next()?))
    }
}

fn drawing_mode(tags: &str, mut drawing: bool) -> bool {
    // Plain comments such as {p1} are not tags. A nested transform or a
    // position/clip argument must not turn following prose into geometry.
    let mut depth = 0usize;
    for (index, ch) in tags.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '\\' if depth == 0 => {
                if let Some(mode) = tags[index + 1..]
                    .strip_prefix('p')
                    .and_then(|v| v.split('\\').next()?.trim().parse::<u32>().ok())
                {
                    drawing = mode > 0;
                }
            }
            _ => {}
        }
    }
    drawing
}

fn plain_text(raw: &str) -> Option<String> {
    let mut plain = String::new();
    let mut chars = raw.chars();
    let mut drawing = false;
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let (tags, rest) = chars.as_str().split_once('}')?;
                drawing = drawing_mode(tags, drawing);
                chars = rest.chars();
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
    Some(plain)
}

pub(super) fn dialogues(text: &str) -> Option<Vec<Cue>> {
    let mut lines = text.trim().lines().map(str::trim);
    if !lines.next()?.eq_ignore_ascii_case("[Script Info]") {
        return None;
    }
    let mut cues = Vec::new();
    let mut events = false;
    let mut fields = Fields::LEGACY;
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
        if !events {
            continue;
        }
        if tag.eq_ignore_ascii_case("Format") {
            fields = Fields::parse(value)?;
        } else if tag.eq_ignore_ascii_case("Dialogue") {
            let (start, end, raw) = fields.dialogue(value)?;
            push(&mut cues, start, end, &plain_text(raw)?)?;
        }
    }
    Some(cues)
}
