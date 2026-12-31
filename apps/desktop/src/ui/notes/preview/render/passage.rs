//! Wrapped text whose links can be clicked, focused and read aloud.
//!
//! GPUI's own interactive text only knows the mouse. Here every link gets a
//! real element, placed over its words once the lines are known.
use super::{
    super::inline::{Link, Mark, Rich},
    Open,
};
use crate::ui::{kit::ThemeTokens, notes::Destination};
use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Element, ElementId, FontStyle, FontWeight,
    GlobalElementId, HighlightStyle, InspectorElementId, LayoutId, Pixels, Role, SharedString,
    StrikethroughStyle, StyledText, Window, accesskit, div, fill, point, prelude::*, px, rgba,
    size,
};

/// How far a label reaches past its text on each side.
const REACH: Pixels = px(3.);

pub(super) struct Passage {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    links: Vec<Link>,
    level: Option<u8>,
    t: ThemeTokens,
    english: bool,
    open: Open,
}

impl Passage {
    pub fn new(
        id: ElementId,
        rich: &Rich,
        level: Option<u8>,
        t: ThemeTokens,
        english: bool,
        open: Open,
    ) -> Self {
        let mut highlights = Vec::new();
        let mut fonts = Vec::new();
        let mut at = 0;
        for (len, mark) in &rich.runs {
            let range = at..at + len;
            at = range.end;
            if *mark == Mark::default() {
                continue;
            }
            if mark.code || mark.stamp {
                fonts.push((range.clone(), SharedString::from(t.font_mono)));
            }
            highlights.push((
                range,
                HighlightStyle {
                    color: mark.link.then(|| t.accent.into()),
                    font_weight: mark.bold.then_some(FontWeight::BOLD),
                    font_style: mark.italic.then_some(FontStyle::Italic),
                    background_color: mark.code.then(|| t.surface_raised.into()),
                    strikethrough: mark.strike.then(|| StrikethroughStyle {
                        thickness: px(1.),
                        color: None,
                    }),
                    ..Default::default()
                },
            ));
        }
        Self {
            id,
            text: rich.text.clone(),
            styled: StyledText::new(rich.text.clone())
                .with_highlights(highlights)
                .with_font_family_overrides(fonts),
            links: rich.links.clone(),
            level,
            t,
            english,
            open,
        }
    }

    /// Where each link is drawn. One that wraps has a part on every line.
    fn parts(&self) -> Vec<Vec<Bounds<Pixels>>> {
        let mut parts = vec![Vec::new(); self.links.len()];
        if self.links.is_empty() {
            return parts;
        }
        let layout = self.styled.layout();
        let height = layout.line_height();
        let mut origin = layout.bounds().origin;
        let mut start = 0;
        let mut first = 0;
        for line in layout.line_layouts() {
            let text = &line.unwrapped_layout;
            // Byte and position where each visual row begins, then the end.
            let mut rows = vec![(0, px(0.))];
            rows.extend(line.wrap_boundaries.iter().map(|wrap| {
                let glyph = &text.runs[wrap.run_ix].glyphs[wrap.glyph_ix];
                (glyph.index, glyph.position.x)
            }));
            rows.push((line.len(), text.width));
            let end = start + line.len();
            while self.links.get(first).is_some_and(|l| l.range.end <= start) {
                first += 1;
            }
            for (at, link) in self.links.iter().enumerate().skip(first) {
                if link.range.start >= end {
                    break;
                }
                let from = link.range.start.saturating_sub(start);
                let to = link.range.end.min(end) - start;
                let (left, right) = (text.x_for_index(from), text.x_for_index(to));
                let row = rows[..rows.len() - 1].partition_point(|r| r.0 <= from) - 1;
                for (row, pair) in rows.windows(2).enumerate().skip(row) {
                    let [(begin, x), (finish, limit)] = *pair else {
                        break;
                    };
                    if begin >= to {
                        break;
                    }
                    let left = if from > begin { left } else { x };
                    let right = if to < finish { right } else { limit };
                    parts[at].push(Bounds::new(
                        origin + point(left - x, height * row as f32),
                        size(right - left, height),
                    ));
                }
            }
            origin.y += line.size(height).height;
            start = end + 1;
        }
        parts
    }

    fn hit(&self, at: usize, part: usize, area: Bounds<Pixels>) -> AnyElement {
        let t = self.t;
        let link = &self.links[at];
        let target = SharedString::from(link.target.clone());
        let (open, click) = (self.open.clone(), target.clone());
        let base = div()
            .id(("note-link", (at << 32) | part))
            .w(area.size.width)
            .h(area.size.height)
            .rounded(t.r_xs)
            .border_1()
            .border_color(rgba(0))
            .cursor_pointer()
            .hover(move |s| s.bg(t.accent_tint))
            .on_click(move |_, window, cx| open(&click, window, cx));
        // One stop per link for the keyboard and the screen reader.
        if part > 0 {
            return base.into_any_element();
        }
        let open = self.open.clone();
        base.role(Role::Link)
            .accessibility_id(format!("{}-link-{at}", self.id))
            .aria_label(spoken(link, &self.text[link.range.clone()], self.english))
            .tab_index(0)
            .focus_visible(move |s| s.border_color(t.accent))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                open(&target, window, cx);
            })
            .into_any_element()
    }
}

pub(super) fn spoken(link: &Link, text: &str, english: bool) -> String {
    let text = text.replace('\n', " ");
    let verb = match Destination::parse(&link.target) {
        Some(Destination::Time(_)) if english => "Jump to",
        Some(Destination::Time(_)) => "跳到",
        Some(Destination::Point(_)) if english => "Show on photo:",
        Some(Destination::Point(_)) => "在图片上查看",
        Some(Destination::Note(_)) if english => "Open note",
        Some(Destination::Note(_)) => "打开笔记",
        _ if english => "Open",
        _ => "打开",
    };
    format!("{verb} {text}")
}

pub(super) struct Placed {
    labels: Vec<Bounds<Pixels>>,
    hits: Vec<AnyElement>,
}

impl Element for Passage {
    type RequestLayoutState = ();
    type PrepaintState = Placed;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(if self.level.is_some() {
            Role::Heading
        } else {
            Role::Label
        })
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        if let Some(level) = self.level {
            node.set_level(level.into());
            node.set_label(self.text.to_string());
        } else {
            node.set_value(self.text.to_string());
        }
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled.request_layout(None, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Placed {
        self.styled
            .prepaint(None, inspector, bounds, state, window, cx);
        let mut placed = Placed {
            labels: Vec::new(),
            hits: Vec::new(),
        };
        for (at, parts) in self.parts().into_iter().enumerate() {
            for (part, bounds) in parts.into_iter().enumerate() {
                let area = Bounds::new(
                    bounds.origin - point(REACH, px(0.)),
                    bounds.size + size(REACH * 2., px(0.)),
                );
                if self.links[at].stamp {
                    placed.labels.push(area);
                }
                let mut hit = self.hit(at, part, area);
                hit.prepaint_as_root(area.origin, area.size.map(Into::into), window, cx);
                placed.hits.push(hit);
            }
        }
        placed
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        placed: &mut Placed,
        window: &mut Window,
        cx: &mut App,
    ) {
        for label in &placed.labels {
            // Lines are taller than the text, so labels keep apart.
            let inset = label.size.height * 0.1;
            let label = Bounds::new(
                label.origin + point(px(0.), inset),
                label.size - size(px(0.), inset * 2.),
            );
            window.paint_quad(fill(label, self.t.accent_tint).corner_radii(self.t.r_xs));
        }
        self.styled
            .paint(None, inspector, bounds, state, &mut (), window, cx);
        for hit in &mut placed.hits {
            hit.paint(window, cx);
        }
    }
}
