//! Single-use, read-only libmpv input. Only the existing event worker
//! registers a stream. Native callbacks never invoke the client or perform
//! network I/O. A full queue applies backpressure to the authorized producer.
use super::{Mpv, Result, check, cstr, sys};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    time::Duration,
};

const URI: &str = "irislive://media";
struct Reader {
    queue: Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    offset: usize,
}
struct Pipe {
    reader: Mutex<Reader>,
    opened: AtomicBool,
    cancelled: AtomicBool,
}
#[derive(Clone)]
pub struct LiveStream(Arc<Pipe>);
pub struct LiveWriter {
    queue: SyncSender<Vec<u8>>,
    stream: std::sync::Weak<Pipe>,
}
pub enum Push {
    Queued,
    Full(Vec<u8>),
    Closed,
}

impl LiveStream {
    pub const URI: &'static str = URI;

    pub fn channel(first: Vec<u8>) -> (Self, LiveWriter) {
        let (tx, rx) = sync_channel(1);
        let pipe = Arc::new(Pipe {
            reader: Mutex::new(Reader {
                queue: rx,
                chunk: first,
                offset: 0,
            }),
            opened: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let writer = LiveWriter {
            queue: tx,
            stream: Arc::downgrade(&pipe),
        };
        (Self(pipe), writer)
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
    }
}

impl LiveWriter {
    pub fn push(&self, data: Vec<u8>) -> Push {
        if data.is_empty()
            || self
                .stream
                .upgrade()
                .is_none_or(|s| s.cancelled.load(Ordering::Acquire))
        {
            return Push::Closed;
        }
        match self.queue.try_send(data) {
            Ok(()) => Push::Queued,
            Err(TrySendError::Full(chunk)) => Push::Full(chunk),
            Err(TrySendError::Disconnected(_)) => Push::Closed,
        }
    }
}

// SAFETY for all callbacks: the registered Arc in Mpv keeps the Pipe
// allocation alive until mpv_terminate_destroy has closed every stream and
// finished every callback. No callback assumes exclusive access to Pipe.
unsafe extern "C" fn open(
    user: *mut c_void,
    uri: *mut c_char,
    info: *mut sys::mpv_stream_cb_info,
) -> c_int {
    if user.is_null() || uri.is_null() || info.is_null() {
        return -1;
    }
    // SAFETY: mpv supplies the terminated URI and the original registration.
    let (uri, pipe) = unsafe { (CStr::from_ptr(uri), &*user.cast::<Pipe>()) };
    if uri.to_bytes() != URI.as_bytes()
        || pipe.cancelled.load(Ordering::Acquire)
        || pipe.opened.swap(true, Ordering::AcqRel)
    {
        return -1;
    }
    // SAFETY: mpv supplies writable stream info with the client API 2.x layout.
    unsafe {
        info.write(sys::mpv_stream_cb_info {
            cookie: user,
            read_fn: read,
            seek_fn: None,
            size_fn: None,
            close_fn: stop,
            cancel_fn: Some(stop),
        });
    }
    0
}

unsafe extern "C" fn stop(cookie: *mut c_void) {
    // SAFETY: cookie is the address installed by open and outlives close.
    let pipe = unsafe { &*cookie.cast::<Pipe>() };
    pipe.cancelled.store(true, Ordering::Release);
}

unsafe extern "C" fn read(cookie: *mut c_void, out: *mut c_char, capacity: u64) -> i64 {
    if out.is_null() || capacity == 0 {
        return -1;
    }
    // SAFETY: cancellation can run concurrently but cannot release this pipe.
    let pipe = unsafe { &*cookie.cast::<Pipe>() };
    let Ok(mut reader) = pipe.reader.lock() else {
        return -1;
    };
    loop {
        if pipe.cancelled.load(Ordering::Acquire) {
            return -1;
        }
        if reader.offset < reader.chunk.len() {
            let bytes = &reader.chunk[reader.offset..];
            let length = bytes
                .len()
                .min(usize::try_from(capacity).unwrap_or(usize::MAX))
                .min(i64::MAX as usize);
            // SAFETY: at most capacity bytes are written to mpv's private
            // buffer, disjoint from our locked Vec. No uninitialized Rust slice.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), length);
            }
            reader.offset += length;
            return length as i64;
        }
        reader.chunk = Vec::new();
        reader.offset = 0;
        match reader.queue.recv_timeout(Duration::from_millis(20)) {
            Ok(bytes) => reader.chunk = bytes,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return 0,
        }
    }
}

impl Mpv {
    pub fn install_live(&mut self, stream: LiveStream) -> Result<()> {
        if self.stream.is_some() {
            return Err(super::Error {
                code: sys::MPV_ERROR_INVALID_PARAMETER,
                context: "live stream already installed".into(),
            });
        }
        let data = Arc::as_ptr(&stream.0).cast_mut().cast::<c_void>();
        self.stream = Some(stream);
        // SAFETY: the callback state is pinned by the above Arc until Drop
        // finishes terminating the instance, including on registration error.
        check(
            unsafe { sys::mpv_stream_cb_add_ro(self.raw(), c"irislive".as_ptr(), data, open) },
            || "register live source".into(),
        )
    }

    /// A single element MPV_FORMAT_NODE_ARRAY, so colons, commas, spaces
    /// and playlist punctuation cannot turn the path into multiple inputs.
    pub fn set_audio_file(&mut self, path: &std::ffi::OsStr) -> Result<()> {
        let path = cstr(path.to_str().ok_or_else(|| super::Error {
            code: sys::MPV_ERROR_INVALID_PARAMETER,
            context: "audio input path".into(),
        })?)?;
        let mut value = sys::mpv_node {
            format: sys::MPV_FORMAT_STRING,
            u: sys::mpv_node_u {
                string: path.as_ptr().cast_mut(),
            },
        };
        let mut list = sys::mpv_node_list {
            num: 1,
            values: &mut value,
            keys: ptr::null_mut(),
        };
        let mut array = sys::mpv_node {
            format: sys::MPV_FORMAT_NODE_ARRAY,
            u: sys::mpv_node_u { list: &mut list },
        };
        // SAFETY: mpv_set_option copies the tree before returning. The
        // non-null string and both node layers stay alive throughout.
        check(
            unsafe {
                sys::mpv_set_option(
                    self.raw(),
                    c"audio-files".as_ptr(),
                    sys::MPV_FORMAT_NODE,
                    ptr::from_mut(&mut array).cast(),
                )
            },
            || "attach authorized audio".into(),
        )
    }
}
