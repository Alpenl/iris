//! The client owns all nodes until the next event. Never copy a chapter
//! title, a cache path or an arbitrary subtree into a UI update.
use super::{field_node, sys};
use std::{ops::Range, time::Duration};

/// # Safety
/// `node` must be a live libmpv node for the lifetime of the returned slice.
unsafe fn array(node: &sys::mpv_node, limit: usize) -> Option<&[sys::mpv_node]> {
    if node.format != sys::MPV_FORMAT_NODE_ARRAY {
        return None;
    }
    // SAFETY: the node format selects a list.
    let list = unsafe { node.u.list.as_ref()? };
    let count = usize::try_from(list.num).ok()?;
    if count == 0 {
        return Some(&[]);
    }
    if count > limit || list.values.is_null() {
        return None;
    }
    // SAFETY: libmpv owns count values for the lifetime of this event.
    Some(unsafe { std::slice::from_raw_parts(list.values, count) })
}

/// # Safety
/// `node` must be a live libmpv node.
unsafe fn seconds(node: &sys::mpv_node, key: &[u8]) -> Option<Duration> {
    // SAFETY: the field is read before returning to the event loop.
    let value = unsafe { field_node(node, key)? };
    if value.format != sys::MPV_FORMAT_DOUBLE {
        return None;
    }
    // SAFETY: checked the tag above.
    Duration::try_from_secs_f64(unsafe { value.u.double_ }).ok()
}

/// # Safety
/// `node` must be a live libmpv node.
pub(super) unsafe fn chapters(node: &sys::mpv_node) -> Option<Vec<Duration>> {
    // SAFETY: the array and its entries belong to the same live event.
    let entries = unsafe { array(node, 4096)? };
    let mut times = Vec::with_capacity(entries.len());
    for chapter in entries {
        // SAFETY: only the timestamp is copied before releasing the event.
        let time = unsafe { seconds(chapter, b"time")? };
        // Never renumber the remaining chapters around an invalid entry.
        if times.last().is_some_and(|prev| *prev > time) {
            return None;
        }
        times.push(time);
    }
    Some(times)
}

/// # Safety
/// `node` must be a live libmpv node.
pub(super) unsafe fn ranges(node: &sys::mpv_node) -> Option<Vec<Range<Duration>>> {
    // SAFETY: the nested array is borrowed for this call only.
    let ranges = unsafe { array(field_node(node, b"seekable-ranges")?, 256)? };
    let mut result = Vec::with_capacity(ranges.len());
    for entry in ranges {
        // SAFETY: both values belong to the same live event.
        let range = unsafe { seconds(entry, b"start")?..seconds(entry, b"end")? };
        if range.start >= range.end {
            return None;
        }
        result.push(range);
    }
    Some(result)
}

#[cfg(test)]
mod tests;
