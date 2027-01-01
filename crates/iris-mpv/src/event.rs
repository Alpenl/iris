//! Safe event and node decoding helpers for libmpv FFI.

use std::ffi::{CStr, c_char, c_int};

use crate::sys;
mod timeline;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Audio,
    Subtitle,
}

/// One selectable track inside the media file. The language and the title are
/// the file's own words, so they are for display only.
#[derive(Clone, PartialEq, Eq)]
pub struct Track {
    pub kind: TrackKind,
    pub id: u32,
    pub language: String,
    pub title: String,
}

// Event logging must not repeat text out of the user's file.
impl std::fmt::Debug for Track {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Track")
            .field("kind", &self.kind)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Value of an observed property.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    Flag(bool),
    Int(i64),
    Double(f64),
    Str(String),
    Tracks(Vec<Track>),
    Chapters(Vec<std::time::Duration>),
    SeekableRanges(Vec<std::ops::Range<std::time::Duration>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Flag,
    Int,
    Double,
    Str,
    /// Audio and subtitle entries of the track-list node.
    Tracks,
    /// Copy only the timestamps in chapter-list and demuxer-cache-state.
    Timeline,
}

impl Format {
    pub(crate) fn raw(self) -> sys::mpv_format {
        match self {
            Format::Flag => sys::MPV_FORMAT_FLAG,
            Format::Int => sys::MPV_FORMAT_INT64,
            Format::Double => sys::MPV_FORMAT_DOUBLE,
            Format::Str => sys::MPV_FORMAT_STRING,
            Format::Tracks | Format::Timeline => sys::MPV_FORMAT_NODE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Eof,
    Stop,
    Quit,
    Error,
    Redirect,
    Other(i32),
}

#[derive(Debug, Clone)]
pub enum Event {
    Shutdown,
    CommandReply {
        id: u64,
        error: i32,
    },
    GetPropertyReply {
        id: u64,
        error: i32,
        name: String,
        value: Value,
    },
    Log {
        prefix: String,
        level: String,
        text: String,
    },
    StartFile(i64),
    EndFile {
        reason: EndReason,
        error: i32,
        playlist_entry_id: i64,
    },
    FileLoaded,
    VideoReconfig,
    AudioReconfig,
    Seek,
    PlaybackRestart,
    PropertyChange {
        id: u64,
        name: String,
        value: Value,
    },
    QueueOverflow,
    Hook {
        userdata: u64,
        id: u64,
    },
    Other(i32),
}

/// Decodes a raw `mpv_event` into an owned [`Event`], returning `None` for
/// `MPV_EVENT_NONE` and falling back to [`Event::Other`] if an expected payload
/// pointer is unexpectedly null.
///
/// # Safety
/// `ev` must come from `mpv_wait_event` (or a valid synthetic test event whose
/// non-null `data` pointer matches `ev.event_id`).
pub(crate) unsafe fn decode_event(ev: &sys::mpv_event) -> Option<Event> {
    let event = match ev.event_id {
        sys::MPV_EVENT_NONE => return None,
        sys::MPV_EVENT_SHUTDOWN => Event::Shutdown,
        sys::MPV_EVENT_COMMAND_REPLY | sys::MPV_EVENT_SET_PROPERTY_REPLY
            if ev.reply_userdata != 0 =>
        {
            Event::CommandReply {
                id: ev.reply_userdata,
                error: ev.error,
            }
        }
        sys::MPV_EVENT_GET_PROPERTY_REPLY if ev.reply_userdata != 0 => {
            if ev.error < 0 || ev.data.is_null() {
                Event::GetPropertyReply {
                    id: ev.reply_userdata,
                    error: ev.error,
                    name: String::new(),
                    value: Value::None,
                }
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_property`.
                let (name, value) = unsafe { decode_property(&*ev.data.cast()) };
                Event::GetPropertyReply {
                    id: ev.reply_userdata,
                    error: ev.error,
                    name,
                    value,
                }
            }
        }
        sys::MPV_EVENT_LOG_MESSAGE => {
            if ev.data.is_null() {
                Event::Other(ev.event_id)
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_log_message`
                // whose string fields are nullable NUL-terminated C strings.
                unsafe {
                    let m = &*ev.data.cast::<sys::mpv_event_log_message>();
                    Event::Log {
                        prefix: lossy(m.prefix),
                        level: lossy(m.level),
                        text: lossy(m.text),
                    }
                }
            }
        }
        sys::MPV_EVENT_START_FILE => {
            if ev.data.is_null() {
                Event::Other(ev.event_id)
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_start_file`.
                let data = unsafe { &*ev.data.cast::<sys::mpv_event_start_file>() };
                Event::StartFile(data.playlist_entry_id)
            }
        }
        sys::MPV_EVENT_END_FILE => {
            if ev.data.is_null() {
                Event::Other(ev.event_id)
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_end_file`.
                let e = unsafe { &*ev.data.cast::<sys::mpv_event_end_file>() };
                let reason = match e.reason {
                    sys::MPV_END_FILE_REASON_EOF => EndReason::Eof,
                    sys::MPV_END_FILE_REASON_STOP => EndReason::Stop,
                    sys::MPV_END_FILE_REASON_QUIT => EndReason::Quit,
                    sys::MPV_END_FILE_REASON_ERROR => EndReason::Error,
                    sys::MPV_END_FILE_REASON_REDIRECT => EndReason::Redirect,
                    other => EndReason::Other(other),
                };
                Event::EndFile {
                    reason,
                    error: e.error,
                    playlist_entry_id: e.playlist_entry_id,
                }
            }
        }
        sys::MPV_EVENT_FILE_LOADED => Event::FileLoaded,
        sys::MPV_EVENT_VIDEO_RECONFIG => Event::VideoReconfig,
        sys::MPV_EVENT_AUDIO_RECONFIG => Event::AudioReconfig,
        sys::MPV_EVENT_SEEK => Event::Seek,
        sys::MPV_EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
        sys::MPV_EVENT_PROPERTY_CHANGE => {
            if ev.data.is_null() {
                Event::Other(ev.event_id)
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_property`.
                let (name, value) = unsafe { decode_property(&*ev.data.cast()) };
                Event::PropertyChange {
                    id: ev.reply_userdata,
                    name,
                    value,
                }
            }
        }
        sys::MPV_EVENT_QUEUE_OVERFLOW => Event::QueueOverflow,
        sys::MPV_EVENT_HOOK => {
            if ev.data.is_null() {
                Event::Other(ev.event_id)
            } else {
                // SAFETY: `ev.data` is non-null and points to `mpv_event_hook`.
                let data = unsafe { &*ev.data.cast::<sys::mpv_event_hook>() };
                Event::Hook {
                    userdata: ev.reply_userdata,
                    id: data.id,
                }
            }
        }
        other => Event::Other(other),
    };
    Some(event)
}

/// Decoded straight-BGRA video frame captured via `screenshot-raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
}

const MAX_MAP_ENTRIES: usize = 1024;

/// # Safety
/// `result` must be a valid live libmpv node.
unsafe fn map_entries(result: &sys::mpv_node) -> Option<(&[*mut c_char], &[sys::mpv_node])> {
    if result.format != sys::MPV_FORMAT_NODE_MAP {
        return None;
    }
    // SAFETY: `format == MPV_FORMAT_NODE_MAP` selects the `list` union field.
    let list = unsafe { result.u.list.as_ref()? };
    let len = usize::try_from(list.num).ok()?;
    if len == 0 || len > MAX_MAP_ENTRIES || list.keys.is_null() || list.values.is_null() {
        return None;
    }
    // SAFETY: `keys` and `values` are non-null arrays of at least `len` elements for `result`'s lifetime.
    unsafe {
        Some((
            std::slice::from_raw_parts(list.keys, len),
            std::slice::from_raw_parts(list.values, len),
        ))
    }
}

/// # Safety
/// `result` must be a valid mpv node returned by a successful `screenshot-raw` command.
pub(crate) unsafe fn decode_raw_frame(result: &sys::mpv_node) -> crate::Result<RawFrame> {
    const MAX_DIM: u32 = 16_384;
    const MAX_BYTES: usize = 64 * 1024 * 1024;

    let err = |msg: &str| crate::Error {
        code: sys::MPV_ERROR_INVALID_PARAMETER,
        context: format!("screenshot-raw: {msg}"),
    };

    // SAFETY: `result` is a valid live node owned by the caller.
    let (keys, values) = unsafe { map_entries(result) }.ok_or_else(|| err("invalid result map"))?;

    let mut width_i64: Option<i64> = None;
    let mut height_i64: Option<i64> = None;
    let mut stride_i64: Option<i64> = None;
    let mut format_ptr: Option<*const c_char> = None;
    let mut byte_array: Option<*mut sys::mpv_byte_array> = None;

    for (&key_ptr, value) in keys.iter().zip(values) {
        if key_ptr.is_null() {
            continue;
        }
        // SAFETY: `key_ptr` is non-null and points to a valid NUL-terminated C string.
        let key = unsafe { CStr::from_ptr(key_ptr) }.to_bytes();
        match (key, value.format) {
            // SAFETY: `value.format == MPV_FORMAT_INT64` selects the `int64` union field.
            (b"w", sys::MPV_FORMAT_INT64) => width_i64 = Some(unsafe { value.u.int64 }),
            // SAFETY: `value.format == MPV_FORMAT_INT64` selects the `int64` union field.
            (b"h", sys::MPV_FORMAT_INT64) => height_i64 = Some(unsafe { value.u.int64 }),
            // SAFETY: `value.format == MPV_FORMAT_INT64` selects the `int64` union field.
            (b"stride", sys::MPV_FORMAT_INT64) => stride_i64 = Some(unsafe { value.u.int64 }),
            (b"format", sys::MPV_FORMAT_STRING) => {
                // SAFETY: `value.format == MPV_FORMAT_STRING` selects the nullable C string field.
                format_ptr = Some(unsafe { value.u.string });
            }
            (b"data", sys::MPV_FORMAT_BYTE_ARRAY) => {
                // SAFETY: `value.format == MPV_FORMAT_BYTE_ARRAY` selects the `ba` union field.
                byte_array = Some(unsafe { value.u.ba });
            }
            _ => {}
        }
    }

    let width = width_i64
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0 && v <= MAX_DIM)
        .ok_or_else(|| err("missing or out-of-range width"))?;
    let height = height_i64
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0 && v <= MAX_DIM)
        .ok_or_else(|| err("missing or out-of-range height"))?;
    let src_stride = stride_i64
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| err("missing or invalid stride"))?;
    let fmt_ptr = format_ptr.ok_or_else(|| err("missing format"))?;
    // SAFETY: `fmt_ptr` is either null or a valid NUL-terminated C string inside `result`.
    let fmt = if fmt_ptr.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(fmt_ptr) }.to_bytes()
    };
    let force_opaque = match fmt {
        b"bgr0" => true,
        b"bgra" => false,
        other => {
            return Err(crate::Error {
                code: sys::MPV_ERROR_INVALID_PARAMETER,
                context: format!(
                    "screenshot-raw: unsupported pixel format {}",
                    String::from_utf8_lossy(other)
                ),
            });
        }
    };

    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| err("row byte overflow"))?;
    if src_stride < row_bytes {
        return Err(err("stride smaller than row width"));
    }
    let out_bytes = row_bytes
        .checked_mul(height as usize)
        .filter(|&n| n <= MAX_BYTES)
        .ok_or_else(|| err("frame exceeds byte cap"))?;
    let min_src_bytes = src_stride
        .checked_mul((height as usize).saturating_sub(1))
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(|| err("source byte size overflow"))?;

    let ba_ptr = byte_array.ok_or_else(|| err("missing data byte array"))?;
    if ba_ptr.is_null() {
        return Err(err("null data byte array"));
    }
    // SAFETY: `ba_ptr` is a valid non-null `mpv_byte_array` owned by `result`.
    let ba = unsafe { &*ba_ptr };
    if ba.data.is_null() || ba.size < min_src_bytes {
        return Err(err("byte array data is null or truncated"));
    }

    // SAFETY: `ba.data` is valid for `ba.size >= min_src_bytes` bytes while `result` is live.
    let src = unsafe { std::slice::from_raw_parts(ba.data.cast::<u8>(), ba.size) };
    let mut bgra = Vec::with_capacity(out_bytes);
    if src_stride == row_bytes {
        bgra.extend_from_slice(&src[..out_bytes]);
    } else {
        for y in 0..(height as usize) {
            let start = y * src_stride;
            bgra.extend_from_slice(&src[start..start + row_bytes]);
        }
    }
    if force_opaque {
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
    }

    Ok(RawFrame {
        width,
        height,
        stride: row_bytes,
        bgra,
    })
}

/// # Safety
/// `result` must be a valid mpv node returned by a successful command or property read.
pub(crate) unsafe fn node_int(result: &sys::mpv_node, field: &[u8]) -> Option<i64> {
    // SAFETY: the map and all its values live for the duration of this call.
    let value = unsafe { field_node(result, field)? };
    if value.format != sys::MPV_FORMAT_INT64 {
        return None;
    }
    // SAFETY: the format selects the active union member.
    Some(unsafe { value.u.int64 })
}

unsafe fn field_node<'a>(result: &'a sys::mpv_node, field: &[u8]) -> Option<&'a sys::mpv_node> {
    // SAFETY: caller keeps `result` alive for `'a`.
    let (keys, values) = unsafe { map_entries(result)? };
    for (&key_ptr, value) in keys.iter().zip(values) {
        if !key_ptr.is_null() && unsafe { CStr::from_ptr(key_ptr) }.to_bytes() == field {
            return Some(value);
        }
    }
    None
}

/// Longer names are dropped, not cut: a file can carry anything here.
const MAX_TRACK_TEXT: usize = 256;

/// # Safety
/// `track` must be a live libmpv map node.
unsafe fn field_text(track: &sys::mpv_node, field: &[u8]) -> Option<String> {
    // SAFETY: the caller keeps the map alive.
    let node = unsafe { field_node(track, field)? };
    if node.format != sys::MPV_FORMAT_STRING {
        return None;
    }
    // SAFETY: the tag above selects the string member.
    let ptr = unsafe { node.u.string };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: a non-null libmpv string is NUL terminated.
    let text = unsafe { CStr::from_ptr(ptr) };
    (text.to_bytes().len() <= MAX_TRACK_TEXT).then(|| text.to_string_lossy().into_owned())
}

/// Copy the audio and subtitle entries out of the event. No path leaves it.
///
/// # Safety
/// `node` must be a live libmpv property result.
unsafe fn tracks(node: &sys::mpv_node) -> Option<Vec<Track>> {
    if node.format != sys::MPV_FORMAT_NODE_ARRAY {
        return None;
    }
    // SAFETY: a live array node selects the list member.
    let list = unsafe { node.u.list.as_ref()? };
    let len = usize::try_from(list.num).ok()?;
    if len > 1024 || (len != 0 && list.values.is_null()) {
        return None;
    }
    let mut tracks: Vec<Track> = Vec::new();
    for i in 0..len {
        // SAFETY: libmpv supplies len values, borrowed until the next event.
        let track = unsafe { &*list.values.add(i) };
        // SAFETY: the track map belongs to the same libmpv event.
        let kind = match unsafe { field_text(track, b"type")? }.as_str() {
            "audio" => TrackKind::Audio,
            "sub" => TrackKind::Subtitle,
            _ => continue,
        };
        // SAFETY: same live map as above.
        let id = u32::try_from(unsafe { node_int(track, b"id")? }).ok()?;
        if id == 0 || tracks.iter().any(|t| t.kind == kind && t.id == id) {
            return None;
        }
        // SAFETY: same live map as above.
        let text = |field: &[u8]| unsafe { field_text(track, field) }.unwrap_or_default();
        tracks.push(Track {
            kind,
            id,
            language: text(b"lang"),
            title: text(b"title"),
        });
    }
    Some(tracks)
}

/// # Safety
/// `node` must be a live libmpv property result.
pub(crate) unsafe fn display_size(node: &sys::mpv_node) -> Option<(i64, i64)> {
    // SAFETY: both fields belong to the same live, immutable node.
    let (w, h) = unsafe { (node_int(node, b"dw")?, node_int(node, b"dh")?) };
    (w > 0 && h > 0).then_some((w, h))
}

/// # Safety
/// `p` must point to a valid `mpv_event_property` whose `data` matches `p.format`.
unsafe fn decode_property(p: &sys::mpv_event_property) -> (String, Value) {
    // SAFETY: `p.name` is either null or a valid NUL-terminated C string from mpv.
    let name = unsafe { lossy(p.name) };
    let value = if p.data.is_null() {
        Value::None
    } else {
        // SAFETY: `p.data` is non-null and its layout matches `p.format` per `client.h`.
        unsafe {
            match p.format {
                sys::MPV_FORMAT_FLAG => Value::Flag(*p.data.cast::<c_int>() != 0),
                sys::MPV_FORMAT_INT64 => Value::Int(*p.data.cast::<i64>()),
                sys::MPV_FORMAT_DOUBLE => Value::Double(*p.data.cast::<f64>()),
                sys::MPV_FORMAT_STRING => Value::Str(lossy(*p.data.cast::<*const c_char>())),
                sys::MPV_FORMAT_NODE if name == "track-list" => {
                    tracks(&*p.data.cast()).map_or(Value::None, Value::Tracks)
                }
                sys::MPV_FORMAT_NODE if name == "chapter-list" => {
                    timeline::chapters(&*p.data.cast()).map_or(Value::None, Value::Chapters)
                }
                sys::MPV_FORMAT_NODE if name == "demuxer-cache-state" => {
                    timeline::ranges(&*p.data.cast()).map_or(Value::None, Value::SeekableRanges)
                }
                _ => Value::None,
            }
        }
    };
    (name, value)
}

/// Converts a nullable C string pointer from an mpv event into an owned `String`.
///
/// # Safety
/// `p` must be either null or a valid pointer to a NUL-terminated C string.
unsafe fn lossy(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: Caller guarantees `p` points to a valid NUL-terminated C string when non-null.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CString, c_int};
    use std::ptr;

    use crate::sys;

    use super::{EndReason, Event, Value, decode_event, decode_raw_frame, node_int};

    fn int_node(int64: i64) -> sys::mpv_node {
        sys::mpv_node {
            u: sys::mpv_node_u { int64 },
            format: sys::MPV_FORMAT_INT64,
        }
    }

    fn map_node(list: *mut sys::mpv_node_list) -> sys::mpv_node {
        sys::mpv_node {
            u: sys::mpv_node_u { list },
            format: sys::MPV_FORMAT_NODE_MAP,
        }
    }

    #[test]
    fn track_lists_ignore_video_and_reject_invalid_ids_and_lengths() {
        let mut keys = [c"type".as_ptr().cast_mut(), c"id".as_ptr().cast_mut()];
        let mut fields = [
            sys::mpv_node {
                u: sys::mpv_node_u {
                    string: c"audio".as_ptr().cast_mut(),
                },
                format: sys::MPV_FORMAT_STRING,
            },
            int_node(17),
        ];
        let mut parse = |fields: &mut [sys::mpv_node; 2], count: i32, null_items: bool| {
            assert!(count <= 2 || null_items);
            let mut map = sys::mpv_node_list {
                num: 2,
                keys: keys.as_mut_ptr(),
                values: fields.as_mut_ptr(),
            };
            let entry = map_node(&raw mut map);
            let mut items = [entry, entry];
            let mut list = sys::mpv_node_list {
                num: count,
                keys: ptr::null_mut(),
                values: if null_items {
                    ptr::null_mut()
                } else {
                    items.as_mut_ptr()
                },
            };
            let node = sys::mpv_node {
                format: sys::MPV_FORMAT_NODE_ARRAY,
                u: sys::mpv_node_u {
                    list: &raw mut list,
                },
            };
            // SAFETY: both maps and all strings live through decoding.
            // Invalid counts only appear alongside a null item pointer.
            unsafe { super::tracks(&node) }
                .map(|tracks| tracks.iter().map(|track| track.id).collect::<Vec<_>>())
        };
        assert_eq!(parse(&mut fields, 1, false), Some(vec![17]));
        assert_eq!(parse(&mut fields, 2, false), None);
        fields[1].u.int64 = -1;
        assert_eq!(parse(&mut fields, 1, false), None);
        fields[1].format = sys::MPV_FORMAT_NONE;
        assert_eq!(parse(&mut fields, 1, false), None);
        fields[1] = int_node(17);
        fields[0].u.string = c"sub".as_ptr().cast_mut();
        assert_eq!(parse(&mut fields, 1, false), Some(vec![17]));
        fields[0].u.string = c"video".as_ptr().cast_mut();
        assert_eq!(parse(&mut fields, 1, false), Some(vec![]));
        fields[0].u.string = ptr::null_mut();
        assert_eq!(parse(&mut fields, 1, false), None);
        for count in [-1, 1, i32::MAX] {
            assert_eq!(parse(&mut fields, count, true), None);
        }
    }

    #[test]
    fn decode_event_guards_null_data_pointers() {
        for event_id in [
            sys::MPV_EVENT_LOG_MESSAGE,
            sys::MPV_EVENT_START_FILE,
            sys::MPV_EVENT_END_FILE,
            sys::MPV_EVENT_PROPERTY_CHANGE,
            sys::MPV_EVENT_HOOK,
        ] {
            let ev = sys::mpv_event {
                event_id,
                error: 0,
                reply_userdata: 42,
                data: ptr::null_mut(),
            };
            // SAFETY: `ev` is a well-formed stack `mpv_event` with null payload pointer.
            let decoded = unsafe { decode_event(&ev) };
            assert!(
                matches!(decoded, Some(Event::Other(id)) if id == event_id),
                "expected Event::Other({event_id}), got {decoded:?}"
            );
        }

        for id in [0, 42] {
            let reply = sys::mpv_event {
                event_id: sys::MPV_EVENT_SET_PROPERTY_REPLY,
                error: -10,
                reply_userdata: id,
                data: ptr::null_mut(),
            };
            // SAFETY: Property set replies have no payload.
            let event = unsafe { decode_event(&reply) };
            if id == 0 {
                assert!(matches!(
                    event,
                    Some(Event::Other(sys::MPV_EVENT_SET_PROPERTY_REPLY))
                ));
            } else {
                assert!(matches!(
                    event,
                    Some(Event::CommandReply { id: 42, error: -10 })
                ));
            }
        }
        let prop_reply = sys::mpv_event {
            event_id: sys::MPV_EVENT_GET_PROPERTY_REPLY,
            error: -10,
            reply_userdata: 42,
            data: ptr::null_mut(),
        };
        assert!(matches!(
            // SAFETY: `prop_reply` is a well-formed stack `mpv_event` with null data pointer.
            unsafe { decode_event(&prop_reply) },
            Some(Event::GetPropertyReply {
                id: 42,
                error: -10,
                value: Value::None,
                ..
            })
        ));

        let none_ev = sys::mpv_event {
            event_id: sys::MPV_EVENT_NONE,
            error: 0,
            reply_userdata: 0,
            data: ptr::null_mut(),
        };
        // SAFETY: `none_ev` is a well-formed stack `mpv_event` with `MPV_EVENT_NONE`.
        assert!(unsafe { decode_event(&none_ev) }.is_none());
    }

    #[test]
    fn decode_event_decodes_valid_payloads() {
        let mut start = sys::mpv_event_start_file {
            playlist_entry_id: 99,
        };
        let ev = sys::mpv_event {
            event_id: sys::MPV_EVENT_START_FILE,
            error: 0,
            reply_userdata: 0,
            data: (&raw mut start).cast(),
        };
        assert!(matches!(
            // SAFETY: `ev.data` points to the live stack `start` struct matching `MPV_EVENT_START_FILE`.
            unsafe { decode_event(&ev) },
            Some(Event::StartFile(99))
        ));

        let mut end = sys::mpv_event_end_file {
            reason: sys::MPV_END_FILE_REASON_ERROR,
            error: -13,
            playlist_entry_id: 7,
            playlist_insert_id: 0,
            playlist_insert_num_entries: 0,
        };
        let ev = sys::mpv_event {
            event_id: sys::MPV_EVENT_END_FILE,
            error: 0,
            reply_userdata: 0,
            data: (&raw mut end).cast(),
        };
        assert!(matches!(
            // SAFETY: `ev.data` points to the live stack `end` struct matching `MPV_EVENT_END_FILE`.
            unsafe { decode_event(&ev) },
            Some(Event::EndFile {
                reason: EndReason::Error,
                error: -13,
                playlist_entry_id: 7,
            })
        ));

        let prop_name = CString::new("time-pos").unwrap();
        let mut prop = sys::mpv_event_property {
            name: prop_name.as_ptr(),
            format: sys::MPV_FORMAT_DOUBLE,
            data: ptr::null_mut(),
        };
        let ev = sys::mpv_event {
            event_id: sys::MPV_EVENT_PROPERTY_CHANGE,
            error: 0,
            reply_userdata: 1,
            data: (&raw mut prop).cast(),
        };
        assert!(matches!(
            // SAFETY: `ev.data` points to the live stack `prop` struct with valid `CString` name.
            unsafe { decode_event(&ev) },
            Some(Event::PropertyChange {
                id: 1,
                ref name,
                value: Value::None,
            }) if name == "time-pos"
        ));
    }

    #[test]
    fn display_size_requires_both_positive_fields_in_one_node() {
        let mut keys = [c"dw".as_ptr().cast_mut(), c"dh".as_ptr().cast_mut()];
        for (len, w, h, expected) in [
            (1, 1280, 720, None),
            (2, 0, 720, None),
            (2, 1280, -1, None),
            (2, 1280, 720, Some((1280, 720))),
        ] {
            let mut values = [int_node(w), int_node(h)];
            let mut list = sys::mpv_node_list {
                num: len,
                values: values.as_mut_ptr(),
                keys: keys.as_mut_ptr(),
            };
            // SAFETY: both arrays are live with at least len slots and valid keys.
            assert_eq!(
                unsafe { super::display_size(&map_node(&raw mut list)) },
                expected
            );
        }
    }

    #[test]
    fn node_int_guards_null_pointers_and_negative_lengths() {
        // SAFETY: null list pointer exercises the guard.
        assert_eq!(
            unsafe { node_int(&map_node(ptr::null_mut()), b"playlist_entry_id") },
            None
        );

        for bad_num in [-1 as c_int, c_int::MIN, 0, 1] {
            let mut list = sys::mpv_node_list {
                num: bad_num,
                values: ptr::null_mut(),
                keys: ptr::null_mut(),
            };
            // SAFETY: non-positive `num` or null key/value arrays return early.
            assert_eq!(
                unsafe { node_int(&map_node(&raw mut list), b"playlist_entry_id") },
                None
            );
        }

        let key = CString::new("playlist_entry_id").unwrap();
        let mut keys = [ptr::null_mut(), key.as_ptr().cast_mut()];
        let mut values = [int_node(1), int_node(77)];
        let mut list = sys::mpv_node_list {
            num: 2,
            values: values.as_mut_ptr(),
            keys: keys.as_mut_ptr(),
        };
        // SAFETY: `list` points to live 2-element `keys`/`values` arrays with valid NUL-terminated key.
        assert_eq!(
            unsafe { node_int(&map_node(&raw mut list), b"playlist_entry_id") },
            Some(77)
        );

        list.num = 1025;
        // SAFETY: `list.num` exceeds `MAX_MAP_ENTRIES` so `node_int` rejects before indexing.
        assert_eq!(
            unsafe { node_int(&map_node(&raw mut list), b"playlist_entry_id") },
            None
        );
    }

    #[test]
    fn decode_raw_frame_strips_row_padding_forces_bgr0_alpha_and_guards_malformed_nodes() {
        // SAFETY: non-map node is rejected immediately.
        assert!(unsafe { decode_raw_frame(&int_node(0)) }.is_err());

        let mut oversized = sys::mpv_node_list {
            num: 1025,
            values: ptr::null_mut(),
            keys: ptr::null_mut(),
        };
        // SAFETY: `oversized.num` exceeds `MAX_MAP_ENTRIES` so decoding rejects before dereferencing.
        assert!(unsafe { decode_raw_frame(&map_node(&raw mut oversized)) }.is_err());

        // 2x2 bgr0 with 12-byte stride (4 bytes row padding) and zeroed alpha bytes.
        let mut raw_pixels: Vec<u8> = vec![
            10, 20, 30, 0, 40, 50, 60, 0, 99, 99, 99, 99, // row 0 + padding
            70, 80, 90, 0, 100, 110, 120, 0, 88, 88, 88, 88, // row 1 + padding
        ];
        let full_len = raw_pixels.len();
        let mut keys = [
            c"w".as_ptr().cast_mut(),
            c"h".as_ptr().cast_mut(),
            c"stride".as_ptr().cast_mut(),
            c"format".as_ptr().cast_mut(),
            c"data".as_ptr().cast_mut(),
        ];
        let mut decode_case = |size: usize, fmt: &std::ffi::CStr| {
            let mut ba = sys::mpv_byte_array {
                data: raw_pixels.as_mut_ptr().cast(),
                size,
            };
            let mut values = [
                int_node(2),
                int_node(2),
                int_node(12),
                sys::mpv_node {
                    u: sys::mpv_node_u {
                        string: fmt.as_ptr().cast_mut(),
                    },
                    format: sys::MPV_FORMAT_STRING,
                },
                sys::mpv_node {
                    u: sys::mpv_node_u { ba: &raw mut ba },
                    format: sys::MPV_FORMAT_BYTE_ARRAY,
                },
            ];
            let mut list = sys::mpv_node_list {
                num: 5,
                values: values.as_mut_ptr(),
                keys: keys.as_mut_ptr(),
            };
            // SAFETY: `list` references live stack `keys`, `values`, `ba`, and `raw_pixels`.
            unsafe { decode_raw_frame(&map_node(&raw mut list)) }
        };
        let frame = decode_case(full_len, c"bgr0").expect("valid bgr0");
        assert_eq!((frame.width, frame.height, frame.stride), (2, 2, 8));
        assert_eq!(
            frame.bgra,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255
            ]
        );
        // Truncated byte array and unsupported pixel format must both be rejected.
        assert!(decode_case(10, c"bgr0").is_err());
        assert!(decode_case(full_len, c"rgb24").is_err());
    }
}
