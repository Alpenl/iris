//! Only the published iris_v2 import signatures are linkable. No WASI,
//! host filesystem, transport, clock, randomness or raw services. Only a viewer callback
//! can access a short-lived read-only Blob.
use super::{Mode, guest::State, memory};
use iris_api::v2::{CHUNK_LIMIT, ErrorCode, MESSAGE_LIMIT, task::Task};
use iris_base::bounded_json;
use wasmtime::{Caller, Engine, Linker};

pub(super) fn linker(engine: &Engine) -> Result<Linker<State>, ErrorCode> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap("iris_v2", "host_submit", submit)
        .map_err(|_| ErrorCode::Internal)?;
    // An SDK binary may reference an unavailable import in another command.
    // Refuse any attempt, including from initialization and cleanup.
    macro_rules! deny {
        ($name:literal, ($($param:ty),*) -> $ret:ty) => {
            linker.func_wrap("iris_v2", $name,
                |mut caller: Caller<'_, State>, $(_: $param),*| -> wasmtime::Result<$ret> {
                    Err(caller.data_mut().reject(ErrorCode::Denied))
                }).map_err(|_| ErrorCode::Internal)?;
        };
    }
    deny!("host_blob_new", (i32, i32) -> i64);
    linker
        .func_wrap("iris_v2", "host_blob_len", blob_len)
        .map_err(|_| ErrorCode::Internal)?;
    linker
        .func_wrap("iris_v2", "host_blob_read", blob_read)
        .map_err(|_| ErrorCode::Internal)?;
    linker
        .func_wrap("iris_v2", "host_close", close)
        .map_err(|_| ErrorCode::Internal)?;
    deny!("host_stream_reply", (i64, i64, i32) -> i64);
    deny!("host_stream_fail", (i64, i32) -> i32);
    deny!("host_crypto", (i32, i32, i32, i32, i32, i32) -> i64);
    deny!("host_random", (i32, i32) -> i32);
    deny!("host_clock", (i32) -> i64);
    Ok(linker)
}

fn guest_memory(caller: &mut Caller<'_, State>) -> Option<wasmtime::Memory> {
    caller.get_export("memory").and_then(|e| e.into_memory())
}

/// A preview can report that its private settings were unavailable. Preserve
/// the SDK's negative result for that case only. Nothing is read or written.
fn submit(mut caller: Caller<'_, State>, ptr: i32, len: i32) -> wasmtime::Result<i64> {
    let state = caller.data_mut();
    if let Err(error) = state.gate.check() {
        return Err(state.reject(error));
    }
    if state.event.is_none() || state.mode != Mode::PreviewNotifications {
        return Err(state.reject(ErrorCode::Denied));
    }
    let Some(remaining) = state.remaining.checked_sub(len as u32 as usize) else {
        return Err(state.reject(ErrorCode::QuotaExceeded));
    };
    state.remaining = remaining;
    let Some(memory) = guest_memory(&mut caller) else {
        return Err(caller.data_mut().reject(ErrorCode::InvalidArgument));
    };
    let Some(range) = memory::region(ptr as u32, len as u32, memory.data_size(&caller)) else {
        return Err(caller.data_mut().reject(ErrorCode::RangeInvalid));
    };
    match bounded_json::decode_exact::<Task>(&memory.data(&caller)[range], MESSAGE_LIMIT) {
        Ok(Task::StateRead { .. } | Task::StateWrite { .. }) => Ok(ErrorCode::Denied as i64),
        Ok(_) => Err(caller.data_mut().reject(ErrorCode::Denied)),
        Err(_) => Err(caller.data_mut().reject(ErrorCode::InvalidArgument)),
    }
}

/// Ordinary commands have no blob operations. During a viewer callback the
/// caller may touch only its current handle. Rejected calls invalidate the
/// event even if a guest tries to ignore the returned negative status.
fn with_blob<T: From<i32>>(
    mut caller: Caller<'_, State>,
    id: i64,
    close: bool,
    operation: impl FnOnce(&mut Caller<'_, State>, &mut super::viewer::Blob) -> Result<T, ErrorCode>,
) -> wasmtime::Result<T> {
    let state = caller.data_mut();
    if state.mode != Mode::Viewer || state.event.is_none() {
        return Err(state.reject(ErrorCode::Denied));
    }
    if let Err(error) = state.gate.check() {
        return Ok(state.blob_failure(error).into());
    }
    let Some(mut block) = state.blob.take().filter(|block| block.owns(id)) else {
        return Ok(state.blob_failure(ErrorCode::StaleHandle).into());
    };
    match operation(&mut caller, &mut block) {
        Ok(value) => {
            if !close {
                caller.data_mut().blob = Some(block);
            }
            Ok(value)
        }
        Err(error) => Ok(caller.data_mut().blob_failure(error).into()),
    }
}

fn blob_len(caller: Caller<'_, State>, id: i64) -> wasmtime::Result<i64> {
    with_blob(caller, id, false, |_, block| Ok(block.bytes.len() as i64))
}

fn close(caller: Caller<'_, State>, id: i64) -> wasmtime::Result<i32> {
    with_blob(caller, id, true, |_, _| Ok(0))
}

fn blob_read(
    caller: Caller<'_, State>,
    id: i64,
    offset: i64,
    dst: i32,
    cap: i32,
) -> wasmtime::Result<i64> {
    with_blob(caller, id, false, |caller, block| {
        let start = usize::try_from(offset).map_err(|_| ErrorCode::RangeInvalid)?;
        if !(1..=CHUNK_LIMIT).contains(&(cap as usize)) || start > block.bytes.len() {
            return Err(ErrorCode::RangeInvalid);
        }
        let mem = guest_memory(caller).ok_or(ErrorCode::InvalidArgument)?;
        let range = memory::region(dst as u32, cap as u32, mem.data_size(&*caller))
            .ok_or(ErrorCode::RangeInvalid)?;
        if caller
            .data()
            .event
            .as_ref()
            .is_none_or(|event| !memory::disjoint(event, &range))
        {
            return Err(ErrorCode::RangeInvalid);
        }
        let count = (cap as usize).min(block.bytes.len() - start);
        block.remaining = block
            .remaining
            .checked_sub(count)
            .ok_or(ErrorCode::QuotaExceeded)?;
        mem.write(caller, range.start, &block.bytes[start..start + count])
            .map_err(|_| ErrorCode::RangeInvalid)?;
        Ok(count as i64)
    })
}
