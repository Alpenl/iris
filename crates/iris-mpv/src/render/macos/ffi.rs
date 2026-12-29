//! Small subset of the macOS SDK needed by the offscreen producer.

use std::ffi::{c_char, c_void};

pub(super) type Handle = *mut c_void;

#[link(name = "OpenGL", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CGLGetCurrentContext() -> Handle;
    pub(super) fn CGLSetCurrentContext(context: Handle) -> i32;
    pub(super) fn CGLChoosePixelFormat(
        attrs: *const i32,
        pixel_format: *mut Handle,
        count: *mut i32,
    ) -> i32;
    pub(super) fn CGLCreateContext(format: Handle, share: Handle, context: *mut Handle) -> i32;
    pub(super) fn CGLReleasePixelFormat(format: Handle);
    pub(super) fn CGLReleaseContext(context: Handle);
    pub(super) fn CGLTexImageIOSurface2D(
        context: Handle,
        target: u32,
        internal: u32,
        width: i32,
        height: i32,
        format: u32,
        type_: u32,
        surface: Handle,
        plane: u32,
    ) -> i32;
    pub(super) fn glGenTextures(count: i32, names: *mut u32);
    pub(super) fn glBindTexture(target: u32, name: u32);
    pub(super) fn glDeleteTextures(count: i32, names: *const u32);
    pub(super) fn glGenFramebuffers(count: i32, names: *mut u32);
    pub(super) fn glBindFramebuffer(target: u32, name: u32);
    pub(super) fn glFramebufferTexture2D(
        target: u32,
        attachment: u32,
        texture_type: u32,
        name: u32,
        level: i32,
    );
    pub(super) fn glCheckFramebufferStatus(target: u32) -> u32;
    pub(super) fn glDeleteFramebuffers(count: i32, names: *const u32);
    pub(super) fn glFinish();
    pub(super) fn glGetError() -> u32;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    pub(super) static kIOSurfaceWidth: Handle;
    pub(super) static kIOSurfaceHeight: Handle;
    pub(super) static kIOSurfaceBytesPerElement: Handle;
    pub(super) static kIOSurfacePixelFormat: Handle;
    pub(super) fn IOSurfaceCreate(properties: Handle) -> Handle;
    pub(super) fn IOSurfaceIsInUse(surface: Handle) -> u8;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CFRelease(object: Handle);
    pub(super) fn CFNumberCreate(allocator: Handle, kind: isize, value: *const i32) -> Handle;
    pub(super) fn CFDictionaryCreate(
        allocator: Handle,
        keys: *const Handle,
        values: *const Handle,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> Handle;
    // Only the address of each opaque callback table is passed back to CF.
    pub(super) static kCFTypeDictionaryKeyCallBacks: c_void;
    pub(super) static kCFTypeDictionaryValueCallBacks: c_void;
}

unsafe extern "C" {
    pub(super) fn dlsym(handle: Handle, name: *const c_char) -> Handle;
}
