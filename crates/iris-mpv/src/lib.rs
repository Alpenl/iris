//! Thin, hand-written bindings to libmpv (client API 2.x and render API).
//!
//! Only what Iris uses is bound. `sys` mirrors the C headers; the rest is a
//! small safe layer: [`Mpv`] for the client handle and [`render::RenderContext`]
//! for the render API.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::ptr;
use std::sync::Mutex;

mod event;
pub mod render;
mod reply;
mod stream;
pub use stream::{LiveStream, LiveWriter, Push};
pub(crate) mod sys;

pub use event::{EndReason, Event, Format, RawFrame, Track, TrackKind, Value};
pub use render::RenderHandle;

/// A property may have no value yet even when the command succeeded.
pub const PROPERTY_UNAVAILABLE: i32 = sys::MPV_ERROR_PROPERTY_UNAVAILABLE;

#[derive(Debug, Clone)]
pub struct Error {
    pub code: i32,
    pub context: String,
}

impl Error {
    /// MPV_ERROR_OPTION_NOT_FOUND in client.h. A rejected value is distinct.
    pub fn is_unknown_option(&self) -> bool {
        self.code == -5
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Clamp `i32::MIN` before FFI: `mpv_error_string` negates `error` in C (`client.c`).
        let safe_code = self.code.max(-1024);
        // SAFETY: `mpv_error_string` always returns a valid static NUL-terminated string.
        let msg = unsafe { CStr::from_ptr(sys::mpv_error_string(safe_code)) };
        write!(
            f,
            "mpv error {} ({}): {}",
            self.code,
            msg.to_string_lossy(),
            self.context
        )
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn check(code: c_int, context: impl FnOnce() -> String) -> Result<()> {
    if code < 0 {
        Err(Error {
            code,
            context: context(),
        })
    } else {
        Ok(())
    }
}

/// Converts an argument for libmpv. An interior NUL would silently change what
/// mpv receives (for example a different path, URL or option value), so it is
/// rejected. The context never echoes the argument, which may carry secrets.
fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error {
        code: sys::MPV_ERROR_INVALID_PARAMETER,
        context: "string argument contains an interior NUL byte".into(),
    })
}

/// Stack-backed C string for short NUL-free strings (avoids heap allocations on hot paths).
/// Interior NUL bytes are rejected exactly like [`cstr`].
fn with_cstr<R>(s: &str, f: impl FnOnce(*const c_char) -> Result<R>) -> Result<R> {
    let bytes = s.as_bytes();
    if bytes.len() < 128 && !bytes.contains(&0) {
        let mut buf = [0u8; 128];
        buf[..bytes.len()].copy_from_slice(bytes);
        f(buf.as_ptr().cast())
    } else {
        let owned = cstr(s)?;
        f(owned.as_ptr())
    }
}

/// Stack-backed NULL-terminated C string array for short NUL-free command lists
/// (avoids heap allocations on hot commands like `seek`, `set`, `cycle`, `frame-step`).
/// Interior NUL bytes are rejected identically to [`cstr`].
pub(crate) fn with_cstr_array<R>(
    args: &[&str],
    f: impl FnOnce(*mut *const c_char) -> Result<R>,
) -> Result<R> {
    const MAX_STACK_ARGS: usize = 7;
    const STACK_ARENA: usize = 512;

    if args.len() <= MAX_STACK_ARGS {
        let total = args
            .iter()
            .try_fold(0usize, |acc, s| acc.checked_add(s.len() + 1));
        if total.is_some_and(|n| n <= STACK_ARENA) {
            let mut arena = [0u8; STACK_ARENA];
            let mut offsets = [0usize; MAX_STACK_ARGS];
            let mut cursor = 0usize;
            for (i, s) in args.iter().enumerate() {
                let bytes = s.as_bytes();
                if bytes.contains(&0) {
                    return Err(Error {
                        code: sys::MPV_ERROR_INVALID_PARAMETER,
                        context: "string argument contains an interior NUL byte".into(),
                    });
                }
                offsets[i] = cursor;
                arena[cursor..cursor + bytes.len()].copy_from_slice(bytes);
                cursor += bytes.len() + 1; // trailing byte is already 0
            }
            let base = arena.as_ptr().cast::<c_char>();
            let mut ptrs = [ptr::null::<c_char>(); MAX_STACK_ARGS + 1];
            for (i, &off) in offsets[..args.len()].iter().enumerate() {
                // SAFETY: `off` is within `arena` and points to a NUL-terminated slice.
                ptrs[i] = unsafe { base.add(off) };
            }
            return f(ptrs.as_mut_ptr());
        }
    }

    let owned = args
        .iter()
        .map(|a| cstr(a))
        .collect::<Result<Vec<CString>>>()?;
    let mut ptrs: Vec<*const c_char> = Vec::with_capacity(owned.len() + 1);
    ptrs.extend(owned.iter().map(|c| c.as_ptr()));
    ptrs.push(ptr::null());
    f(ptrs.as_mut_ptr())
}

/// An mpv client handle. The client API is thread-safe. [`Mpv::wait_event`]
/// additionally serializes access to the handle's borrowed event storage.
pub struct Mpv {
    handle: *mut sys::mpv_handle,
    wait_lock: Mutex<()>,
    event_thread: Option<Box<std::thread::Thread>>,
    stream: Option<LiveStream>,
}

// SAFETY: libmpv documents `mpv_handle` as thread-safe across threads.
unsafe impl Send for Mpv {}
// SAFETY: libmpv synchronizes concurrent client API calls on `mpv_handle` internally.
unsafe impl Sync for Mpv {}

impl Mpv {
    /// Creates an uninitialized handle. Set options, then call [`Mpv::initialize`].
    pub fn create() -> Result<Self> {
        // SAFETY: `mpv_create` takes no arguments and returns a new handle or NULL on OOM.
        let handle = unsafe { sys::mpv_create() };
        if handle.is_null() {
            return Err(Error {
                code: sys::MPV_ERROR_NOMEM,
                context: "mpv_create".into(),
            });
        }
        Ok(Self {
            handle,
            wait_lock: Mutex::new(()),
            event_thread: None,
            stream: None,
        })
    }

    /// Register the sole event consumer once. Drain wait_event(0.0) after
    /// every wake. The callback must not acquire locks or call mpv.
    pub fn bind_event_thread(&mut self) -> Result<()> {
        if self.event_thread.is_some() {
            return Err(Error {
                code: -4,
                context: "event thread already bound".into(),
            });
        }
        unsafe extern "C" fn signal(data: *mut c_void) {
            // SAFETY: the pinned allocation is retained until mpv_terminate_destroy
            // has returned. Callbacks share only the thread-safe wakeup handle.
            unsafe { &*data.cast::<std::thread::Thread>() }.unpark();
        }
        let thread = Box::new(std::thread::current());
        let data = ptr::from_ref(&*thread).cast_mut().cast();
        self.event_thread = Some(thread);
        // SAFETY: this is the only registration. The box is stable even if
        // this Mpv moves. The callback just posts a wakeup token.
        unsafe { sys::mpv_set_wakeup_callback(self.handle, Some(signal), data) };
        Ok(())
    }

    pub(crate) fn raw(&self) -> *mut sys::mpv_handle {
        self.handle
    }

    pub fn set_option(&mut self, name: &str, value: &str) -> Result<()> {
        with_cstr(name, |n| {
            with_cstr(value, |v| {
                // SAFETY: `self.handle` is valid and `n`, `v` are valid NUL-terminated C strings.
                check(
                    unsafe { sys::mpv_set_option_string(self.handle, n, v) },
                    || format!("set_option {name}"),
                )
            })
        })
    }

    pub fn initialize(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is a valid `mpv_handle` owned by `self`.
        check(unsafe { sys::mpv_initialize(self.handle) }, || {
            "mpv_initialize".into()
        })
    }

    pub fn request_log_messages(&self, min_level: &str) -> Result<()> {
        with_cstr(min_level, |l| {
            // SAFETY: `self.handle` is valid and `l` is a valid NUL-terminated C string.
            check(
                unsafe { sys::mpv_request_log_messages(self.handle, l) },
                || "request_log_messages".into(),
            )
        })
    }

    /// Runs a command synchronously, e.g. `["loadfile", path]`.
    pub fn command(&self, args: &[&str]) -> Result<()> {
        with_cstr_array(args, |ptrs| {
            // SAFETY: `self.handle` is valid and `ptrs` is a NULL-terminated array of C strings
            // kept alive for the duration of the call.
            check(unsafe { sys::mpv_command(self.handle, ptrs) }, || {
                format!("command {}", args.first().copied().unwrap_or("<empty>"))
            })
        })
    }

    /// Runs a command without waiting for it (the reply event is ignored).
    pub fn command_async(&self, args: &[&str]) -> Result<()> {
        with_cstr_array(args, |ptrs| {
            // SAFETY: `self.handle` is valid and `ptrs` is a NULL-terminated array of C strings
            // kept alive until `mpv_command_async` returns.
            check(
                unsafe { sys::mpv_command_async(self.handle, 0, ptrs) },
                || {
                    format!(
                        "command_async {}",
                        args.first().copied().unwrap_or("<empty>")
                    )
                },
            )
        })
    }

    /// Queues playback with structured per-file options and returns the new
    /// playlist entry ID. Only the command is synchronous; opening media remains
    /// asynchronous in the player core.
    pub fn loadfile_with_options(
        &self,
        url: &str,
        flags: &str,
        options: &[(&str, &str)],
    ) -> Result<i64> {
        let opt_num = c_int::try_from(options.len()).map_err(|_| Error {
            code: sys::MPV_ERROR_INVALID_PARAMETER,
            context: "loadfile_with_options: too many options".into(),
        })?;

        // The legacy `name` key on purpose: mpv 0.42 added `_name` but still
        // accepts `name`, while 0.41 (the last Homebrew bottle for Intel macs)
        // only knows `name` and rejects the whole command as an invalid
        // parameter. `loadfile` has no argument called `name`, so the key is
        // unambiguous on both.
        let url_val = cstr(url)?;
        let flags_val = cstr(flags)?;

        let opt_cstrs = options
            .iter()
            .map(|&(k, v)| Ok((cstr(k)?, cstr(v)?)))
            .collect::<Result<Vec<(CString, CString)>>>()?;
        let mut opt_keys: Vec<*mut c_char> = opt_cstrs
            .iter()
            .map(|(k, _)| k.as_ptr().cast_mut())
            .collect();
        let mut opt_values: Vec<sys::mpv_node> = opt_cstrs
            .iter()
            .map(|(_, v)| sys::mpv_node {
                u: sys::mpv_node_u {
                    string: v.as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            })
            .collect();
        let mut opt_list = sys::mpv_node_list {
            num: opt_num,
            values: opt_values.as_mut_ptr(),
            keys: opt_keys.as_mut_ptr(),
        };

        let mut root_keys: [*mut c_char; 4] = [
            c"name".as_ptr().cast_mut(),
            c"url".as_ptr().cast_mut(),
            c"flags".as_ptr().cast_mut(),
            c"options".as_ptr().cast_mut(),
        ];
        let mut root_values: [sys::mpv_node; 4] = [
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: c"loadfile".as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: url_val.as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: flags_val.as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
            sys::mpv_node {
                u: sys::mpv_node_u {
                    list: &raw mut opt_list,
                },
                format: sys::MPV_FORMAT_NODE_MAP,
            },
        ];

        let mut root_list = sys::mpv_node_list {
            num: if options.is_empty() { 3 } else { 4 },
            values: root_values.as_mut_ptr(),
            keys: root_keys.as_mut_ptr(),
        };
        let mut root_node = sys::mpv_node {
            u: sys::mpv_node_u {
                list: &raw mut root_list,
            },
            format: sys::MPV_FORMAT_NODE_MAP,
        };

        let mut result = sys::mpv_node {
            u: sys::mpv_node_u { int64: 0 },
            format: sys::MPV_FORMAT_NONE,
        };
        // SAFETY: The option tree stays alive through the command. mpv fills
        // the result node on success and transfers ownership to this caller.
        let code =
            unsafe { sys::mpv_command_node(self.handle, &raw mut root_node, &raw mut result) };
        let id = if code >= 0 {
            // SAFETY: `code >= 0` guarantees `result` is a valid node populated by `mpv_command_node`.
            unsafe { event::node_int(&result, b"playlist_entry_id") }
        } else {
            None
        };
        // SAFETY: mpv owns any result allocations even when a command reports an error; free once here.
        unsafe { sys::mpv_free_node_contents(&raw mut result) };
        check(code, || "loadfile_with_options".into())?;
        id.ok_or_else(|| Error {
            code: sys::MPV_ERROR_PROPERTY_UNAVAILABLE,
            context: "loadfile did not return a playlist entry ID".into(),
        })
    }

    /// Captures the current decoded video frame as tightly-packed straight BGRA
    /// via `screenshot-raw video`.
    pub fn screenshot_raw_video(&self) -> Result<RawFrame> {
        let mut arg_values: [sys::mpv_node; 2] = [
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: c"screenshot-raw".as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: c"video".as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
        ];
        let mut arg_list = sys::mpv_node_list {
            num: 2,
            values: arg_values.as_mut_ptr(),
            keys: ptr::null_mut(),
        };
        let mut args = sys::mpv_node {
            u: sys::mpv_node_u {
                list: &raw mut arg_list,
            },
            format: sys::MPV_FORMAT_NODE_ARRAY,
        };
        let mut result = sys::mpv_node {
            u: sys::mpv_node_u { int64: 0 },
            format: sys::MPV_FORMAT_NONE,
        };
        // SAFETY: `args` stays alive through `mpv_command_node`. On success, mpv
        // populates `result` and transfers ownership to this caller.
        let code = unsafe { sys::mpv_command_node(self.handle, &raw mut args, &raw mut result) };
        let frame = if code >= 0 {
            // SAFETY: `code >= 0` guarantees `result` is a valid node returned by `screenshot-raw`.
            unsafe { event::decode_raw_frame(&result) }
        } else {
            Err(Error {
                code,
                context: "screenshot-raw video".into(),
            })
        };
        // SAFETY: Free the result node contents exactly once regardless of command or decode outcome.
        unsafe { sys::mpv_free_node_contents(&raw mut result) };
        check(code, || "screenshot-raw video".into())?;
        frame
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<()> {
        with_cstr(name, |n| {
            with_cstr(value, |v| {
                // SAFETY: `self.handle` is valid and `n`, `v` are valid NUL-terminated C strings.
                check(
                    unsafe { sys::mpv_set_property_string(self.handle, n, v) },
                    // The value may be a URL, header or credential; keep only the name.
                    || format!("set_property {name}"),
                )
            })
        })
    }

    pub fn set_property_string_async(&self, name: &str, value: &str) -> Result<()> {
        with_cstr(name, |n| {
            with_cstr(value, |mut v| {
                // SAFETY: The live handle queues a copy of the NUL-terminated value.
                // MPV_FORMAT_STRING takes the address of the C string pointer.
                check(
                    unsafe {
                        sys::mpv_set_property_async(
                            self.handle,
                            0,
                            n,
                            sys::MPV_FORMAT_STRING,
                            (&mut v as *mut *const c_char).cast(),
                        )
                    },
                    || format!("set_property_async {name}"),
                )
            })
        })
    }

    pub fn get_property_async(
        &self,
        reply_userdata: u64,
        name: &str,
        format: Format,
    ) -> Result<()> {
        with_cstr(name, |n| {
            // SAFETY: The live handle queues a copy of the NUL-terminated property name.
            check(
                unsafe {
                    sys::mpv_get_property_async(self.handle, reply_userdata, n, format.raw())
                },
                || format!("get_property_async {name}"),
            )
        })
    }

    /// Sets a double property asynchronously (no round trip to the core).
    pub fn set_property_f64_async(&self, name: &str, value: f64) -> Result<()> {
        self.set_property_f64_with_reply(0, name, value)
    }

    /// A nonzero id is acknowledged by [`Event::CommandReply`].
    pub fn set_property_f64_with_reply(&self, id: u64, name: &str, mut value: f64) -> Result<()> {
        with_cstr(name, |n| {
            // SAFETY: `self.handle` is valid, `n` is a NUL-terminated C string, and `value`
            // points to a live `f64` matching `MPV_FORMAT_DOUBLE`.
            check(
                unsafe {
                    sys::mpv_set_property_async(
                        self.handle,
                        id,
                        n,
                        sys::MPV_FORMAT_DOUBLE,
                        &mut value as *mut f64 as *mut c_void,
                    )
                },
                || format!("set_property_async {name}={value}"),
            )
        })
    }

    pub fn get_property_f64(&self, name: &str) -> Result<f64> {
        let mut v = 0f64;
        with_cstr(name, |n| {
            // SAFETY: `self.handle` is valid, `n` is a NUL-terminated C string, and `v`
            // is a writable `f64` out-parameter matching `MPV_FORMAT_DOUBLE`.
            check(
                unsafe {
                    sys::mpv_get_property(
                        self.handle,
                        n,
                        sys::MPV_FORMAT_DOUBLE,
                        &mut v as *mut f64 as *mut c_void,
                    )
                },
                || format!("get_property {name}"),
            )
        })?;
        Ok(v)
    }

    /// Read both display dimensions atomically. Independent sub-property
    /// reads can straddle a video reconfiguration.
    pub fn video_output_size(&self) -> Option<(i64, i64)> {
        let mut node = sys::mpv_node {
            u: sys::mpv_node_u { int64: 0 },
            format: sys::MPV_FORMAT_NONE,
        };
        // SAFETY: the handle is live and the output matches MPV_FORMAT_NODE.
        let code = unsafe {
            sys::mpv_get_property(
                self.handle,
                c"video-out-params".as_ptr(),
                sys::MPV_FORMAT_NODE,
                (&raw mut node).cast(),
            )
        };
        if code < 0 {
            return None;
        }
        // SAFETY: successful get_property transfers ownership to this caller.
        // Extract only copied integers and release the node exactly once.
        unsafe {
            let size = event::display_size(&node);
            sys::mpv_free_node_contents(&raw mut node);
            size
        }
    }

    pub fn get_property_string(&self, name: &str) -> Result<String> {
        let p = with_cstr(name, |n| {
            // SAFETY: `self.handle` is valid and `n` is a NUL-terminated C string.
            Ok(unsafe { sys::mpv_get_property_string(self.handle, n) })
        })?;
        if p.is_null() {
            return Err(Error {
                code: sys::MPV_ERROR_PROPERTY_UNAVAILABLE,
                context: name.into(),
            });
        }
        // SAFETY: `p` is non-null and points to a NUL-terminated string allocated by libmpv.
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        // SAFETY: `p` was returned by `mpv_get_property_string` and is freed once here.
        unsafe { sys::mpv_free(p as *mut c_void) };
        Ok(s)
    }

    pub fn observe_property(&self, id: u64, name: &str, format: Format) -> Result<()> {
        with_cstr(name, |n| {
            // SAFETY: `self.handle` is valid and `n` is a valid NUL-terminated C string.
            check(
                unsafe { sys::mpv_observe_property(self.handle, id, n, format.raw()) },
                || format!("observe_property {name}"),
            )
        })
    }

    pub fn unobserve_property(&self, id: u64) -> Result<()> {
        // SAFETY: the handle remains valid for this call. The id is opaque to libmpv.
        check(
            unsafe { sys::mpv_unobserve_property(self.handle, id) },
            || "unobserve_property".into(),
        )
    }

    pub fn add_hook(&self, userdata: u64, name: &str) -> Result<()> {
        with_cstr(name, |n| {
            // SAFETY: mpv copies the C hook name while it is valid.
            check(
                unsafe { sys::mpv_hook_add(self.handle, userdata, n, 0) },
                || format!("add_hook {name}"),
            )
        })
    }

    /// Continues playback after handling a hook event.
    ///
    /// # Safety
    /// `id` must be the `id` from an [`Event::Hook`] delivered to this handle.
    /// Call this exactly once for that event. Using a different handle or ID,
    /// or calling it again even after an error, is undefined behavior.
    pub unsafe fn continue_hook(&self, id: u64) -> Result<()> {
        // SAFETY: The caller guarantees the ID belongs to an uncontinued hook on this handle.
        check(unsafe { sys::mpv_hook_continue(self.handle, id) }, || {
            "continue_hook".into()
        })
    }

    /// Interrupts a current or subsequent wait on this handle.
    pub fn wakeup(&self) {
        // SAFETY: The handle is live and mpv_wakeup is thread-safe.
        unsafe { sys::mpv_wakeup(self.handle) }
    }

    /// Waits for the next event. `timeout < 0` waits forever. Returns `None` on timeout.
    pub fn wait_event(&self, timeout: f64) -> Option<Event> {
        let _wait = self.wait_lock.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `mpv_wait_event` returns an `mpv_event` pointer valid until the next
        // `mpv_wait_event` call on this handle; guard against unexpected null defensively.
        let raw = unsafe { sys::mpv_wait_event(self.handle, timeout) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is non-null and remains valid until the next `mpv_wait_event` under `wait_lock`.
        let ev = unsafe { &*raw };
        // SAFETY: `ev` came from `mpv_wait_event` and is valid for the duration of `wait_lock`.
        unsafe { event::decode_event(ev) }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        if let Some(stream) = &self.stream {
            stream.cancel();
        }
        if self.event_thread.is_some() {
            // SAFETY: unregister on the live handle before the allocation drops.
            unsafe { sys::mpv_set_wakeup_callback(self.handle, None, ptr::null_mut()) };
        }
        // SAFETY: `self.handle` was created by `mpv_create` and is destroyed once on drop.
        unsafe { sys::mpv_terminate_destroy(self.handle) }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::sync::Arc;

    use super::{Error, Mpv, RenderHandle, Result, with_cstr};

    fn roundtrip_with_cstr(input: &str) -> String {
        with_cstr(input, |ptr| {
            assert!(!ptr.is_null());
            // SAFETY: `with_cstr` always passes a valid NUL-terminated C string for the callback duration.
            Ok(unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned())
        })
        .unwrap()
    }

    fn rejects_with_cstr(input: &str) -> Error {
        with_cstr(input, |_| -> Result<()> {
            panic!("an interior NUL must not reach libmpv")
        })
        .unwrap_err()
    }

    #[test]
    fn with_cstr_handles_short_boundary_and_interior_nul() {
        assert_eq!(roundtrip_with_cstr(""), "");
        assert_eq!(roundtrip_with_cstr("volume"), "volume");

        let s127 = "a".repeat(127);
        assert_eq!(roundtrip_with_cstr(&s127), s127);

        let s128 = "b".repeat(128);
        assert_eq!(roundtrip_with_cstr(&s128), s128);

        let s200 = "c".repeat(200);
        assert_eq!(roundtrip_with_cstr(&s200), s200);

        // Stripping NUL bytes would hand mpv a different path or URL than the caller
        // passed, so both the stack and heap paths reject them without echoing input.
        let long_with_nul = format!("{}\0{}", "x".repeat(100), "y".repeat(100));
        for input in ["\0", "ab\0cd\0ef", "secret-token\0", long_with_nul.as_str()] {
            let error = rejects_with_cstr(input);
            assert_eq!(error.code, super::sys::MPV_ERROR_INVALID_PARAMETER);
            assert!(!error.context.contains("secret"));
        }
        let long_secret = format!("{}secret\0", "z".repeat(200));
        let error = super::cstr(&long_secret).unwrap_err();
        assert_eq!(error.code, super::sys::MPV_ERROR_INVALID_PARAMETER);
        assert!(!error.context.contains("secret"));
    }

    #[test]
    fn with_cstr_array_handles_stack_heap_and_interior_nul() {
        let read_all = |args: &[&str]| -> Result<Vec<String>> {
            super::with_cstr_array(args, |mut p| {
                let mut out = Vec::new();
                // SAFETY: `with_cstr_array` yields a NULL-terminated array of NUL-terminated C strings.
                unsafe {
                    while !(*p).is_null() {
                        out.push(CStr::from_ptr(*p).to_string_lossy().into_owned());
                        p = p.add(1);
                    }
                }
                Ok(out)
            })
        };
        assert_eq!(read_all(&[]).unwrap(), Vec::<String>::new());
        assert_eq!(
            read_all(&["seek", "5.0", "relative"]).unwrap(),
            vec!["seek", "5.0", "relative"]
        );
        // Exceeds 7-arg stack cap -> heap fallback
        let many = ["a", "b", "c", "d", "e", "f", "g", "h"];
        assert_eq!(read_all(&many).unwrap(), many);
        // Exceeds 512-byte arena -> heap fallback
        let big = "x".repeat(600);
        assert_eq!(
            read_all(&["loadfile", &big]).unwrap(),
            vec!["loadfile", &big]
        );
        // Interior NUL rejected in both stack and heap paths without echoing input
        let err = read_all(&["seek", "secret\0val"]).unwrap_err();
        assert_eq!(err.code, super::sys::MPV_ERROR_INVALID_PARAMETER);
        assert!(!err.context.contains("secret"));
        let err_heap = read_all(&["a", "b", "c", "d", "e", "f", "g", "secret\0val"]).unwrap_err();
        assert_eq!(err_heap.code, super::sys::MPV_ERROR_INVALID_PARAMETER);
        assert!(!err_heap.context.contains("secret"));
    }

    #[test]
    fn error_display_clamps_i32_min_without_c_negation_overflow() {
        let err = Error {
            code: i32::MIN,
            context: "min-code".into(),
        };
        let rendered = err.to_string();
        assert!(rendered.contains(&i32::MIN.to_string()));
        assert!(rendered.contains("min-code"));
    }

    #[test]
    fn headless_mpv_loadfile_with_options_and_render_handle() -> Result<()> {
        let mut mpv = Mpv::create()?;
        mpv.set_option("vo", "null")?;
        mpv.set_option("ao", "null")?;
        mpv.set_option("idle", "yes")?;
        match mpv.set_option("osc", "no") {
            Ok(()) => {}
            Err(e) if e.code == -5 => {}
            Err(e) => return Err(e),
        }
        mpv.set_option("config", "no")?;
        mpv.initialize()?;

        mpv.loadfile_with_options(
            "memory://",
            "replace",
            &[
                ("http-header-fields-append", "Authorization: Bearer tok"),
                ("http-header-fields-append", "Cookie: a=1, b=2"),
            ],
        )?;
        mpv.loadfile_with_options("memory://", "replace", &[])?;

        let mpv = Arc::new(mpv);
        let render_handle = RenderHandle::new(Arc::clone(&mpv));
        render_handle.set_display_color_target("bt.709", "bt.1886")?;
        assert_eq!(mpv.get_property_string("target-prim")?, "bt.709");
        assert_eq!(mpv.get_property_string("target-trc")?, "bt.1886");
        render_handle.set_display_icc_profile("")?;

        Ok(())
    }

    #[test]
    fn headless_mpv_screenshot_raw_video_decodes_bgra_frame() -> Result<()> {
        use std::time::{Duration, Instant};

        let mut mpv = Mpv::create()?;
        for (k, v) in [
            ("vo", "null"),
            ("ao", "null"),
            ("aid", "no"),
            ("sid", "no"),
            ("hwdec", "no"),
            ("idle", "yes"),
            ("config", "no"),
            ("access-references", "no"),
            ("keep-open", "yes"),
        ] {
            mpv.set_option(k, v)?;
        }
        for opt in ["osc", "load-scripts"] {
            match mpv.set_option(opt, "no") {
                Ok(()) => {}
                Err(e) if e.code == -5 => {}
                Err(e) => return Err(e),
            }
        }
        mpv.initialize()?;

        // 16x16 YUV420 synthetic clip (10 fps, 2 seconds).
        let clip = format!(
            "memory://YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(20)
        );
        mpv.loadfile_with_options(&clip, "replace", &[("pause", "yes")])?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            match mpv.screenshot_raw_video() {
                Ok(frame) => break frame,
                Err(err) if Instant::now() < deadline => {
                    let _ = mpv.wait_event(0.02);
                    let _ = err;
                }
                Err(err) => return Err(err),
            }
        };

        assert_eq!(mpv.video_output_size(), Some((16, 16)));
        assert_eq!(frame.width, 16);
        assert_eq!(frame.height, 16);
        assert_eq!(frame.stride, 16 * 4);
        assert_eq!(frame.bgra.len(), 16 * 16 * 4);
        assert!(frame.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0xFF));
        Ok(())
    }

    #[test]
    fn headless_mpv_screenshot_raw_video_preserves_bgra_channel_order_with_scale_filter()
    -> Result<()> {
        use std::time::{Duration, Instant};

        let mut mpv = Mpv::create()?;
        for (k, v) in [
            ("vo", "null"),
            ("ao", "null"),
            ("aid", "no"),
            ("sid", "no"),
            ("hwdec", "no"),
            ("idle", "yes"),
            ("config", "no"),
            ("access-references", "no"),
            ("keep-open", "yes"),
            ("hr-seek", "no"),
            ("vf", "scale=w=240:h=-2:flags=fast_bilinear"),
        ] {
            mpv.set_option(k, v)?;
        }
        for opt in ["osc", "load-scripts"] {
            match mpv.set_option(opt, "no") {
                Ok(()) => {}
                Err(e) if e.code == -5 => {}
                Err(e) => return Err(e),
            }
        }
        mpv.initialize()?;

        // Pure red YUV420 (C420jpeg: Y=76, Cb=85, Cr=255) written to a temp file so binary bytes pass cleanly.
        let mut y4m = Vec::from(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n".as_slice());
        for _ in 0..10 {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.resize(y4m.len() + 32 * 16, 76); // Y
            y4m.resize(y4m.len() + 16 * 8, 85); // U (Cb)
            y4m.resize(y4m.len() + 16 * 8, 255); // V (Cr)
        }
        let path = std::env::temp_dir().join(format!(
            "iris_mpv_red_bgra_{}_{:?}.y4m",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, &y4m).expect("write temp y4m");
        let load_res = mpv.loadfile_with_options(
            path.to_str().expect("utf-8 temp path"),
            "replace",
            &[("pause", "yes")],
        );
        let res = (|| -> Result<super::RawFrame> {
            load_res?;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match mpv.screenshot_raw_video() {
                    Ok(frame) => return Ok(frame),
                    Err(_) if Instant::now() < deadline => {
                        let _ = mpv.wait_event(0.02);
                    }
                    Err(err) => return Err(err),
                }
            }
        })();
        let _ = std::fs::remove_file(&path);
        let frame = res?;
        assert_eq!(frame.width, 240);
        assert_eq!(frame.height, 120);
        // Center pixel must be pure red in straight BGRA: [B~0, G~0, R~255, A=255].
        let center =
            ((frame.height / 2) as usize * frame.width as usize + (frame.width / 2) as usize) * 4;
        let px = &frame.bgra[center..center + 4];
        assert!(
            px[2] > 210 && px[0] < 40 && px[1] < 40 && px[3] == 0xFF,
            "expected pure red in straight BGRA [B,G,R,A], got {px:?}"
        );
        Ok(())
    }
}
