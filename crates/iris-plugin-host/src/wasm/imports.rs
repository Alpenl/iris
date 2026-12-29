//! Only the published iris_v2 import signatures are linkable. No WASI,
//! host filesystem, transport, clock, randomness, handles or raw services.
use super::{Mode, guest::State, memory};
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT, task::Task};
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
    deny!("host_blob_len", (i64) -> i64);
    deny!("host_blob_read", (i64, i64, i32, i32) -> i64);
    deny!("host_close", (i64) -> i32);
    deny!("host_stream_reply", (i64, i64, i32) -> i64);
    deny!("host_stream_fail", (i64, i32) -> i32);
    deny!("host_crypto", (i32, i32, i32, i32, i32, i32) -> i64);
    deny!("host_random", (i32, i32) -> i32);
    deny!("host_clock", (i32) -> i64);
    Ok(linker)
}

/// A preview can report that its private settings were unavailable. Preserve
/// the SDK's negative result for that case only. Nothing is read or written.
fn submit(mut caller: Caller<'_, State>, ptr: i32, len: i32) -> wasmtime::Result<i64> {
    let state = caller.data_mut();
    if let Err(error) = state.gate.check() {
        return Err(state.reject(error));
    }
    if !state.in_event || state.mode != Mode::PreviewNotifications {
        return Err(state.reject(ErrorCode::Denied));
    }
    let Some(remaining) = state.remaining.checked_sub(len as u32 as usize) else {
        return Err(state.reject(ErrorCode::QuotaExceeded));
    };
    state.remaining = remaining;
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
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
