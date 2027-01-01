//! A window is the picture and one column of content. The column stands to the
//! right of the picture, and below it in a narrow window. It never covers the
//! picture. This holds the rules only, no windows.

/// The picture and its controls need as much beside the column.
pub const PICTURE_MIN: f32 = 480.;
pub const MINIMUM: f32 = 320.;
const MAXIMUM: f32 = 960.;
const DEFAULT: f32 = 400.;
const PICTURE_RATIO: f32 = 0.64;
const MIN_SHARE: f32 = 0.4;
const MAX_SHARE: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Form {
    Beside,
    Below,
}

/// Where the column stands, and its width or height there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seat {
    pub form: Form,
    pub size: f32,
    pub maximum: f32,
}

impl Seat {
    pub fn remaining(self, [width, height]: [f32; 2]) -> [f32; 2] {
        match self.form {
            Form::Beside => [width - self.size, height],
            Form::Below => [width, height - self.size],
        }
    }
}

struct Resize {
    start: f32,
    initial: f32,
    width: f32,
    maximum: f32,
}

/// The width of the column, chosen by its grip or left at the default.
pub struct Width {
    manual: Option<f32>,
    resize: Option<Resize>,
}

impl Width {
    pub const fn new() -> Self {
        Self {
            manual: None,
            resize: None,
        }
    }

    fn wanted(&self) -> f32 {
        self.resize
            .as_ref()
            .map(|resize| resize.width)
            .or(self.manual)
            .unwrap_or(DEFAULT)
    }

    /// Where the column stands in a window of this size.
    pub fn seat(&self, [width, height]: [f32; 2]) -> Seat {
        let room = width - PICTURE_MIN;
        if room >= MINIMUM {
            let maximum = room.min(MAXIMUM);
            return Seat {
                form: Form::Beside,
                size: self.wanted().min(maximum),
                maximum,
            };
        }
        // A wide picture and its controls keep their height above the column.
        let picture = (width * PICTURE_RATIO).clamp(height * MIN_SHARE, height * MAX_SHARE);
        Seat {
            form: Form::Below,
            size: height - picture,
            maximum: height - picture,
        }
    }

    /// Width of the window in which the column stands beside a picture of
    /// this width.
    pub fn window_for(&self, picture: f32) -> f32 {
        picture.max(PICTURE_MIN) + self.wanted()
    }

    /// Inverse of `seat` when fitting a movie. A column below the picture
    /// needs enough width for its usual ratio or enough height for the
    /// minimum share in a tall window.
    pub fn fit(&self, [width, height]: [f32; 2], available_width: f32) -> [f32; 2] {
        if available_width >= PICTURE_MIN + MINIMUM {
            [self.window_for(width).min(available_width), height]
        } else if height <= available_width * PICTURE_RATIO {
            [
                width.max(height / PICTURE_RATIO).min(available_width),
                height / MAX_SHARE,
            ]
        } else {
            [width.min(available_width), height / MIN_SHARE]
        }
    }

    pub fn resizing(&self) -> bool {
        self.resize.is_some()
    }

    pub fn set(&mut self, width: f32, seat: Seat) {
        if width.is_finite() {
            self.cancel();
            let next = within(width, seat.maximum);
            if next != seat.size {
                self.manual = Some(next);
            }
        }
    }

    pub fn auto(&mut self) {
        self.resize = None;
        self.manual = None;
    }

    pub fn begin(&mut self, x: f32, seat: Seat) {
        if x.is_finite() {
            self.resize = Some(Resize {
                start: x,
                initial: seat.size,
                width: seat.size,
                maximum: seat.maximum,
            });
        }
    }

    /// The column grows as the pointer goes left.
    pub fn drag(&mut self, x: f32) -> bool {
        let Some((start, initial, maximum)) = self
            .resize
            .as_ref()
            .filter(|_| x.is_finite())
            .map(|resize| (resize.start, resize.initial, resize.maximum))
        else {
            return false;
        };
        let width = within(initial + start - x, maximum);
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

fn within(width: f32, maximum: f32) -> f32 {
    width.min(maximum).max(MINIMUM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_column_stands_beside_a_wide_picture_and_below_a_narrow_one() {
        let width = Width::new();
        let seat = width.seat([1440., 720.]);
        assert_eq!((seat.form, seat.size), (Form::Beside, 400.));
        // It gives way down to its minimum before it moves below.
        let squeezed = width.seat([800., 720.]);
        assert_eq!((squeezed.form, squeezed.size), (Form::Beside, 320.));
        assert_eq!(width.seat([799., 720.]).form, Form::Below);
    }

    #[test]
    fn the_picture_always_keeps_its_room() {
        for window in 200..2000 {
            let window = window as f32;
            let seat = Width::new().seat([window, 700.]);
            match seat.form {
                Form::Beside => assert!(window - seat.size >= PICTURE_MIN),
                Form::Below => assert!((279.9..=420.1).contains(&seat.size)),
            }
        }
        // A tall window leaves the rest to the column.
        let tall = Width::new().seat([620., 960.]);
        assert!((960. - tall.size - 620. * 0.64).abs() < 0.1);
    }

    #[test]
    fn a_wider_window_keeps_the_picture_as_wide_as_it_was() {
        let width = Width::new();
        assert_eq!(width.window_for(900.), 1300.);
        let window = width.window_for(300.);
        assert_eq!(width.seat([window, 600.]).form, Form::Beside);
    }

    #[test]
    fn a_grip_keeps_its_width_within_the_seat_and_forgets_a_cancelled_drag() {
        let mut width = Width::new();
        let at = |width: &Width, window| width.seat([window, 720.]);
        let wide = at(&width, 1800.);
        assert_eq!((wide.size, wide.maximum), (400., 960.));
        width.begin(1400., wide);
        assert!(width.resizing());
        assert!(width.drag(1290.));
        assert_eq!(at(&width, 1800.).size, 510.);
        assert!(width.cancel());
        assert!(!width.drag(1200.));
        assert_eq!(at(&width, 1800.), wide);
        width.begin(1400., wide);
        assert!(width.drag(1300.));
        width.finish();
        assert_eq!(at(&width, 1800.).size, 500.);
        assert!(!width.resizing());
        width.set(f32::NAN, wide);
        assert_eq!(at(&width, 1800.).size, 500.);
        // A narrow window limits the width without forgetting it.
        let narrow = at(&width, 900.);
        assert_eq!(narrow.size, 420.);
        width.set(999., narrow);
        width.begin(480., narrow);
        width.finish();
        assert_eq!(at(&width, 1800.).size, 500.);
        width.set(100., wide);
        assert_eq!(at(&width, 1800.).size, MINIMUM);
        width.auto();
        assert_eq!(at(&width, 1800.), wide);
    }
}
