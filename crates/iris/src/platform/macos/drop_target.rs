//! AppKit URL drop target for GPUI windows.
//!
//! GPUI 0.3.0 registers only `NSFilenamesPboardType` on `GPUIWindow`/`GPUIPanel`
//! and handles local file drops natively. We extend those two classes' drag
//! selectors with URL handling and forward every non-URL callback to GPUI's
//! original implementation so file drops (including sidebar queue targets)
//! behave identically to upstream.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use cocoa::base::{BOOL, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSString};
use gpui::{Pixels, Point, point, px};
use objc::declare::ClassDecl;
use objc::runtime::{Class, Imp, Object, Sel, class_getInstanceMethod, method_setImplementation};
use objc::{class, msg_send, sel, sel_impl};

use crate::platform::{NativeDropEvent, dropped_url_from_text, is_subtitle_drop};

use super::{ns_window, nsstring_to_string};

// NSDragging.h defines NSDragOperationCopy as bit 0 (bit 1 means Link).
const NSDRAG_OPERATION_COPY: usize = 1;
const RETAIN_NONATOMIC: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Url,
    SubtitleFiles,
    Passthrough,
}

struct DropContext {
    callback: Box<dyn Fn(NativeDropEvent)>,
    active: Cell<Option<DragKind>>,
    url_hovering: Cell<bool>,
    subtitle_hover: Cell<Option<Point<Pixels>>>,
}

impl DropContext {
    fn set_url_hover(&self, active: bool) {
        if self.url_hovering.replace(active) != active {
            (self.callback)(NativeDropEvent::UrlHover(active));
        }
    }

    fn set_subtitle_hover(&self, pointer: Option<Point<Pixels>>) {
        if self.subtitle_hover.replace(pointer) != pointer {
            (self.callback)(NativeDropEvent::SubtitleHover(pointer));
        }
    }

    fn submit_url(&self, url: String) {
        self.active.set(None);
        self.url_hovering.set(false);
        self.set_subtitle_hover(None);
        (self.callback)(NativeDropEvent::UrlDrop(url));
    }

    fn leave(&self) {
        self.active.set(None);
        self.set_url_hover(false);
        self.set_subtitle_hover(None);
    }
}

unsafe extern "C" {
    fn objc_getAssociatedObject(object: id, key: *const c_void) -> id;
    fn objc_setAssociatedObject(object: id, key: *const c_void, value: id, policy: usize);
}

static ORIG_ENTERED: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATED: AtomicUsize = AtomicUsize::new(0);
static ORIG_EXITED: AtomicUsize = AtomicUsize::new(0);
static ORIG_PERFORM: AtomicUsize = AtomicUsize::new(0);
static ORIG_CONCLUDE: AtomicUsize = AtomicUsize::new(0);
static INSTALL_METHODS: Once = Once::new();

fn context_key() -> *const c_void {
    static KEY: u8 = 0;
    (&raw const KEY).cast()
}

fn ns_type(name: &str) -> id {
    let string = unsafe { NSString::alloc(nil).init_str(name) };
    unsafe { msg_send![string, autorelease] }
}

extern "C" fn holder_dealloc(this: &mut Object, _: Sel) {
    unsafe {
        let ctx = *this.get_ivar::<*mut c_void>("ctx") as *mut DropContext;
        if !ctx.is_null() {
            drop(Box::from_raw(ctx));
            *this.get_mut_ivar::<*mut c_void>("ctx") = ptr::null_mut();
        }
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

extern "C" fn holder_context_ptr(this: &Object, _: Sel) -> *mut c_void {
    unsafe { *this.get_ivar::<*mut c_void>("ctx") }
}

fn holder_class() -> &'static Class {
    static CLASS: Once = Once::new();
    static mut HOLDER_CLASS: *const Class = ptr::null();
    CLASS.call_once(|| {
        let mut decl =
            ClassDecl::new("IrisUrlDropContext", class!(NSObject)).expect("IrisUrlDropContext");
        decl.add_ivar::<*mut c_void>("ctx");
        unsafe {
            decl.add_method(
                sel!(dealloc),
                holder_dealloc as extern "C" fn(&mut Object, Sel),
            );
            decl.add_method(
                sel!(contextPtr),
                holder_context_ptr as extern "C" fn(&Object, Sel) -> *mut c_void,
            );
        }
        unsafe { HOLDER_CLASS = decl.register() };
    });
    unsafe { &*HOLDER_CLASS }
}

fn with_context<R>(win: id, f: impl FnOnce(&DropContext) -> R) -> Option<R> {
    unsafe {
        let holder = objc_getAssociatedObject(win, context_key());
        if holder == nil {
            return None;
        }
        let ctx: *mut c_void = msg_send![holder, contextPtr];
        (!ctx.is_null()).then(|| f(&*ctx.cast::<DropContext>()))
    }
}

/// Extracts a validated http(s) URL only when the pasteboard is not carrying
/// local files, so Finder and local file drops stay on GPUI's native path.
fn extract_url(info: id) -> Option<String> {
    if info == nil {
        return None;
    }
    unsafe {
        let pb: id = msg_send![info, draggingPasteboard];
        if pb == nil {
            return None;
        }
        let filenames: id = msg_send![pb, propertyListForType: ns_type("NSFilenamesPboardType")];
        if filenames != nil && {
            let array: BOOL = msg_send![filenames, isKindOfClass: class!(NSArray)];
            array == YES
        } {
            let count: usize = msg_send![filenames, count];
            if count > 0 {
                return None;
            }
        }
        let url_type = ns_type("public.url");
        let text: id = msg_send![pb, stringForType: url_type];
        if let Some(s) = nsstring_to_string(text) {
            return dropped_url_from_text(&s);
        }
        let item: id = msg_send![pb, propertyListForType: url_type];
        if item != nil {
            let is_url: BOOL = msg_send![item, isKindOfClass: class!(NSURL)];
            if is_url == YES {
                let abs: id = msg_send![item, absoluteString];
                return dropped_url_from_text(&nsstring_to_string(abs)?);
            }
        }
        None
    }
}

/// Local file paths offered by a Finder drag, or `None` when the pasteboard
/// does not carry the `NSFilenamesPboardType` string array.
unsafe fn dragged_file_paths(info: id) -> Option<Vec<String>> {
    if info == nil {
        return None;
    }
    let pb: id = unsafe { msg_send![info, draggingPasteboard] };
    if pb == nil {
        return None;
    }
    let filenames: id =
        unsafe { msg_send![pb, propertyListForType: ns_type("NSFilenamesPboardType")] };
    if filenames == nil {
        return None;
    }
    let is_array: BOOL = unsafe { msg_send![filenames, isKindOfClass: class!(NSArray)] };
    if is_array != YES {
        return None;
    }
    let count: usize = unsafe { msg_send![filenames, count] };
    let mut paths = Vec::with_capacity(count.min(1024));
    for index in 0..count.min(1024) {
        let item: id = unsafe { msg_send![filenames, objectAtIndex: index] };
        if let Some(path) = unsafe { nsstring_to_string(item) } {
            paths.push(path);
        }
    }
    Some(paths)
}

/// Classifies a Finder drag payload once on `draggingEntered:`.
fn classify_drag(info: id) -> DragKind {
    if extract_url(info).is_some() {
        return DragKind::Url;
    }
    if unsafe { dragged_file_paths(info) }.is_some_and(|paths| is_subtitle_drop(&paths)) {
        return DragKind::SubtitleFiles;
    }
    DragKind::Passthrough
}

/// Window-logical pointer position (top-left origin) for the current drag
/// session without re-reading `NSPasteboard`.
fn window_logical_drag_point(window: id, info: id) -> Option<Point<Pixels>> {
    if window == nil || info == nil {
        return None;
    }
    unsafe {
        let content: id = msg_send![window, contentView];
        if content == nil {
            return None;
        }
        let bounds: NSRect = msg_send![content, bounds];
        let width = bounds.size.width as f32;
        let height = bounds.size.height as f32;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let location: NSPoint = msg_send![info, draggingLocation];
        // `draggingLocation` and the content bounds share the window's base
        // coordinate system, whose origin sits at the bottom-left corner;
        // GPUI pointer positions use top-left logical coordinates.
        Some(point(px(location.x as f32), px(height - location.y as f32)))
    }
}

type DragImp = unsafe extern "C" fn(id, Sel, id) -> usize;
type BoolDragImp = unsafe extern "C" fn(id, Sel, id) -> BOOL;
type VoidDragImp = unsafe extern "C" fn(id, Sel, id);

extern "C" fn dragging_entered(this: id, _: Sel, info: id) -> usize {
    let kind = classify_drag(info);
    let handled_url = with_context(this, |ctx| {
        ctx.active.set(Some(kind));
        match kind {
            DragKind::Url => {
                ctx.set_url_hover(true);
                ctx.set_subtitle_hover(None);
                true
            }
            DragKind::SubtitleFiles => {
                ctx.set_url_hover(false);
                ctx.set_subtitle_hover(window_logical_drag_point(this, info));
                false
            }
            DragKind::Passthrough => {
                ctx.set_url_hover(false);
                ctx.set_subtitle_hover(None);
                false
            }
        }
    })
    .unwrap_or(false);
    if handled_url {
        return NSDRAG_OPERATION_COPY;
    }
    let orig = ORIG_ENTERED.load(Ordering::Relaxed);
    if orig == 0 {
        return 0;
    }
    unsafe { std::mem::transmute::<usize, DragImp>(orig)(this, sel!(draggingEntered:), info) }
}

extern "C" fn dragging_updated(this: id, _: Sel, info: id) -> usize {
    let handled_url = with_context(this, |ctx| {
        let kind = ctx.active.get().unwrap_or_else(|| {
            let classified = classify_drag(info);
            ctx.active.set(Some(classified));
            classified
        });
        match kind {
            DragKind::Url => {
                ctx.set_url_hover(true);
                true
            }
            DragKind::SubtitleFiles => {
                ctx.set_subtitle_hover(window_logical_drag_point(this, info));
                false
            }
            DragKind::Passthrough => false,
        }
    })
    .unwrap_or(false);
    if handled_url {
        return NSDRAG_OPERATION_COPY;
    }
    let orig = ORIG_UPDATED.load(Ordering::Relaxed);
    if orig == 0 {
        return 0;
    }
    unsafe { std::mem::transmute::<usize, DragImp>(orig)(this, sel!(draggingUpdated:), info) }
}

extern "C" fn dragging_exited(this: id, _: Sel, info: id) {
    with_context(this, DropContext::leave);
    let orig = ORIG_EXITED.load(Ordering::Relaxed);
    if orig != 0 {
        unsafe {
            std::mem::transmute::<usize, VoidDragImp>(orig)(this, sel!(draggingExited:), info);
        }
    }
}

extern "C" fn perform_drag_operation(this: id, _: Sel, info: id) -> BOOL {
    let check_url = with_context(this, |ctx| {
        ctx.active.get() != Some(DragKind::SubtitleFiles)
            && ctx.active.get() != Some(DragKind::Passthrough)
    })
    .unwrap_or(true);
    if check_url
        && let Some(url) = extract_url(info)
        && with_context(this, |ctx| {
            ctx.submit_url(url);
        })
        .is_some()
    {
        return YES;
    }
    with_context(this, DropContext::leave);
    let orig = ORIG_PERFORM.load(Ordering::Relaxed);
    if orig == 0 {
        return cocoa::base::NO;
    }
    unsafe {
        std::mem::transmute::<usize, BoolDragImp>(orig)(this, sel!(performDragOperation:), info)
    }
}

extern "C" fn conclude_drag_operation(this: id, _: Sel, info: id) {
    with_context(this, DropContext::leave);
    let orig = ORIG_CONCLUDE.load(Ordering::Relaxed);
    if orig != 0 {
        unsafe {
            std::mem::transmute::<usize, VoidDragImp>(orig)(
                this,
                sel!(concludeDragOperation:),
                info,
            );
        }
    }
}

fn install_method(cls: &Class, selector: Sel, imp: extern "C" fn(), orig: &AtomicUsize) {
    unsafe {
        let method = class_getInstanceMethod(cls, selector);
        assert!(
            !method.is_null(),
            "GPUI window class must implement {selector:?}"
        );
        if orig.load(Ordering::Relaxed) == 0 {
            let prev = method_setImplementation(method as *mut _, imp as Imp);
            orig.store(prev as usize, Ordering::Relaxed);
        } else {
            method_setImplementation(method as *mut _, imp as Imp);
        }
    }
}

fn replace_methods_once() {
    INSTALL_METHODS.call_once(|| {
        for cls_name in ["GPUIWindow", "GPUIPanel"] {
            let Some(cls) = Class::get(cls_name) else {
                continue;
            };
            install_method(
                cls,
                sel!(draggingEntered:),
                unsafe {
                    std::mem::transmute::<extern "C" fn(id, Sel, id) -> usize, extern "C" fn()>(
                        dragging_entered,
                    )
                },
                &ORIG_ENTERED,
            );
            install_method(
                cls,
                sel!(draggingUpdated:),
                unsafe {
                    std::mem::transmute::<extern "C" fn(id, Sel, id) -> usize, extern "C" fn()>(
                        dragging_updated,
                    )
                },
                &ORIG_UPDATED,
            );
            install_method(
                cls,
                sel!(draggingExited:),
                unsafe {
                    std::mem::transmute::<extern "C" fn(id, Sel, id), extern "C" fn()>(
                        dragging_exited,
                    )
                },
                &ORIG_EXITED,
            );
            install_method(
                cls,
                sel!(performDragOperation:),
                unsafe {
                    std::mem::transmute::<extern "C" fn(id, Sel, id) -> BOOL, extern "C" fn()>(
                        perform_drag_operation,
                    )
                },
                &ORIG_PERFORM,
            );
            install_method(
                cls,
                sel!(concludeDragOperation:),
                unsafe {
                    std::mem::transmute::<extern "C" fn(id, Sel, id), extern "C" fn()>(
                        conclude_drag_operation,
                    )
                },
                &ORIG_CONCLUDE,
            );
        }
    });
}

pub(crate) fn install_external_drop_target(
    window: &gpui::Window,
    on_event: impl Fn(NativeDropEvent) + 'static,
) {
    replace_methods_once();
    let Some(win) = ns_window(window) else { return };
    unsafe {
        let holder: id = msg_send![holder_class(), alloc];
        let holder: id = msg_send![holder, init];
        let ctx: *mut c_void = Box::into_raw(Box::new(DropContext {
            callback: Box::new(on_event),
            active: Cell::new(None),
            url_hovering: Cell::new(false),
            subtitle_hover: Cell::new(None),
        }))
        .cast();
        // Store context pointer in the holder ivar directly without ObjC round-trip.
        let holder_obj = &mut *holder.cast::<Object>();
        *holder_obj.get_mut_ivar::<*mut c_void>("ctx") = ctx;
        objc_setAssociatedObject(win, context_key(), holder, RETAIN_NONATOMIC);
        let _: () = msg_send![holder, release];

        let types = [ns_type("NSFilenamesPboardType"), ns_type("public.url")];
        let array: id =
            msg_send![class!(NSArray), arrayWithObjects: types.as_ptr() count: types.len()];
        let _: () = msg_send![win, registerForDraggedTypes: array];
    }
}
