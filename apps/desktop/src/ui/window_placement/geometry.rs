//! GPUI supplies logical coordinates relative to the selected display on
//! AppKit and desktop coordinates on Windows. Never compare two screens'
//! coordinates if the original monitor has a stable identity.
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

/// What panels beside the picture added to the window, so that closing them
/// gives exactly that back.
#[derive(Debug, Default)]
pub struct Growth {
    parts: [Option<Part>; 2],
    /// Window width that goes with the parts.
    width: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Part {
    /// How far the panel moved the left edge.
    moved: f32,
    added: f32,
    /// Width the screen had no room for, which the picture gave up instead.
    short: f32,
}

impl Growth {
    /// Another width was chosen since, and it is kept.
    fn stale(&self, frame: Rect) -> bool {
        (frame.w - self.width).abs() > 1.
    }

    /// The frame with `width`, or as much of it as the screen has, grown on the
    /// side where the panel stands. The picture moves only as far as it must.
    pub fn add(&mut self, panel: usize, right: bool, frame: Rect, width: f32, work: Rect) -> Rect {
        if self.stale(frame) {
            self.parts = [None; 2];
        }
        let ideal = width;
        let width = ideal.min(work.w).max(frame.w);
        let added = width - frame.w;
        let x = if right { frame.x } else { frame.x - added };
        let x = x.min(work.x + work.w - width).max(work.x);
        let before = self.parts[panel].unwrap_or_default();
        self.parts[panel] = Some(Part {
            moved: before.moved + x - frame.x,
            added: before.added + added,
            short: (ideal - width).max(0.),
        });
        self.width = width;
        Rect::new(x, frame.y, width, frame.h)
    }

    pub fn take(&mut self, panel: usize, frame: Rect) -> Option<Rect> {
        let part = self.parts[panel].take();
        if self.stale(frame) {
            self.parts = [None; 2];
        }
        let part = part.filter(|_| !self.stale(frame))?;
        self.width = frame.w - part.added;
        Some(Rect::new(
            frame.x - part.moved,
            frame.y,
            self.width,
            frame.h,
        ))
    }

    /// Width the picture still misses because of this panel.
    pub fn short(&self, panel: usize) -> Option<f32> {
        self.parts[panel]
            .map(|part| part.short)
            .filter(|short| *short > 1.)
    }

    /// Iris resized the window and left the panels their room.
    pub fn follow(&mut self, from: Rect, to: Rect) {
        if !self.stale(from) {
            self.width = to.w;
            for part in self.parts.iter_mut().flatten() {
                part.short = 0.;
            }
        }
    }

    /// The frame to come back to when no panel is open.
    pub fn without(&self, frame: Rect) -> Rect {
        if self.stale(frame) {
            return frame;
        }
        self.parts.iter().flatten().fold(frame, |frame, part| {
            Rect::new(frame.x - part.moved, frame.y, frame.w - part.added, frame.h)
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Screen {
    pub uuid: Option<DisplayKey>,
    pub work: Rect,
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
        if let Some(uuid) = s.display {
            return screens
                .iter()
                .position(|d| d.work.valid() && d.uuid == Some(uuid));
        }
        if s.mode != Mode::Windowed {
            // A sliver may survive unplugging a screen, and displays using
            // local coordinates can overlap. Require a unique former center.
            let (x, y) = s.normal.center();
            let mut candidates = screens.iter().enumerate().filter(|(_, d)| {
                let work = d.work;
                work.valid()
                    && (work.x..work.x + work.w).contains(&x)
                    && (work.y..work.y + work.h).contains(&y)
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

/// All dimensions except the original display pixels are logical. The scale
/// conversion happens only once, before adding the title, sidebar and dock.
pub fn target(
    scale: Scale,
    source: Size,
    dpi: f32,
    work: Rect,
    current: Rect,
    min: Size,
    chrome: Size,
) -> Option<Rect> {
    let (w, h) = source;
    let (x, y) = chrome;
    if !work.valid()
        || !current.valid()
        || !Rect::new(0., 0., w, h).valid()
        || !(dpi.is_finite() && dpi > 0. && dpi.recip().is_normal())
        || !(0. ..work.w).contains(&x)
        || !(0. ..work.h).contains(&y)
    {
        return None;
    }
    let maximum = ((work.w - x) / w).min((work.h - y) / h);
    let minimum = ((min.0 - x) / w).max((min.1 - y) / h).max(0.);
    let desired = match scale {
        Scale::Fit => maximum,
        Scale::Half => 0.5 / dpi,
        Scale::Actual => 1. / dpi,
        Scale::OneAndHalf => 1.5 / dpi,
        Scale::Double => 2. / dpi,
        Scale::Current => ((current.w - x) / w).min((current.h - y) / h),
    };
    // If no aspect-preserving solution satisfies both the minimum and the
    // available screen space, let the renderer letterbox the shorter axis.
    let factor = desired.max(minimum).min(maximum);
    let size = (
        (w * factor + x).max(min.0).min(work.w),
        (h * factor + y).max(min.1).min(work.h),
    );
    let rect = current.centered(size).constrain(work, min);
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
