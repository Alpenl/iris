use super::{chapters, ranges, sys::*};
use std::{ptr, time::Duration};

fn number(value: f64) -> mpv_node {
    mpv_node {
        u: mpv_node_u { double_: value },
        format: MPV_FORMAT_DOUBLE,
    }
}

fn list(values: &mut mpv_node_list, format: mpv_format) -> mpv_node {
    mpv_node {
        u: mpv_node_u { list: values },
        format,
    }
}

#[test]
fn chapter_times_are_owned_and_invalid_lists_are_not_truncated() {
    let mut keys = [c"time".as_ptr().cast_mut()];
    let mut values = [number(2.125)];
    let mut chapter = mpv_node_list {
        num: 1,
        keys: keys.as_mut_ptr(),
        values: values.as_mut_ptr(),
    };
    let mut entries = [list(&mut chapter, MPV_FORMAT_NODE_MAP)];
    let mut array = mpv_node_list {
        num: 1,
        keys: ptr::null_mut(),
        values: entries.as_mut_ptr(),
    };
    let read = |array: &mut mpv_node_list| {
        // SAFETY: the stack map and all values live through this call.
        unsafe { chapters(&list(array, MPV_FORMAT_NODE_ARRAY)) }
    };
    let parsed = read(&mut array);
    for bad in [f64::NAN, f64::INFINITY, -0.1] {
        values[0] = number(bad);
        assert!(read(&mut array).is_none());
    }
    assert_eq!(parsed, Some(vec![Duration::from_millis(2125)]));
    for bad in [-1, 1, 4097] {
        array.num = bad;
        array.values = ptr::null_mut();
        assert!(read(&mut array).is_none());
    }
    array.num = 0;
    assert_eq!(read(&mut array), Some(vec![]));
}

#[test]
fn only_valid_seekable_cache_intervals_are_copied() {
    let mut keys = [c"start".as_ptr().cast_mut(), c"end".as_ptr().cast_mut()];
    let mut values = [number(3.), number(9.)];
    let mut range = mpv_node_list {
        num: 2,
        keys: keys.as_mut_ptr(),
        values: values.as_mut_ptr(),
    };
    let mut entries = [list(&mut range, MPV_FORMAT_NODE_MAP)];
    let mut array = mpv_node_list {
        num: 1,
        keys: ptr::null_mut(),
        values: entries.as_mut_ptr(),
    };
    let mut keys = [c"seekable-ranges".as_ptr().cast_mut()];
    let mut fields = [list(&mut array, MPV_FORMAT_NODE_ARRAY)];
    let mut root = mpv_node_list {
        num: 1,
        keys: keys.as_mut_ptr(),
        values: fields.as_mut_ptr(),
    };
    let mut read = |values: &mut [mpv_node; 2]| {
        range.values = values.as_mut_ptr();
        // SAFETY: the nested lists refer to live, correctly sized arrays.
        unsafe { ranges(&list(&mut root, MPV_FORMAT_NODE_MAP)) }
    };
    assert_eq!(
        read(&mut values),
        Some(vec![Duration::from_secs(3)..Duration::from_secs(9)])
    );
    values[1] = number(2.);
    assert!(read(&mut values).is_none());
    values[1] = number(f64::NAN);
    assert!(read(&mut values).is_none());
}
