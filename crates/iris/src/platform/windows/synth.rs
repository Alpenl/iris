//! Debug / devtools-only Windows visibility probes, synthetic keyboard/mouse
//! injection, and desktop-rectangle GDI window snapshots.

use std::path::Path;

use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::*,
};

use super::{client_screen_rect, hwnd};
use crate::platform::SyntheticMouse;

pub(crate) fn window_visibility(window: &gpui::Window) -> &'static str {
    let Some(hwnd) = hwnd(window) else {
        return "missing";
    };
    // SAFETY: The GPUI callback owns the window for the duration of both
    // queries. A shown window may still be covered by another application.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            "minimized"
        } else if IsWindowVisible(hwnd).as_bool() {
            "shown"
        } else {
            "hidden"
        }
    }
}

pub(crate) fn synth_key_up(
    window: &gpui::Window,
    button: gpui::KeyboardButton,
) -> Option<Box<dyn FnOnce() -> bool>> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VK_TO_VSC, MapVirtualKeyW, VK_RETURN, VK_SPACE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    let hwnd = hwnd(window)?;
    let key = match button {
        gpui::KeyboardButton::Enter => VK_RETURN,
        gpui::KeyboardButton::Space => VK_SPACE,
    };
    // SAFETY: Reject a closed or recycled handle. Only the owning thread
    // can destroy this HWND. Deliver synchronously on that same thread.
    Some(Box::new(move || unsafe {
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() || tid != GetCurrentThreadId() {
            return false;
        }
        let scan = MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_VSC);
        // One repeat, scan code, previous state down and transition up.
        let flags = 0xc000_0001 | (scan << 16);
        let _ = SendMessageW(
            hwnd,
            WM_KEYUP,
            Some(WPARAM(usize::from(key.0))),
            Some(LPARAM(flags as isize)),
        );
        true
    }))
}

pub(crate) fn synth_mouse(
    window: &gpui::Window,
    cx: &gpui::App,
    action: SyntheticMouse,
    x: f64,
    y: f64,
) -> Option<Box<dyn FnOnce() -> bool>> {
    use gpui::{
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point, px,
    };

    // PostMessage(WM_LBUTTONDOWN) makes GPUI capture the real pointer but
    // does not press the physical button. Windows can then insert a buttonless
    // WM_MOUSEMOVE on repaint, which correctly cancels a real drag. Deliver
    // the entire synthetic gesture to GPUI without taking OS capture.
    let mut target = window.to_async(cx);
    let position = point(px(x as f32), px(y as f32));
    let mut dispatch = move |event| {
        target
            .update(|window, cx| window.dispatch_event(event, cx))
            .is_ok()
    };
    let handle = hwnd(window)?.0 as isize;
    let scale = window.scale_factor() as f64;
    let pos =
        LPARAM((((y * scale) as i32 & 0xffff) << 16 | ((x * scale) as i32 & 0xffff)) as isize);
    // SAFETY: Runs on the UI thread owning `hwnd`; `PostMessageW` and `ClientToScreen`
    // gracefully return an error if the window was closed before dispatch.
    Some(Box::new(move || unsafe {
        let hwnd = HWND(handle as *mut _);
        let post = |msg, buttons| PostMessageW(Some(hwnd), msg, WPARAM(buttons), pos).is_ok();
        if !matches!(
            action,
            SyntheticMouse::DragStart | SyntheticMouse::DragMove | SyntheticMouse::DragEnd
        ) && !post(WM_MOUSEMOVE, 0)
        {
            return false;
        }
        match action {
            SyntheticMouse::Move => true,
            SyntheticMouse::Wheel(ticks) => {
                // WM_MOUSEWHEEL alone takes screen coordinates. GPUI converts
                // them back to client space before hit testing the viewport.
                let mut p = POINT {
                    x: (x * scale) as i32,
                    y: (y * scale) as i32,
                };
                if !ClientToScreen(hwnd, &mut p).as_bool()
                    || i16::try_from(p.x).is_err()
                    || i16::try_from(p.y).is_err()
                {
                    return false;
                }
                let screen = LPARAM((((p.y & 0xffff) << 16) | (p.x & 0xffff)) as isize);
                let delta = (i32::from(ticks) * WHEEL_DELTA as i32) as u16;
                PostMessageW(
                    Some(hwnd),
                    WM_MOUSEWHEEL,
                    WPARAM(usize::from(delta) << 16),
                    screen,
                )
                .is_ok()
            }
            SyntheticMouse::DragStart => dispatch(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            })),
            SyntheticMouse::DragMove => dispatch(PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            })),
            SyntheticMouse::DragEnd => dispatch(PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
            })),
            SyntheticMouse::ToggleClick | SyntheticMouse::ShiftClick => {
                // GPUI reads live modifier state on Win32. Keep synthetic keys
                // local to this test window, as for the drag events above.
                let modifiers = gpui::Modifiers {
                    control: action == SyntheticMouse::ToggleClick,
                    shift: action == SyntheticMouse::ShiftClick,
                    ..Default::default()
                };
                dispatch(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                })) && dispatch(PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                }))
            }
            SyntheticMouse::Click | SyntheticMouse::DoubleClick => {
                // GPUI counts consecutive down messages itself on Windows.
                let count = if action == SyntheticMouse::DoubleClick {
                    2
                } else {
                    1
                };
                (0..count).all(|_| post(WM_LBUTTONDOWN, 1) && post(WM_LBUTTONUP, 0))
            }
            SyntheticMouse::RightClick => post(WM_RBUTTONDOWN, 2) && post(WM_RBUTTONUP, 0),
        }
    }))
}

/// Captures both DirectComposition targets on the same HWND. The client
/// must be unobscured and on-screen for `WS_EX_NOREDIRECTIONBITMAP` content
/// to be visible in a desktop capture.
pub(crate) fn snapshot_window(window: &gpui::Window, path: &Path) -> anyhow::Result<()> {
    use windows::Win32::Graphics::Gdi::*;
    let hwnd = hwnd(window).ok_or_else(|| anyhow::anyhow!("missing HWND"))?;
    // SAFETY: `hwnd` is a live main-thread window; every GDI DC/bitmap acquired is restored and
    // released before return, and `pixels` has exact `w * h * 4` capacity for `GetDIBits`.
    unsafe {
        let rect =
            client_screen_rect(hwnd).ok_or_else(|| anyhow::anyhow!("missing client bounds"))?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        anyhow::ensure!(w > 0 && h > 0, "window is not visible");
        let screen = GetDC(None);
        anyhow::ensure!(!screen.0.is_null(), "GetDC failed");
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        if memory.0.is_null() || bitmap.0.is_null() {
            if !bitmap.0.is_null() {
                let _ = DeleteObject(bitmap.into());
            }
            if !memory.0.is_null() {
                let _ = DeleteDC(memory);
            }
            ReleaseDC(None, screen);
            anyhow::bail!("creating screenshot bitmap failed");
        }
        let old = SelectObject(memory, bitmap.into());
        let copied = BitBlt(
            memory,
            0,
            0,
            w,
            h,
            Some(screen),
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        );
        SelectObject(memory, old);
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = if copied.is_ok() {
            GetDIBits(
                screen,
                bitmap,
                0,
                h as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        copied?;
        anyhow::ensure!(rows == h, "GetDIBits failed");
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            // A debug-build PNG filter pass can outlast an animation frame.
            // The harness discards these files after sampling the pixels.
            let file = std::io::BufWriter::new(std::fs::File::create(path)?);
            let mut encoder = png::Encoder::new(file, w as u32, h as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::NoCompression);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&pixels)?;
            writer.finish()?;
        } else {
            image::save_buffer(path, &pixels, w as u32, h as u32, image::ColorType::Rgba8)?;
        }
    }
    Ok(())
}
