//! Standalone ABI v2 test guest, like the SDK's freestanding contract.c.
//! No imports, snapshots or persistence are needed.

use std::cell::RefCell;

const BUTTONS: u8 = 10;

fn reply(event: &str) -> String {
    // The host sends compact JSON. With only UI permissions, action events
    // have no snapshot, including inside the per-window envelope.
    let picked = if event.contains(r#""event":"window_opened""#) {
        None
    } else if event.contains(r#""event":"action""#)
        && let Some(n) = (1..=BUTTONS + 1).find(|n| event.contains(&format!(r#""id":"pick-{n}""#)))
    {
        Some(n)
    } else {
        return r#"{"ok":[]}"#.into();
    };
    let buttons = (1..=BUTTONS)
        .map(|n| {
            let id = match (n, picked) {
                (1, Some(selected)) => format!("picked-{selected}"),
                _ => format!("button-{n}"),
            };
            // Two distinct controls may present and invoke exactly the same command.
            let action = if n == 7 { 6 } else { n };
            format!(r#"{{"id":"{id}","label":"T{action:02}","action_id":"pick-{action}"}}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    let status_action = BUTTONS + 1;
    format!(
        r#"{{"ok":[{{"command":"set_toolbar","buttons":[{buttons}]}},{{"command":"set_statuses","badges":[{{"id":"status","text":"S","action_id":"pick-{status_action}"}}]}}]}}"#
    )
}

// Each call has two live buffers at most (request and reply). Keep them owned
// by the single-threaded guest until the host returns their exact pointer/length.
thread_local! {
    static BUFFERS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

fn keep(mut bytes: Vec<u8>) -> u32 {
    let ptr = bytes.as_mut_ptr() as u32;
    BUFFERS.with_borrow_mut(|buffers| buffers.push(bytes));
    ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn iris_abi_version() -> i32 {
    2
}

#[unsafe(no_mangle)]
pub extern "C" fn iris_alloc(len: u32) -> u32 {
    if len == 0 {
        0
    } else {
        keep(vec![0; len as usize])
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iris_dealloc(ptr: u32, len: u32) {
    BUFFERS.with_borrow_mut(|buffers| {
        buffers.retain(|b| b.as_ptr() as u32 != ptr || b.len() != len as usize);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn iris_on_event(ptr: u32, len: u32) -> u64 {
    let Some(response) = BUFFERS.with_borrow(|buffers| {
        let input = buffers
            .iter()
            .find(|b| b.as_ptr() as u32 == ptr && b.len() == len as usize)?;
        Some(reply(std::str::from_utf8(input).ok()?))
    }) else {
        return 0;
    };
    let len = response.len() as u64;
    (u64::from(keep(response.into_bytes())) << 32) | len
}
