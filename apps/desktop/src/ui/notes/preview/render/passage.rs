//! Wrapped text whose links can be clicked, focused and read aloud.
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
use std::sync::Arc;

const REACH: Pixels = px(3.);

pub(super) struct Passage {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    links: Option<Arc<[Link]>>,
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
        let styled = if rich.is_plain() {
            StyledText::new(rich.text.clone())
        } else {
            let mono = SharedString::from(t.font_mono);
            let (mut highlights, mut fonts, mut at) =
                (Vec::with_capacity(rich.runs.len()), Vec::new(), 0);
            for &(len, mark) in &rich.runs {
                let range = at..at + len;
                at = range.end;
                if mark.0 == 0 {
                    continue;
                }
                if mark.has(Mark::CODE | Mark::STAMP) {
                    fonts.push((range.clone(), mono.clone()));
                }
                highlights.push((
                    range,
                    HighlightStyle {
                        color: mark.has(Mark::LINK).then(|| t.accent.into()),
                        font_weight: mark.has(Mark::BOLD).then_some(FontWeight::BOLD),
                        font_style: mark.has(Mark::ITALIC).then_some(FontStyle::Italic),
                        background_color: mark.has(Mark::CODE).then(|| t.surface_raised.into()),
                        strikethrough: mark.has(Mark::STRIKE).then(|| StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        }),
                        ..Default::default()
                    },
                ));
            }
            StyledText::new(rich.text.clone())
                .with_highlights(highlights)
                .with_font_family_overrides(fonts)
        };
        Self {
            id,
            text: rich.text.clone(),
            styled,
            links: rich.links.clone(),
            level,
            t,
            english,
            open,
        }
    }

    fn links(&self) -> &[Link] {
        self.links.as_deref().unwrap_or(&[])
    }

    fn parts(&self) -> Vec<Vec<Bounds<Pixels>>> {
        let links = self.links();
        let mut parts = vec![Vec::new(); links.len()];
        if links.is_empty() {
            return parts;
        }
        let layout = self.styled.layout();
        let (height, mut origin) = (layout.line_height(), layout.bounds().origin);
        let (mut start, mut first, mut rows) = (0, 0, Vec::new());
        for line in layout.line_layouts() {
            let text = &line.unwrapped_layout;
            rows.clear();
            rows.push((0, px(0.)));
            rows.extend(line.wrap_boundaries.iter().map(|w| {
                let g = &text.runs[w.run_ix].glyphs[w.glyph_ix];
                (g.index, g.position.x)
            }));
            rows.push((line.len(), text.width));
            let end = start + line.len();
            while links.get(first).is_some_and(|l| l.range.end <= start) {
                first += 1;
            }
            for (at, link) in links.iter().enumerate().skip(first) {
                if link.range.start >= end {
                    break;
                }
                let (from, to) = (
                    link.range.start.saturating_sub(start),
                    link.range.end.min(end) - start,
                );
                let (left, right) = (text.x_for_index(from), text.x_for_index(to));
                let row = rows[..rows.len() - 1]
                    .partition_point(|r| r.0 <= from)
                    .saturating_sub(1);
                for (row, pair) in rows.windows(2).enumerate().skip(row) {
                    let [(begin, x), (finish, limit)] = *pair else {
                        break;
                    };
                    if begin >= to {
                        break;
                    }
                    let l = if from > begin { left } else { x };
                    let r = if to < finish { right } else { limit };
                    parts[at].push(Bounds::new(
                        origin + point(l - x, height * row as f32),
                        size(r - l, height),
                    ));
                }
            }
            origin.y += line.size(height).height;
            start = end + 1;
        }
        parts
    }

    fn hit(&self, at: usize, part: usize, area: Bounds<Pixels>) -> AnyElement {
        let (t, link) = (self.t, &self.links()[at]);
        let target = SharedString::from(link.target.clone());
        let (open, click) = (self.open.clone(), target.clone());
        let base = div()
            .id(("note-link", ((at as u64) << 32) | (part as u64)))
            .w(area.size.width)
            .h(area.size.height)
            .rounded(t.r_xs)
            .border_1()
            .border_color(rgba(0))
            .cursor_pointer()
            .hover(move |s| s.bg(t.accent_tint))
            .on_click(move |_, window, cx| open(&click, window, cx));
        if part > 0 {
            return base.into_any_element();
        }
        let open = self.open.clone();
        base.role(Role::Link)
            .accessibility_id(format!("{}-link-{at}", self.id))
            .aria_label(spoken(link, &self.text[link.range.clone()], self.english))
            .tab_index(0)
            .focus_visible(move |s| s.border_color(t.accent))
            .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                open(&target, w, cx)
            })
            .into_any_element()
    }
}

pub(super) fn spoken(link: &Link, text: &str, english: bool) -> String {
    let (zh, en) = match Destination::parse(&link.target) {
        Some(Destination::Time { .. }) => ("跳到", "Jump to"),
        Some(Destination::Point { .. }) => ("在图片上查看", "Show on photo:"),
        Some(Destination::Note(_)) => ("打开笔记", "Open note"),
        _ => ("打开", "Open"),
    };
    let verb = if english { en } else { zh };
    if text.as_bytes().contains(&b'\n') {
        format!("{verb} {}", text.replace('\n', " "))
    } else {
        format!("{verb} {text}")
    }
}

#[derive(Default)]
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
        let mut placed = Placed::default();
        for (at, parts) in self.parts().into_iter().enumerate() {
            for (part, b) in parts.into_iter().enumerate() {
                let area = Bounds::new(
                    b.origin - point(REACH, px(0.)),
                    b.size + size(REACH * 2., px(0.)),
                );
                if self.links()[at].stamp {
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
            let inset = label.size.height * 0.1;
            let quad = Bounds::new(
                label.origin + point(px(0.), inset),
                label.size - size(px(0.), inset * 2.),
            );
            window.paint_quad(fill(quad, self.t.accent_tint).corner_radii(self.t.r_xs));
        }
        self.styled
            .paint(None, inspector, bounds, state, &mut (), window, cx);
        placed.hits.iter_mut().for_each(|h| h.paint(window, cx));
    }
}
