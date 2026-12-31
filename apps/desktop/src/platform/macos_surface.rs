//! A passive BGRA plane hosted and clipped by GPUI's native-view element.
//! Only AppKit's main thread touches the view or layer. No presentation
//! callbacks can enter the player or keep its render context alive.

use gpui::{App, Div, NativeView, Pixels, Window, rgb};
use iris_media::{SurfaceFrame, VideoLayout};
use objc::rc::StrongPtr;
use objc::runtime::{NO, Object, YES};
use objc::{class, msg_send, sel, sel_impl};
use std::{
    cell::Cell,
    ptr::{self, NonNull},
};

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCAGravityResizeAspect: *mut Object;
    static kCAGravityResizeAspectFill: *mut Object;
}

pub(crate) struct VideoSurface {
    view: NativeView,
    layer: StrongPtr,
    picture: StrongPtr,
    /// Corner radius while the plane is an album cover, `None` for a video.
    cover: Cell<Option<Pixels>>,
    current: Option<SurfaceFrame>,
}

// CGFloat is a double on the supported 64-bit AppKit targets.
#[repr(C)]
struct Point(f64, f64);
#[repr(C)]
struct Rect(Point, Point);
#[repr(C)]
struct Affine(f64, f64, f64, f64, f64, f64);

impl VideoSurface {
    pub(crate) fn attach(window: &mut Window, cx: &mut App) -> Option<Self> {
        // SAFETY: GPUI constructs windows on AppKit's main thread. All
        // objects are +1; GPUI retains the unattached NSView and owns all
        // layout/visibility changes. The view never acquires input focus.
        unsafe {
            let ns_view = StrongPtr::new(msg_send![class!(NSView), new]);
            let raw = NonNull::new(*ns_view)?;
            let layer = StrongPtr::new(msg_send![class!(CALayer), new]);
            NonNull::new(*layer)?;
            let picture = StrongPtr::new(msg_send![class!(CALayer), new]);
            NonNull::new(*picture)?;
            let black: *mut Object = msg_send![class!(NSColor), blackColor];
            let color: *const std::ffi::c_void = msg_send![black, CGColor];
            let _: () = msg_send![*layer,setOpaque:YES];
            let _: () = msg_send![*layer,setBackgroundColor:color];
            let _: () = msg_send![*layer,setContentsGravity:kCAGravityResizeAspect];
            let _: () = msg_send![*layer,setMasksToBounds:YES];
            let _: () = msg_send![*layer,addSublayer:*picture];
            let _: () = msg_send![*ns_view,setLayer:*layer];
            let _: () = msg_send![*ns_view,setWantsLayer:YES];
            let _: () = msg_send![*ns_view,setAccessibilityElement:NO];
            let view = NativeView::new(raw.cast(), window, cx).ok()?;
            view.set_background(rgb(0x000000), cx);
            Some(Self {
                view,
                layer,
                picture,
                cover: Cell::new(None),
                current: None,
            })
        }
    }

    pub(crate) fn visible(&self) -> Option<&NativeView> {
        self.current.as_ref().map(|_| &self.view)
    }

    /// A cover fills its square and is cropped. A video keeps every pixel.
    pub(crate) fn fit(&self, cover: Option<Pixels>) {
        if self.cover.replace(cover) == cover {
            return;
        }
        let radius = f64::from(cover.map_or(0., f32::from));
        // SAFETY: Rendering runs on the main thread and the layer is retained.
        unsafe {
            let gravity = if cover.is_some() {
                kCAGravityResizeAspectFill
            } else {
                kCAGravityResizeAspect
            };
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions:YES];
            let _: () = msg_send![*self.layer, setContentsGravity:gravity];
            let _: () = msg_send![*self.layer, setCornerRadius:radius];
            let _: () = msg_send![class!(CATransaction), commit];
        }
    }

    /// Keep the completed surface immutable until a read-only capture has copied its rows.
    pub(super) fn lease(&self) -> Option<SurfaceFrame> {
        self.current.clone()
    }

    pub(crate) fn place(&self, stage: Div, layout: VideoLayout) -> Div {
        let picture = self.picture.clone();
        stage.on_children_prepainted(move |children, _, _| {
            let Some(view) = children.first() else { return };
            let w = f64::from(f32::from(view.size.width));
            let h = f64::from(f32::from(view.size.height));
            let Some(((width, height), [a, b, c, d])) = layout.layer(w, h) else {
                return;
            };
            // SAFETY: prepaint runs on the main thread. Mutate only the
            // retained child layer. GPUI alone owns the native view frame.
            unsafe {
                let _: () = msg_send![class!(CATransaction), begin];
                let _: () = msg_send![class!(CATransaction), setDisableActions:YES];
                let _: () =
                    msg_send![*picture, setBounds:Rect(Point(0., 0.), Point(width, height))];
                let _: () = msg_send![*picture, setPosition:Point(w * 0.5, h * 0.5)];
                let _: () = msg_send![*picture, setAffineTransform:Affine(a, b, c, d, 0., 0.)];
                let _: () = msg_send![class!(CATransaction), commit];
            }
        })
    }

    pub(crate) fn set(&mut self, frame: Option<SurfaceFrame>, adjusted: bool) {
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
            let (target, other) = if adjusted {
                (*self.picture, *self.layer)
            } else {
                (*self.layer, *self.picture)
            };
            let _: () = msg_send![other,setContents:ptr::null_mut::<Object>()];
            let _: () = msg_send![target,setContents:buffer];
            let _: () = msg_send![class!(CATransaction), commit];
        }
        self.current = frame;
    }
}
