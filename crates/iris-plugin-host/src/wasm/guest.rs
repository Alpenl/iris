//! The v2 guest boundary. Instantiation, start functions, allocation,
//! dispatch and both deallocations share one budget.
use super::{Mode, Ticker, memory};
use crate::session::Call;
use iris_api::v2::{ABI_VERSION, ErrorCode, MESSAGE_LIMIT, unpack};
use iris_base::rt::{CancelToken, Deadline};
use std::time::Duration;
use wasmtime::{
    Engine, ExternType, InstancePre, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, Trap, TypedFunc, UpdateDeadline,
};

const MEMORY_LIMIT: usize = 128 << 20;
const TABLE_LIMIT: usize = 16_384;
const IMAGE_LIMIT: usize = 256 << 20;
const FUEL: u64 = 25_000_000;

pub(super) struct Gate {
    pub worker: CancelToken,
    pub operation: CancelToken,
    pub stop: CancelToken,
    pub deadline: Deadline,
}

impl Gate {
    pub fn new(call: &Call, timer: &Ticker) -> Self {
        Self {
            worker: call.worker().clone(),
            operation: call.cancel_token().clone(),
            stop: timer.stop.clone(),
            deadline: call.deadline().min(Deadline::after(Duration::from_secs(2))),
        }
    }

    pub fn check(&self) -> Result<(), ErrorCode> {
        if self.worker.is_cancelled() || self.operation.is_cancelled() || self.stop.is_cancelled() {
            Err(ErrorCode::Cancelled)
        } else if self.deadline.is_expired() {
            Err(ErrorCode::Timeout)
        } else {
            Ok(())
        }
    }
}

pub(super) struct State {
    pub gate: Gate,
    pub mode: Mode,
    pub event: Option<std::ops::Range<usize>>,
    pub blob: Option<super::viewer::Blob>,
    pub remaining: usize,
    limits: StoreLimits,
    cause: Option<ErrorCode>,
}

impl State {
    pub(super) fn blob_failure(&mut self, cause: ErrorCode) -> i32 {
        self.blob = None;
        self.cause.get_or_insert(cause);
        cause as i32
    }

    pub fn reject(&mut self, cause: ErrorCode) -> wasmtime::Error {
        self.cause.get_or_insert(cause);
        wasmtime::Error::msg("guest import rejected")
    }
}

fn trap(store: &Store<State>, error: wasmtime::Error) -> ErrorCode {
    let state = store.data();
    if let Some(reason) = state.gate.check().err().or(state.cause) {
        return reason;
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel | Trap::StackOverflow) => ErrorCode::QuotaExceeded,
        Some(Trap::MemoryOutOfBounds | Trap::TableOutOfBounds) => ErrorCode::RangeInvalid,
        _ => ErrorCode::InvalidArgument,
    }
}

#[cfg(test)]
pub(super) fn compile(engine: &Engine, bytes: &[u8]) -> Result<InstancePre<State>, ErrorCode> {
    let linker = super::imports::linker(engine)?;
    compile_with_linker(&linker, engine, bytes)
}

pub(super) fn compile_with_linker(
    linker: &Linker<State>,
    engine: &Engine,
    bytes: &[u8],
) -> Result<InstancePre<State>, ErrorCode> {
    if bytes.len() > iris_api::WASM_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    if !bytes.starts_with(b"\0asm\x01\0\0\0") {
        return Err(ErrorCode::Unsupported);
    }
    let module = Module::from_binary(engine, bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    let image = module.image_range();
    let usage = module.resources_required();
    if (image.end as usize).saturating_sub(image.start as usize) > IMAGE_LIMIT
        || usage.max_initial_table_size.unwrap_or(0) > TABLE_LIMIT as u64
    {
        return Err(ErrorCode::QuotaExceeded);
    }
    if usage.num_memories != 1
        || usage.num_tables > 1
        || module
            .imports()
            .any(|i| i.module() != "iris_v2" || !matches!(i.ty(), ExternType::Func(_)))
    {
        return Err(ErrorCode::Unsupported);
    }
    let Some(ExternType::Memory(ty)) = module.get_export("memory") else {
        return Err(ErrorCode::Unsupported);
    };
    if ty.is_64() || ty.is_shared() {
        return Err(ErrorCode::Unsupported);
    }
    if ty.minimum().saturating_mul(ty.page_size()) > MEMORY_LIMIT as u64 {
        return Err(ErrorCode::QuotaExceeded);
    }
    linker
        .instantiate_pre(&module)
        .map_err(|_| ErrorCode::Unsupported)
}

pub(super) struct Guest {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    dealloc: TypedFunc<(i32, i32), ()>,
    event: TypedFunc<(i32, i32), i64>,
}

impl Guest {
    #[cfg(test)]
    pub(super) fn limit_test_fuel(&mut self, fuel: u64) {
        self.store.set_fuel(fuel).unwrap();
    }

    pub fn open(
        engine: &Engine,
        code: &InstancePre<State>,
        gate: Gate,
        mode: Mode,
    ) -> Result<Self, ErrorCode> {
        gate.check()?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(MEMORY_LIMIT)
            .table_elements(TABLE_LIMIT)
            .instances(1)
            .tables(1)
            .memories(1)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(
            engine,
            State {
                gate,
                mode,
                event: None,
                blob: None,
                remaining: MESSAGE_LIMIT,
                limits,
                cause: None,
            },
        );
        store.limiter(|state| &mut state.limits);
        store.epoch_deadline_callback(|ctx| {
            ctx.data()
                .gate
                .check()
                .map_err(|_| wasmtime::Error::msg("execution interrupted"))?;
            Ok(UpdateDeadline::Continue(1))
        });
        store.set_epoch_deadline(1);
        store.set_fuel(FUEL).map_err(|_| ErrorCode::Internal)?;
        let instance = code
            .instantiate(&mut store)
            .map_err(|err| trap(&store, err))?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or(ErrorCode::Unsupported)?;
        let abi = instance
            .get_typed_func::<(), i32>(&mut store, "iris_abi_version")
            .map_err(|_| ErrorCode::Unsupported)?;
        let alloc = instance
            .get_typed_func(&mut store, "iris_alloc")
            .map_err(|_| ErrorCode::Unsupported)?;
        let dealloc = instance
            .get_typed_func(&mut store, "iris_dealloc")
            .map_err(|_| ErrorCode::Unsupported)?;
        let event = instance
            .get_typed_func(&mut store, "iris_on_event")
            .map_err(|_| ErrorCode::Unsupported)?;
        if abi.call(&mut store, ()).map_err(|err| trap(&store, err))? != ABI_VERSION as i32 {
            return Err(ErrorCode::Unsupported);
        }
        store.data().gate.check()?;
        Ok(Self {
            store,
            memory,
            alloc,
            dealloc,
            event,
        })
    }

    /// Only a successful control invocation can retain this instance.
    pub fn rearm(&mut self, gate: Gate) -> Result<(), ErrorCode> {
        gate.check()?;
        let data = self.store.data_mut();
        data.gate = gate;
        data.remaining = MESSAGE_LIMIT;
        data.cause = None;
        data.blob = None;
        data.event = None;
        self.store.set_epoch_deadline(1);
        self.store.set_fuel(FUEL).map_err(|_| ErrorCode::Internal)
    }

    pub(super) fn check_viewer(&self) -> Result<(), ErrorCode> {
        if self.store.data().mode != Mode::Viewer {
            return Err(ErrorCode::Denied);
        }
        self.store.data().gate.check()
    }

    pub(super) fn invoke_viewer(
        &mut self,
        bytes: &[u8],
        blob: super::viewer::Blob,
    ) -> Result<Vec<u8>, ErrorCode> {
        self.check_viewer()?;
        self.store.data_mut().blob = Some(blob);
        let result = self.invoke(bytes);
        self.store.data_mut().blob = None;
        result
    }

    pub fn invoke(&mut self, bytes: &[u8]) -> Result<Vec<u8>, ErrorCode> {
        if bytes.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        if bytes.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.store.data().gate.check()?;
        let len = bytes.len() as i32;
        let ptr = self
            .alloc
            .call(&mut self.store, len)
            .map_err(|e| trap(&self.store, e))?;
        if ptr == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        let input = memory::region(ptr as u32, len as u32, self.memory.data_size(&self.store))
            .ok_or(ErrorCode::RangeInvalid)?;
        self.memory
            .write(&mut self.store, input.start, bytes)
            .map_err(|_| ErrorCode::RangeInvalid)?;
        self.store.data().gate.check()?;
        self.store.data_mut().event = Some(input.clone());
        let result = self.event.call(&mut self.store, (ptr, len));
        self.store.data_mut().event = None;
        self.store.data_mut().blob = None;
        let packed = result.map_err(|e| trap(&self.store, e))? as u64;
        if let Some(error) = self.store.data().cause {
            return Err(error);
        }
        self.store.data().gate.check()?;
        let output = if packed == 0 {
            br#"{"ok":[]}"#.to_vec()
        } else {
            let (out, count) = unpack(packed);
            if count as usize > MESSAGE_LIMIT {
                return Err(ErrorCode::QuotaExceeded);
            }
            if out == 0 || count == 0 {
                return Err(ErrorCode::InvalidArgument);
            }
            let range = memory::region(out, count, self.memory.data_size(&self.store))
                .ok_or(ErrorCode::RangeInvalid)?;
            if !memory::disjoint(&input, &range) {
                return Err(ErrorCode::InvalidArgument);
            }
            let copy = self.memory.data(&self.store)[range].to_vec();
            self.dealloc
                .call(&mut self.store, (out as i32, count as i32))
                .map_err(|e| trap(&self.store, e))?;
            copy
        };
        self.dealloc
            .call(&mut self.store, (ptr, len))
            .map_err(|e| trap(&self.store, e))?;
        self.store.data().gate.check()?;
        Ok(output)
    }
}
