//! Own-window screenshots for the control pipe. Keep the compositor running
//! during capture. Polling CGWindowListCreateImage can stall Metal presentation.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Result, anyhow, ensure};
use block::ConcreteBlock;
use cocoa::base::{BOOL, NO, YES, id, nil};
use cocoa::foundation::NSRect;
use objc::rc::StrongPtr;
use objc::runtime::Class;
use objc::{class, msg_send, sel, sel_impl};

use super::imageio;

type Reply = fn(&Path, Result<()>);

fn own_window_capture_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    // SAFETY: Keep the framework loaded while the callbacks may run. Check the
    // 14.4 current-process selector, never request the system-wide window list.
    *AVAILABLE.get_or_init(|| unsafe {
        if super::dlopen(
            c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit".as_ptr(),
            libc::RTLD_LAZY,
        ).is_null() {
            return false;
        }
        let Some(content) = Class::get("SCShareableContent") else { return false };
        let supported: BOOL = msg_send![content, respondsToSelector: sel!(getCurrentProcessShareableContentWithCompletionHandler:)];
        supported == YES && Class::get("SCScreenshotManager").is_some()
    })
}

pub(crate) fn snapshot_backend() -> &'static str {
    if own_window_capture_available() {
        "own-window-sck"
    } else {
        "own-window"
    }
}

fn callback(f: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
        // A panic (including a closed control pipe) must not unwind into Cocoa.
        std::mem::forget(payload);
    }
}

// SAFETY: The list and its windows are borrowed only inside the content callback.
unsafe fn own_window(content: id, number: u32) -> Option<id> {
    unsafe {
        let windows: id = msg_send![content, windows];
        let count: usize = msg_send![windows, count];
        for i in 0..count {
            let item: id = msg_send![windows, objectAtIndex: i];
            let window_id: u32 = msg_send![item, windowID];
            if window_id == number {
                let owner: id = msg_send![item, owningApplication];
                let pid: i32 = msg_send![owner, processID];
                return (pid > 0 && pid as u32 == std::process::id()).then_some(item);
            }
        }
        None
    }
}

/// Both AppKit and the legacy fallback run on the UI thread. Only the window
/// number, path and reply function cross into ScreenCaptureKit's callbacks.
pub(crate) fn snapshot_window(window: &gpui::Window, path: &Path, reply: Reply) {
    let Some(view) = super::ns_view(window) else {
        return reply(path, Err(anyhow!("not an AppKit window")));
    };
    // SAFETY: The GPUI window owns the view for the duration of this call.
    let number: isize = unsafe {
        let win: id = msg_send![view, window];
        msg_send![win, windowNumber]
    };
    let Ok(number @ 1..) = u32::try_from(number) else {
        return reply(path, Err(anyhow!("missing window number")));
    };
    if !own_window_capture_available() {
        return reply(path, imageio::legacy_snapshot(number, path));
    }
    let path = path.to_owned();
    let content_ready = ConcreteBlock::new(move |content: id, error: id| {
        callback(|| {
            // SAFETY: A successful content callback owns the list until return.
            let result = unsafe {
                if content == nil || error != nil {
                    Err(anyhow!("could not enumerate this app's windows"))
                } else if let Some(item) = own_window(content, number) {
                    capture(item, &path, reply)
                } else {
                    Err(anyhow!("test window disappeared"))
                }
            };
            if let Err(error) = result {
                reply(&path, Err(error));
            }
        });
    })
    .copy();
    // SAFETY: The class and selector were checked above. Both completion
    // handlers are heap blocks copied by the framework for asynchronous use.
    unsafe {
        let _: () = msg_send![class!(SCShareableContent),
            getCurrentProcessShareableContentWithCompletionHandler: &*content_ready];
    }
}

unsafe fn capture(item: id, path: &Path, reply: Reply) -> Result<()> {
    let path = path.to_owned();
    let finished = ConcreteBlock::new(move |image: *mut c_void, error: id| {
        callback(|| {
            let result = if image.is_null() || error != nil {
                Err(anyhow!("could not capture the test window"))
            } else {
                // SAFETY: ImageIO borrows the image before the completion returns.
                unsafe { imageio::write_snapshot(image, &path) }
            };
            reply(&path, result);
        });
    })
    .copy();
    // SAFETY: Only a verified SCWindow enters here. The request retains its
    // arguments. Neither the image nor the window is kept by the reply.
    unsafe {
        let filter: id = msg_send![class!(SCContentFilter), alloc];
        let filter = StrongPtr::new(msg_send![filter, initWithDesktopIndependentWindow: item]);
        let config = StrongPtr::new(msg_send![class!(SCStreamConfiguration), new]);
        ensure!(
            *filter != nil && *config != nil,
            "missing screenshot configuration"
        );
        let bounds: NSRect = msg_send![*filter, contentRect];
        let scale: f32 = msg_send![*filter, pointPixelScale];
        let w = (bounds.size.width * f64::from(scale)).round() as usize;
        let h = (bounds.size.height * f64::from(scale)).round() as usize;
        ensure!(w > 0 && h > 0, "empty window bounds");
        let _: () = msg_send![*config, setWidth: w];
        let _: () = msg_send![*config, setHeight: h];
        let _: () = msg_send![*config, setIgnoreShadowsSingleWindow: YES];
        let _: () = msg_send![*config, setIncludeChildWindows: NO];
        let _: () = msg_send![*config, setShowsCursor: NO];
        let _: () = msg_send![class!(SCScreenshotManager),
            captureImageWithFilter: *filter configuration: *config completionHandler: &*finished];
    }
    Ok(())
}
