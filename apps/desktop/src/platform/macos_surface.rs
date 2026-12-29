//! A passive BGRA plane hosted and clipped by GPUI's native-view element.
//! Only AppKit's main thread touches the view or layer. No presentation
//! callbacks can enter the player or keep its render context alive.

use gpui::{App, NativeView, Window, rgb};
use iris_media::SurfaceFrame;
use objc::rc::StrongPtr;
use objc::runtime::{NO, Object, YES};
use objc::{class, msg_send, sel, sel_impl};
use std::ptr::{self, NonNull};

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCAGravityResizeAspect: *mut Object;
}

pub(crate) struct VideoSurface {
    view: NativeView,
    layer: StrongPtr,
    current: Option<SurfaceFrame>,
}

impl VideoSurface {
    pub(crate) fn attach(window: &mut Window, cx: &mut App) -> Option<Self> {
        // SAFETY: GPUI constructs windows on AppKit's main thread. Both
        // objects are +1; GPUI retains the unattached NSView and owns all
        // layout/visibility changes. The view never acquires input focus.
        unsafe {
            let ns_view = StrongPtr::new(msg_send![class!(NSView), new]);
            let raw = NonNull::new(*ns_view)?;
            let layer = StrongPtr::new(msg_send![class!(CALayer), new]);
            NonNull::new(*layer)?;
            let black: *mut Object = msg_send![class!(NSColor), blackColor];
            let color: *const std::ffi::c_void = msg_send![black, CGColor];
            let _: () = msg_send![*layer,setOpaque:YES];
            let _: () = msg_send![*layer,setBackgroundColor:color];
            let _: () = msg_send![*layer,setContentsGravity:kCAGravityResizeAspect];
            let _: () = msg_send![*ns_view,setLayer:*layer];
            let _: () = msg_send![*ns_view,setWantsLayer:YES];
            let _: () = msg_send![*ns_view,setAccessibilityElement:NO];
            let view = NativeView::new(raw.cast(), window, cx).ok()?;
            view.set_background(rgb(0x000000), cx);
            Some(Self {
                view,
                layer,
                current: None,
            })
        }
    }

    pub(crate) fn visible(&self) -> Option<&NativeView> {
        self.current.as_ref().map(|_| &self.view)
    }

    pub(crate) fn set(&mut self, frame: Option<SurfaceFrame>) {
        if self.current.is_none() && frame.is_none() {
            return;
        }
        let buffer = frame
            .as_ref()
            .map_or(ptr::null_mut(), |frame| frame.as_ptr().cast::<Object>());
        // SAFETY: A borrowed IOSurface can be used as CALayer contents.
        // The previous lease lives through replacement. The pool also checks
        // IOSurfaceIsInUse before drawing into a slot still in the compositor.
        unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction),setDisableActions:YES];
            let _: () = msg_send![*self.layer,setContents:buffer];
            let _: () = msg_send![class!(CATransaction), commit];
        }
        self.current = frame;
    }
}
