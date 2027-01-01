//! GPUI supplies logical coordinates relative to the selected display on
//! AppKit and desktop coordinates on Windows. Never compare two screens'
//! coordinates if the original monitor has a stable identity.
use crate::ui::side::{Form, PICTURE_MIN, Width};

pub type Size = (f32, f32);
pub type DisplayKey = [u8; 16];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn valid(self) -> bool {
        // Reject nonfinite or unrepresentable coordinates before native
        // rounding. f32 cannot represent individual points above 2^24.
        self.w > 0.
            && self.h > 0.
            && [
                self.x,
                self.y,
                self.w,
                self.h,
                self.x + self.w,
                self.y + self.h,
            ]
            .into_iter()
            .all(|n| n.abs() < (1 << f32::MANTISSA_DIGITS) as f32)
    }

    pub fn center(self) -> Size {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }

    pub fn centered(self, (w, h): Size) -> Self {
        let (cx, cy) = self.center();
        Self::new(cx - w / 2., cy - h / 2., w, h)
    }

    fn overlap(self, b: Self) -> f32 {
        ((self.x + self.w).min(b.x + b.w) - self.x.max(b.x)).max(0.)
            * ((self.y + self.h).min(b.y + b.h) - self.y.max(b.y)).max(0.)
    }

    pub fn near(self, other: Self, tolerance: f32) -> bool {
        (self.x - other.x).abs() <= tolerance
            && (self.y - other.y).abs() <= tolerance
            && (self.w - other.w).abs() <= tolerance
            && (self.h - other.h).abs() <= tolerance
    }

    /// Use the current workspace after a resolution, dock or monitor change.
    /// A window that no longer intersects the screen is easier to find in
    /// the center than hard against the edge it disappeared behind.
    pub fn constrain(self, work: Self, min: Size) -> Self {
        let w = self.w.max(min.0).min(work.w);
        let h = self.h.max(min.1).min(work.h);
        if self.overlap(work) == 0. {
            return work.centered((w, h));
        }
        Self::new(
            self.x.clamp(work.x, work.x + (work.w - w)),
            self.y.clamp(work.y, work.y + (work.h - h)),
            w,
            h,
        )
    }
}

/// What the column beside the picture added to the window, so that closing it
/// gives exactly that back.
#[derive(Debug, Default)]
pub struct Growth(Option<Part>);

#[derive(Clone, Copy, Debug)]
struct Part {
    /// How far the window had to move to have room.
    moved: f32,
    added: f32,
    /// Window width that goes with both.
    width: f32,
}

impl Growth {
    pub fn expanded(&self) -> bool {
        self.0.is_some()
    }

    /// Resolve the *current* column at dispatch. Reopening before a queued
    /// close runs must not widen an already expanded frame a second time.
    pub fn column(&mut self, frame: Rect, work: Rect, column: Option<&Width>) -> Rect {
        match column {
            Some(_) if self.expanded() => frame,
            Some(column) => self.add(frame, column.window_for(frame.w), work),
            None => self.take(frame).unwrap_or(frame),
        }
    }

    /// What was added, unless another width was chosen since. That one is kept.
    fn part(&self, frame: Rect) -> Option<Part> {
        self.0.filter(|part| (frame.w - part.width).abs() <= 1.)
    }

    /// The frame with `width`, or as much of it as the screen has. It grows to
    /// the right, and the picture moves only as far as it must.
    pub fn add(&mut self, frame: Rect, width: f32, work: Rect) -> Rect {
        let width = width.min(work.w).max(frame.w);
        let x = frame.x.min(work.x + work.w - width).max(work.x);
        self.0 = Some(Part {
            moved: x - frame.x,
            added: width - frame.w,
            width,
        });
        Rect::new(x, frame.y, width, frame.h)
    }

    pub fn take(&mut self, frame: Rect) -> Option<Rect> {
        let back = self.part(frame).map(|_| self.without(frame));
        self.0 = None;
        back
    }

    /// Iris resized the window and left the column its room.
    pub fn follow(&mut self, from: Rect, to: Rect, column: Option<&Width>) {
        self.0 = self.part(from).and_then(|part| {
            let column = column?;
            if (to.w - from.w).abs() <= 1. {
                return Some(part);
            }
            // A different display can squeeze the column or put it below
            // the picture. The old offset and width no longer describe it.
            let seat = column.seat([to.w, to.h]);
            (seat.form == Form::Beside).then_some(Part {
                width: to.w,
                added: seat.size,
                moved: 0.,
            })
        });
    }

    /// The frame to come back to when the column is closed.
    pub fn without(&self, frame: Rect) -> Rect {
        self.part(frame).map_or(frame, |part| {
            Rect::new(frame.x - part.moved, frame.y, frame.w - part.added, frame.h)
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Screen {
    pub uuid: Option<DisplayKey>,
    pub work: Rect,
}

impl Screen {
    pub fn new(uuid: Option<DisplayKey>, work: Rect) -> Self {
        // GPUI 0.3's X11 backend returns the nil UUID for every X screen.
        // It cannot identify a display after hot-plug or across launches.
        Self {
            uuid: uuid.filter(|key| *key != [0; 16]),
            work,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Saved {
    pub normal: Rect,
    pub display: Option<DisplayKey>,
    pub mode: Mode,
}

/// The primary screen is first. Without a UUID, overlap can locate a
/// normal frame but cannot by itself justify taking over a whole display.
pub fn restore(
    saved: Option<Saved>,
    screens: &[Screen],
    default: Size,
    min: Size,
) -> Option<(usize, Saved)> {
    let primary = screens.iter().position(|screen| screen.work.valid())?;
    let valid = saved.filter(|s| s.normal.valid());
    let matched = valid.and_then(|s| {
        if s.display.is_some() || s.mode != Mode::Windowed {
            // Repeated display keys cannot select a unique monitor. Without
            // one, a sliver can remain after unplugging another screen, and
            // displays using local coordinates can overlap.
            let (x, y) = s.normal.center();
            let mut candidates = screens.iter().enumerate().filter(|(_, d)| {
                let work = d.work;
                if !work.valid() {
                    return false;
                }
                if let Some(id) = s.display {
                    return d.uuid == Some(id);
                }
                (work.x..work.x + work.w).contains(&x) && (work.y..work.y + work.h).contains(&y)
            });
            let (index, _) = candidates.next()?;
            return candidates.next().is_none().then_some(index);
        }
        let mut area = 0.;
        let mut found = None;
        for (i, d) in screens.iter().enumerate().filter(|(_, d)| d.work.valid()) {
            let overlap = s.normal.overlap(d.work);
            if overlap > area {
                found = Some(i);
                area = overlap;
            }
        }
        found
    });
    let index = matched.unwrap_or(primary);
    let screen = screens[index];
    let (normal, mode) = match (valid, matched) {
        (Some(s), Some(_)) => (s.normal, s.mode),
        (Some(s), None) => (
            screen.work.centered((s.normal.w, s.normal.h)),
            Mode::Windowed,
        ),
        _ => (screen.work.centered(default), Mode::Windowed),
    };
    Some((
        index,
        Saved {
            normal: normal.constrain(screen.work, min),
            display: screen.uuid,
            mode,
        },
    ))
}

/// An audience screen and its fullscreen or zoomed bounds are temporary.
/// Preserve the normal desktop rectangle and the display it came from.
pub fn record(last: &mut Option<Saved>, next: Saved) {
    if next.mode != Mode::Windowed
        && let Some(saved) = last
    {
        saved.mode = next.mode;
    } else if next.normal.valid() {
        *last = Some(next);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Fit,
    Half,
    Actual,
    OneAndHalf,
    Double,
    Current,
}

pub struct Surroundings<'a> {
    pub column: Option<&'a Width>,
    pub bars: f32,
}

impl Surroundings<'_> {
    fn picture(&self, width: f32, height: f32) -> Size {
        let frame = [width, height];
        let [w, h] = self
            .column
            .map_or(frame, |column| column.seat(frame).remaining(frame));
        (w, h - self.bars)
    }
}

/// All dimensions except the original display pixels are logical. The scale
/// conversion happens only once, before adding the title, sidebar and dock.
pub fn target(
    scale: Scale,
    source: Size,
    dpi: f32,
    work: Rect,
    current: Rect,
    min: Size,
    chrome: Surroundings<'_>,
) -> Option<Rect> {
    let (w, h) = source;
    if !work.valid()
        || !current.valid()
        || !Rect::new(0., 0., w, h).valid()
        || !(dpi.is_finite() && dpi > 0. && dpi.recip().is_normal())
        || !(0. ..work.h).contains(&chrome.bars)
    {
        return None;
    }
    // A manual resize with "fit window to video" must not jump across
    // the narrow-window breakpoint to make room for a wider sidebar.
    let available = if scale == Scale::Current {
        work.w.min(current.w.max(min.0))
    } else {
        work.w
    };
    let room = chrome.picture(available, work.h);
    let maximum = (room.0 / w).min(room.1 / h);
    if maximum <= 0. {
        return None;
    }
    let smallest = match chrome.column {
        Some(width) if width.seat([available, work.h]).form == Form::Beside => {
            (PICTURE_MIN, min.1 - chrome.bars)
        }
        _ => chrome.picture(min.0, min.1),
    };
    let minimum = (smallest.0 / w).max(smallest.1 / h).max(0.);
    let desired = match scale {
        Scale::Fit => maximum,
        Scale::Half => 0.5 / dpi,
        Scale::Actual => 1. / dpi,
        Scale::OneAndHalf => 1.5 / dpi,
        Scale::Double => 2. / dpi,
        Scale::Current => {
            let picture = chrome.picture(current.w, current.h);
            (picture.0 / w).min(picture.1 / h)
        }
    };
    // If no aspect-preserving solution satisfies both the minimum and the
    // available screen space, let the renderer letterbox the shorter axis.
    let factor = desired.max(minimum).min(maximum);
    let content = [w * factor, h * factor + chrome.bars];
    let [width, height] = chrome
        .column
        .map_or(content, |column| column.fit(content, available));
    let rect = current
        .centered((width.max(min.0).min(work.w), height.max(min.1).min(work.h)))
        .constrain(work, min);
    rect.valid().then_some(rect)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
    Fullscreen,
    Windowed(Rect),
}

#[derive(Default)]
pub struct Cycle(Option<Rect>);

impl Cycle {
    pub fn next(
        &mut self,
        mode: Mode,
        current: Rect,
        default: Rect,
        work: Rect,
        min: Size,
    ) -> Next {
        match mode {
            Mode::Fullscreen => Next::Windowed(default),
            Mode::Maximized => Next::Fullscreen,
            Mode::Windowed if current.near(default, 8.) => self
                .0
                .map(|custom| custom.constrain(work, min))
                .filter(|r| !r.near(default, 8.))
                .map_or(Next::Fullscreen, Next::Windowed),
            Mode::Windowed => {
                self.0 = Some(current);
                Next::Fullscreen
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pin {
    #[default]
    Never,
    Always,
    WhilePlaying,
}

impl Pin {
    pub fn wanted(self, timed_playback: bool) -> bool {
        self == Self::Always || (self == Self::WhilePlaying && timed_playback)
    }
    pub fn toggle(self) -> Self {
        if self == Self::Always {
            Self::Never
        } else {
            Self::Always
        }
    }
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod geometry_tests;

#[cfg(test)]
#[path = "scale_tests.rs"]
mod scale_tests;
