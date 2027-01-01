//! Platform operations missing from GPUI 0.3. Keep native handles here.
//! All calls originate on the owning window's foreground executor.
use gpui::{Bounds, DisplayId, Pixels, Window};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

pub(crate) const CAN_PRESENT: bool = cfg!(target_os = "windows");
pub(crate) const CAN_PIN: bool = cfg!(any(target_os = "macos", target_os = "windows"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    DisplaySelectionUnsupported,
    PinUnsupported,
    Disconnected,
    AdjustmentFailed,
}

impl Failure {
    /// The same reason is available beside a disabled setting and when
    /// an action is reached directly from a keyboard shortcut.
    pub(crate) fn message(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::DisplaySelectionUnsupported => (
                "Iris 在当前系统上无法指定全屏显示器，请先移动窗口再全屏",
                "Iris cannot select a fullscreen display here. Move the window first.",
            ),
            Self::PinUnsupported => (
                "Iris 在当前窗口系统上无法置顶窗口",
                "Iris cannot pin windows on this system.",
            ),
            Self::Disconnected => ("目标显示器已断开", "The selected display was disconnected."),
            Self::AdjustmentFailed => (
                "系统未能调整窗口，请重试",
                "The system could not adjust the window. Try again.",
            ),
        };
        if english { en } else { zh }
    }
}

/// SetWindowPos and setFrame can synchronously invoke GPUI. Call the prepared
/// function immediately after releasing the App borrow, without awaiting.
pub(crate) type Apply = Box<dyn FnOnce() -> Result<(), Failure>>;

pub(crate) enum Move {
    Windowed(Bounds<Pixels>),
    Fullscreen(DisplayId),
}

pub(crate) fn prepare(window: &mut Window, request: Move) -> Result<Option<Apply>, Failure> {
    match request {
        Move::Windowed(bounds) => {
            #[cfg(target_os = "macos")]
            {
                macos::prepare(window, bounds).map(Some)
            }
            #[cfg(target_os = "windows")]
            {
                windows::prepare(window, bounds).map(Some)
            }
            #[cfg(target_os = "linux")]
            {
                // The compositor controls placement. Do not pretend the window
                // moved or repeatedly chase a position the compositor refused.
                if window.viewport_size() != bounds.size {
                    window.resize(bounds.size);
                }
                Ok(None)
            }
        }
        Move::Fullscreen(id) => {
            #[cfg(target_os = "windows")]
            {
                windows::present(window, id).map(Some)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = id;
                Err(Failure::DisplaySelectionUnsupported)
            }
        }
    }
}

/// Windows reports a client rectangle but a monitor work area for the entire
/// frame. Other GPUI backends already include decorations or delegate them.
pub(crate) fn workspace(window: &Window, work: Bounds<Pixels>) -> Bounds<Pixels> {
    #[cfg(target_os = "windows")]
    {
        windows::workspace(window, work).unwrap_or(work)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        work
    }
}

/// A window in the system's stack. Ordering it can call back into GPUI, so
/// every change runs outside of an App borrow.
pub(crate) struct Stacked {
    #[cfg(target_os = "macos")]
    view: macos::View,
    #[cfg(target_os = "windows")]
    hwnd: windows::Handle,
}

impl Stacked {
    /// `None` where the compositor alone decides on the order.
    pub(crate) fn of(window: &Window) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            macos::view(window).ok().map(|view| Self { view })
        }
        #[cfg(target_os = "windows")]
        {
            windows::handle(window).ok().map(|hwnd| Self { hwnd })
        }
        #[cfg(target_os = "linux")]
        {
            let _ = window;
            None
        }
    }

    pub(crate) fn minimized(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            macos::minimized(&self.view)
        }
        #[cfg(target_os = "windows")]
        {
            windows::minimized(self.hwnd)
        }
        #[cfg(target_os = "linux")]
        false
    }

    /// Show this window right behind another one, without activating it.
    pub(crate) fn behind(&self, front: &Self) {
        #[cfg(target_os = "macos")]
        macos::behind(&self.view, &front.view);
        #[cfg(target_os = "windows")]
        windows::behind(self.hwnd, front.hwnd);
        #[cfg(target_os = "linux")]
        let _ = front;
    }

    pub(crate) fn hide(&self) {
        #[cfg(target_os = "macos")]
        macos::hide(&self.view);
        #[cfg(target_os = "windows")]
        windows::show(self.hwnd, false);
    }

    pub(crate) fn show(&self) {
        #[cfg(target_os = "macos")]
        macos::show(&self.view);
        #[cfg(target_os = "windows")]
        windows::show(self.hwnd, true);
    }
}

/// A window light drawn by Iris beside the native ones, in window points.
#[derive(Clone, Copy)]
pub(crate) struct WindowLight {
    pub center: [f32; 2],
    pub diameter: f32,
    /// From one light's centre to the next.
    pub spacing: f32,
    /// The plain style AppKit uses for apps linked against older SDKs.
    pub flat: bool,
}

/// Centres the native lights in a title bar `height` points tall and keeps
/// them as far from its left edge as from its top.
pub(crate) fn align_lights(window: &Window, height: f32) {
    #[cfg(target_os = "macos")]
    macos::align_lights(window, height);
    #[cfg(not(target_os = "macos"))]
    let _ = (window, height);
}

/// The native lights sit above everything Iris draws, so they hide with the
/// title bar of a frameless window. AppKit keeps them itself in fullscreen.
pub(crate) fn show_lights(window: &Window, visible: bool) {
    #[cfg(target_os = "macos")]
    macos::show_lights(window, visible || window.is_fullscreen());
    #[cfg(not(target_os = "macos"))]
    let _ = (window, visible);
}

/// Lights the native buttons while the pointer is over Iris' own one.
pub(crate) fn hover_lights(window: &Window, inside: bool) {
    #[cfg(target_os = "macos")]
    macos::hover_lights(window, inside);
    #[cfg(not(target_os = "macos"))]
    let _ = (window, inside);
}

/// Continue a pressed pointer as a window move. Call it from a mouse event.
pub(crate) fn drag(window: &Window) {
    #[cfg(target_os = "macos")]
    macos::drag(window);
    #[cfg(target_os = "windows")]
    windows::drag(window);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    window.start_window_move();
}

/// `None` where the system has no window lights, or hides them in fullscreen.
pub(crate) fn next_light(window: &Window) -> Option<WindowLight> {
    #[cfg(target_os = "macos")]
    {
        (!window.is_fullscreen())
            .then(|| macos::next_light(window))
            .flatten()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}

#[derive(Default)]
pub(crate) struct Topmost {
    prior: Option<isize>,
}

impl Topmost {
    pub(crate) fn set(&mut self, window: &Window, on: bool) -> Result<(), Failure> {
        if on == self.prior.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            self.prior = macos::pin(window, self.prior)?;
        }
        #[cfg(target_os = "windows")]
        {
            self.prior = windows::pin(window, self.prior)?;
        }
        #[cfg(target_os = "linux")]
        {
            let _ = window;
            Err(Failure::PinUnsupported)
        }
        #[cfg(not(target_os = "linux"))]
        Ok(())
    }
}
