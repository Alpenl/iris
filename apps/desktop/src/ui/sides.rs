//! What is played is chosen on one side of the picture, and tools stand on the
//! other. A panel has its own room while the picture keeps enough of it, and
//! lies on the picture otherwise. This holds the rules only, no windows.

/// Files and lists.
pub const FILES: usize = 0;
/// Notes and plugin panels.
pub const TOOLS: usize = 1;

/// A narrower picture keeps the whole window and gets the panel on top.
/// The controls need as much beside a panel that lies on the picture.
pub const PICTURE_MIN: f32 = 480.;
/// Picture left to press beside two panels, and beside a single one.
const PRESS_MIN: f32 = 160.;
const EDGE_MIN: f32 = 64.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Form {
    Docked,
    Over,
}

/// What one open panel asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    pub wanted: f32,
    pub minimum: f32,
    pub maximum: f32,
    /// Never takes room of its own, such as in fullscreen.
    pub over: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seat {
    pub form: Form,
    pub width: f32,
    pub maximum: f32,
}

/// Space around tools that lie on a picture without a frame.
pub const CARD_EDGE: f32 = 16.;

/// `None` for a panel that is closed, or waits until the window is wider.
pub type Seats = [Option<Seat>; 2];

/// The panel opened first keeps its room. The one opened last lies on the
/// picture when both do not fit, and stands alone when too little is left.
pub fn seats(window: f32, sides: [Option<Side>; 2], newest: usize) -> Seats {
    let mut seats = [None; 2];
    let mut docked = 0.;
    let mut taken = 0.;
    for panel in [1 - newest, newest] {
        let Some(side) = sides[panel] else { continue };
        let room = window - PICTURE_MIN - docked;
        let seat = if !side.over && room >= side.minimum {
            side.seat(Form::Docked, room)
        } else {
            let free = if taken > 0. { PRESS_MIN } else { EDGE_MIN };
            side.seat(Form::Over, window - taken - free)
        };
        if seat.form == Form::Docked {
            docked += seat.width;
        }
        taken += seat.width;
        seats[panel] = Some(seat);
    }
    let crowded = seats.iter().zip(&sides).any(|(seat, side)| {
        seat.zip(*side)
            .is_some_and(|(seat, side)| seat.width < side.minimum)
    });
    if crowded && sides.iter().all(Option::is_some) {
        let mut alone = [None; 2];
        alone[newest] = sides[newest];
        return self::seats(window, alone, newest);
    }
    seats
}

impl Side {
    fn seat(self, form: Form, room: f32) -> Seat {
        let maximum = room.min(self.maximum).max(0.);
        Seat {
            form,
            width: self.wanted.min(maximum),
            maximum,
        }
    }
}

struct Resize {
    start: f32,
    initial: f32,
    width: f32,
    maximum: f32,
}

/// The width of one panel, chosen by its grip or left at the default.
pub struct Width {
    default: f32,
    pub minimum: f32,
    maximum: f32,
    manual: Option<f32>,
    resize: Option<Resize>,
}

impl Width {
    const fn new(default: f32, minimum: f32, maximum: f32) -> Self {
        Self {
            default,
            minimum,
            maximum,
            manual: None,
            resize: None,
        }
    }

    pub const fn files() -> Self {
        Self::new(300., 216., 520.)
    }

    pub const fn tools() -> Self {
        Self::new(400., 320., 960.)
    }

    pub fn side(&self, over: bool) -> Side {
        Side {
            wanted: self
                .resize
                .as_ref()
                .map(|resize| resize.width)
                .or(self.manual)
                .unwrap_or(self.default),
            minimum: self.minimum,
            maximum: self.maximum,
            over,
        }
    }

    pub fn resizing(&self) -> bool {
        self.resize.is_some()
    }

    pub fn set(&mut self, width: f32, seat: Seat) {
        if width.is_finite() {
            self.cancel();
            let next = self.within(width, seat.maximum);
            if next != seat.width {
                self.manual = Some(next);
            }
        }
    }

    fn within(&self, width: f32, maximum: f32) -> f32 {
        width.min(maximum).max(self.minimum)
    }

    pub fn auto(&mut self) {
        self.resize = None;
        self.manual = None;
    }

    pub fn begin(&mut self, x: f32, seat: Seat) {
        if x.is_finite() {
            self.resize = Some(Resize {
                start: x,
                initial: seat.width,
                width: seat.width,
                maximum: seat.maximum,
            });
        }
    }

    /// A panel on the right grows as the pointer goes left.
    pub fn drag(&mut self, x: f32, right: bool) -> bool {
        let Some((start, initial, maximum)) = self
            .resize
            .as_ref()
            .filter(|_| x.is_finite())
            .map(|resize| (resize.start, resize.initial, resize.maximum))
        else {
            return false;
        };
        let delta = if right { start - x } else { x - start };
        let width = self.within(initial + delta, maximum);
        if let Some(resize) = &mut self.resize {
            resize.width = width;
        }
        true
    }

    pub fn finish(&mut self) {
        if let Some(resize) = self.resize.take()
            && resize.width != resize.initial
        {
            self.manual = Some(resize.width);
        }
    }

    pub fn cancel(&mut self) -> bool {
        self.resize.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(window: f32, over: bool, newest: usize) -> Seats {
        let sides = [Width::files().side(over), Width::tools().side(over)];
        seats(window, sides.map(Some), newest)
    }

    fn drawn(seats: Seats) -> [Option<(Form, f32)>; 2] {
        seats.map(|seat| seat.map(|seat| (seat.form, seat.width)))
    }

    #[test]
    fn a_wide_window_keeps_the_picture_between_both_panels() {
        let both = [Some((Form::Docked, 300.)), Some((Form::Docked, 400.))];
        assert_eq!(drawn(open(1180., false, TOOLS)), both);
        assert_eq!(drawn(open(1180., false, FILES)), both);
        // The one opened last gives way first, down to its minimum.
        let squeezed = [Some((Form::Docked, 300.)), Some((Form::Docked, 320.))];
        assert_eq!(drawn(open(1100., false, TOOLS)), squeezed);
    }

    #[test]
    fn the_panel_opened_last_lies_on_the_picture_when_both_do_not_fit() {
        let seats = open(1000., false, TOOLS);
        assert_eq!(seats[FILES].unwrap().form, Form::Docked);
        assert_eq!(seats[TOOLS].unwrap().form, Form::Over);
        assert_eq!(seats[TOOLS].unwrap().width, 400.);
        let seats = open(1000., false, FILES);
        assert_eq!(seats[TOOLS].unwrap().form, Form::Docked);
        assert_eq!(seats[FILES].unwrap().form, Form::Over);
    }

    #[test]
    fn a_narrow_window_shows_one_panel_and_leaves_picture_to_press() {
        for newest in [FILES, TOOLS] {
            let seats = open(640., false, newest);
            assert!(seats[1 - newest].is_none());
            assert_eq!(seats[newest].unwrap().form, Form::Over);
        }
        for window in 200..1400 {
            let window = window as f32;
            for newest in [FILES, TOOLS] {
                let seats = open(window, false, newest);
                assert!(seats[newest].is_some());
                let of = |form| -> f32 {
                    let shown = seats.iter().flatten().filter(|seat| seat.form == form);
                    shown.map(|seat| seat.width).sum()
                };
                let (docked, over) = (of(Form::Docked), of(Form::Over));
                assert!(docked == 0. || window - docked >= PICTURE_MIN);
                assert!(window - docked - over >= EDGE_MIN);
            }
        }
    }

    #[test]
    fn a_window_made_wider_brings_back_the_panel_that_waited() {
        assert!(open(640., false, TOOLS)[FILES].is_none());
        assert!(open(1180., false, TOOLS)[FILES].is_some());
    }

    #[test]
    fn fullscreen_panels_take_no_room_from_the_picture() {
        let both = [Some((Form::Over, 300.)), Some((Form::Over, 400.))];
        assert_eq!(drawn(open(1920., true, TOOLS)), both);
    }

    #[test]
    fn a_grip_keeps_its_width_within_the_seat_and_forgets_a_cancelled_drag() {
        let mut width = Width::files();
        let seat = |width: &Width, window| {
            seats(window, [Some(width.side(false)), None], FILES)[FILES].unwrap()
        };
        let wide = seat(&width, 1800.);
        assert_eq!((wide.width, wide.maximum), (300., 520.));
        width.begin(300., wide);
        assert!(width.resizing());
        assert!(width.drag(410., false));
        assert_eq!(seat(&width, 1800.).width, 410.);
        assert!(width.cancel());
        assert!(!width.drag(320., false));
        assert_eq!(seat(&width, 1800.), wide);
        width.begin(1500., wide);
        assert!(width.drag(1300., true));
        width.finish();
        assert_eq!(seat(&width, 1800.).width, 500.);
        assert!(!width.resizing());
        width.set(f32::NAN, wide);
        assert_eq!(seat(&width, 1800.).width, 500.);
        width.set(999., wide);
        assert_eq!(seat(&width, 1800.).width, 520.);
        // A narrow window limits the width without forgetting it.
        let narrow = seat(&width, 800.);
        assert_eq!(narrow.width, 320.);
        width.set(999., narrow);
        width.begin(320., narrow);
        width.finish();
        assert_eq!(seat(&width, 1800.).width, 520.);
        width.auto();
        assert_eq!(seat(&width, 1800.), wide);
    }
}
