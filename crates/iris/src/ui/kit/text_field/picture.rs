use super::super::text_buffer::{AreaState, markdown::Crop};
use super::*;

#[derive(Clone, Copy)]
pub(in crate::ui) struct PictureDrag {
    version: (u64, u64),
    pub offset: usize,
    origin: Point<Pixels>,
    rect: Bounds<Pixels>,
    edge: (i8, i8),
    pub crop: Option<Crop>,
    pub percent: u8,
}
impl Crop {
    fn rect(self, r: Bounds<Pixels>) -> Bounds<Pixels> {
        let [x, y, right, bottom] = self.0.map(|n| n as f32 / 10000.);
        Bounds::new(
            r.origin + point(r.size.width * x, r.size.height * y),
            size(r.size.width * (right - x), r.size.height * (bottom - y)),
        )
    }
    fn adjust(self, (hx, hy): (i8, i8), dx: i32, dy: i32) -> Self {
        let [mut x, mut y, mut r, mut b] = self.0.map(i32::from);
        if hx == 0 && hy == 0 {
            let dx = dx.clamp(-x, 10000 - r);
            let dy = dy.clamp(-y, 10000 - b);
            x += dx;
            r += dx;
            y += dy;
            b += dy;
        } else {
            if hx < 0 {
                x = (x + dx).clamp(0, r - 300)
            } else if hx > 0 {
                r = (r + dx).clamp(x + 300, 10000)
            }
            if hy < 0 {
                y = (y + dy).clamp(0, b - 300)
            } else if hy > 0 {
                b = (b + dy).clamp(y + 300, 10000)
            }
        }
        Self([x as u16, y as u16, r as u16, b as u16])
    }
}
fn handles(rect: Bounds<Pixels>, crop: bool) -> impl Iterator<Item = ((i8, i8), Point<Pixels>)> {
    [
        (-1, -1),
        (1, -1),
        (-1, 1),
        (1, 1),
        (0, -1),
        (1, 0),
        (0, 1),
        (-1, 0),
    ]
    .into_iter()
    .take(if crop { 8 } else { 4 })
    .map(move |(x, y)| {
        (
            (x, y),
            rect.origin
                + point(
                    rect.size.width * ((x + 1) as f32 / 2.),
                    rect.size.height * ((y + 1) as f32 / 2.),
                ),
        )
    })
}
impl PictureDrag {
    pub fn start(input: &TextInputState, pos: Point<Pixels>) -> Option<Self> {
        let frame = input.selected_frame()?;
        let area = input.area.as_ref()?;
        let rect = area.scroll.image_rect.get()?;
        let crop = area
            .crop
            .filter(|(offset, _)| *offset == frame.offset)
            .map(|(_, c)| c);
        let active = crop.map_or(rect, |c| c.rect(rect));
        let edge = handles(active, crop.is_some())
            .find(|(_, p)| (pos.x - p.x).abs() <= px(7.) && (pos.y - p.y).abs() <= px(7.))
            .map(|(edge, _)| edge)
            .or_else(|| (crop.is_some() && active.contains(&pos)).then_some((0, 0)))?;
        Some(Self {
            version: area.version(),
            offset: frame.offset,
            origin: pos,
            rect,
            edge,
            crop,
            percent: frame.picture.percent,
        })
    }
    pub(super) fn matches(&self, area: &AreaState) -> bool {
        self.version == area.version()
            && !area.source_mode
            && area.crop.map(|(at, _)| at) == self.crop.map(|_| self.offset)
    }
    pub fn update(&mut self, input: &mut TextInputState, pos: Point<Pixels>) -> bool {
        if input.marked_range.is_some() || !input.area.as_ref().is_some_and(|a| self.matches(a)) {
            return false;
        }
        let Some(frame) = input.selected_frame().filter(|f| f.offset == self.offset) else {
            return false;
        };
        let delta = pos - self.origin;
        let dx = delta.x / self.rect.size.width;
        let dy = delta.y / self.rect.size.height;
        if let Some(crop) = self.crop {
            let next = crop.adjust(
                self.edge,
                (dx.clamp(-1., 1.) * 10000.).round() as i32,
                (dy.clamp(-1., 1.) * 10000.).round() as i32,
            );
            input.area.as_mut().unwrap().crop = Some((self.offset, next));
        } else {
            let x = dx * self.edge.0 as f32;
            let y = dy * self.edge.1 as f32;
            let diff = if x.abs() > y.abs() { x } else { y };
            self.percent = ((1. + diff) * frame.picture.percent as f32)
                .round()
                .clamp(10., 100.) as u8;
        }
        true
    }

    pub fn finish(mut self, input: &mut TextInputState, pos: Point<Pixels>) -> bool {
        self.update(input, pos)
            && self.crop.is_none()
            && input.edit_frame(|frame| frame.picture.percent = self.percent)
    }
}
pub(super) fn paint_handles(w: &mut Window, rect: Bounds<Pixels>, crop: Option<Crop>, color: Rgba) {
    let active = if let Some(crop) = crop {
        let a = crop.rect(rect);
        let shade = gpui::rgba(0x00000099);
        for (origin, extent) in [
            (
                rect.origin,
                size(rect.size.width, a.origin.y - rect.origin.y),
            ),
            (
                point(rect.origin.x, a.bottom()),
                size(rect.size.width, rect.bottom() - a.bottom()),
            ),
            (
                point(rect.origin.x, a.origin.y),
                size(a.origin.x - rect.origin.x, a.size.height),
            ),
            (
                point(a.right(), a.origin.y),
                size(rect.right() - a.right(), a.size.height),
            ),
        ] {
            w.paint_quad(fill(Bounds::new(origin, extent), shade));
        }
        for i in [1. / 3., 2. / 3.] {
            w.paint_quad(fill(
                Bounds::new(
                    a.origin + point(a.size.width * i, px(0.)),
                    size(px(1.), a.size.height),
                ),
                gpui::rgba(0xffffff80),
            ));
            w.paint_quad(fill(
                Bounds::new(
                    a.origin + point(px(0.), a.size.height * i),
                    size(a.size.width, px(1.)),
                ),
                gpui::rgba(0xffffff80),
            ));
        }
        a
    } else {
        rect
    };
    w.paint_quad(
        gpui::outline(active, color, gpui::BorderStyle::Solid)
            .corner_radii(px(2.))
            .border_widths(px(1.5)),
    );
    for (_, p) in handles(active, crop.is_some()) {
        let bounds = Bounds::new(p - point(px(3.), px(3.)), size(px(6.), px(6.)));
        w.paint_quad(
            fill(bounds, gpui::rgb(0xffffff))
                .corner_radii(px(1.))
                .border_widths(px(1.))
                .border_color(color),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn selected_image() -> TextInputState {
        let mut field = TextInputState::document(
            format!("![视频帧](attachment:{})", "a".repeat(64)),
            false,
            4096,
        );
        field.area.as_mut().unwrap().markdown = true;
        field.select_all();
        field
            .area
            .as_mut()
            .unwrap()
            .scroll
            .image_rect
            .set(Some(Bounds::new(
                Point::default(),
                size(px(100.), px(100.)),
            )));
        field
    }
    #[test]
    fn stale_drag_cannot_restore_a_crop_after_undo_or_field_replacement() {
        let mut field = selected_image();
        let pending = Some((0, Crop::default()));
        field.area.as_mut().unwrap().crop = pending;
        let mut drag = PictureDrag::start(&field, Point::default()).unwrap();
        let next = point(px(15.), px(10.));
        assert!(drag.update(&mut field, next));
        let mut other = selected_image();
        other.area.as_mut().unwrap().crop = pending;
        assert!(!drag.update(&mut other, next));
        assert!(field.finish_crop(true).unwrap());
        assert!(field.undo());
        assert!(field.area.as_ref().unwrap().crop.is_none());
        field.area.as_mut().unwrap().crop = pending;
        assert!(!drag.update(&mut field, next));
        assert_eq!(field.area.as_ref().unwrap().crop, pending);
    }
    #[test]
    fn resize_preview_cannot_commit_over_quota() {
        let mut field = selected_image();
        field.area.as_mut().unwrap().limit = field.text().len();
        let mut drag = PictureDrag::start(&field, Point::default()).unwrap();
        let next = point(px(25.), px(0.));
        assert!(drag.update(&mut field, next));
        assert_eq!(drag.percent, 75);
        assert!(!drag.finish(&mut field, next));
        assert!(field.area.as_ref().unwrap().overflow);
        assert_eq!(field.selected_frame().unwrap().picture.percent, 100);
        assert!(!field.undo());
    }
    #[test]
    fn crop_box_moves_without_distortion_and_never_inverts() {
        let c = Crop([500, 500, 8000, 7000]);
        assert_eq!(c.adjust((0, 0), -1000, 4000).0, [0, 3500, 7500, 10000]);
        assert_eq!(c.adjust((-1, 0), 9000, 0).0, [7700, 500, 8000, 7000]);
        assert_eq!(c.adjust((1, 1), -8000, -8000).0, [500, 500, 800, 800]);
    }
}
