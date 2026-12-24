//! In-memory compilation only. Active modules are part of the cache budget.
use super::{
    diagnostics::PluginLifecycleTelemetry,
    imports::{self, State},
    package::WASM_LIMIT,
};
use iris_api::v2::ErrorCode;
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use ring::digest::{SHA256, digest};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use wasmtime::{Config, Engine, ExternType, Linker, Module};

const CACHE_LIMIT: usize = 256 << 20;

pub(crate) struct CompiledModule {
    pub(crate) module: Module,
    cost: usize,
}
struct CacheEntry {
    module: Arc<CompiledModule>,
    last_used: u64,
}
struct Cache {
    modules: BTreeMap<[u8; 32], CacheEntry>,
    in_flight: BTreeSet<[u8; 32]>,
    clock: u64,
    compiling: usize,
    waiting: usize,
}
impl Cache {
    fn next_seq(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }
    fn total_cost(&self) -> usize {
        self.modules.values().map(|e| e.module.cost).sum()
    }
    fn get_hit(&mut self, key: &[u8; 32]) -> Option<Arc<CompiledModule>> {
        let seq = self.next_seq();
        let entry = self.modules.get_mut(key)?;
        entry.last_used = seq;
        Some(entry.module.clone())
    }
    /// Evicts least-recently-used idle modules (`Arc::strong_count == 1`) only
    /// as needed to make room for `needed` bytes within `CACHE_LIMIT`. Active
    /// modules are never evicted from accounting.
    fn evict_idle_for(&mut self, needed: usize) {
        let mut total = self.total_cost();
        while total.saturating_add(needed) > CACHE_LIMIT {
            let Some((&oldest_key, oldest_cost)) = self
                .modules
                .iter()
                .filter(|(_, e)| Arc::strong_count(&e.module) == 1)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, e)| (k, e.module.cost))
            else {
                break;
            };
            self.modules.remove(&oldest_key);
            total = total.saturating_sub(oldest_cost);
        }
    }
}
struct Timer {
    /// `(active_executions, stopping, thread_started)`
    state: Mutex<(usize, bool, bool)>,
    changed: Condvar,
}
struct Inner {
    engine: Engine,
    linker: Linker<State>,
    cache: Mutex<Cache>,
    changed: Condvar,
    timer: Arc<Timer>,
    telemetry: Arc<PluginLifecycleTelemetry>,
}

#[derive(Clone)]
pub(crate) struct RuntimeEngine(Arc<Inner>);
pub(crate) struct ExecutionGuard(RuntimeEngine);

impl RuntimeEngine {
    pub(crate) const TARGET: &'static str = "pulley64";

    pub(crate) fn new() -> Result<Self, ErrorCode> {
        Self::with_telemetry(Arc::new(PluginLifecycleTelemetry::new(false)))
    }

    pub(crate) fn with_telemetry(
        telemetry: Arc<PluginLifecycleTelemetry>,
    ) -> Result<Self, ErrorCode> {
        Self::with_pulley_and_telemetry(true, telemetry)
    }

    #[cfg(test)]
    fn with_pulley(pulley: bool) -> Result<Self, ErrorCode> {
        Self::with_pulley_and_telemetry(pulley, Arc::new(PluginLifecycleTelemetry::new(false)))
    }

    fn with_pulley_and_telemetry(
        pulley: bool,
        telemetry: Arc<PluginLifecycleTelemetry>,
    ) -> Result<Self, ErrorCode> {
        let mut config = Config::new();
        if pulley {
            config
                .target(Self::TARGET)
                .map_err(|_| ErrorCode::Internal)?;
        }
        config
            .epoch_interruption(true)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .wasm_shared_everything_threads(false)
            .wasm_relaxed_simd(false)
            .max_wasm_stack(512 << 10);
        let engine = Engine::new(&config).map_err(|_| ErrorCode::Internal)?;
        let linker = imports::linker(&engine)?;
        let timer = Arc::new(Timer {
            state: Mutex::new((0, false, false)),
            changed: Condvar::new(),
        });
        let inner = Arc::new(Inner {
            engine,
            linker,
            cache: Mutex::new(Cache {
                modules: BTreeMap::new(),
                in_flight: BTreeSet::new(),
                clock: 0,
                compiling: 0,
                waiting: 0,
            }),
            changed: Condvar::new(),
            timer,
            telemetry,
        });
        Ok(Self(inner))
    }

    pub(crate) fn telemetry(&self) -> &Arc<PluginLifecycleTelemetry> {
        &self.0.telemetry
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.0.engine
    }
    pub(crate) fn linker(&self) -> &Linker<State> {
        &self.0.linker
    }
    pub(crate) fn execution(&self) -> Result<ExecutionGuard, ErrorCode> {
        self.execution_with(|job| {
            spawn_thread(ThreadRole::WasmEpochTimer, job)
                .map(|_| ())
                .map_err(|_| ErrorCode::Internal)
        })
    }
    fn execution_with(
        &self,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), ErrorCode>,
    ) -> Result<ExecutionGuard, ErrorCode> {
        let mut state = self.0.timer.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        if !state.2 && !state.1 {
            let thread_timer = self.0.timer.clone();
            let thread_engine = self.0.engine.clone();
            if let Err(err) = spawn(Box::new(move || {
                let mut state = thread_timer.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    while state.0 == 0 && !state.1 {
                        state = thread_timer
                            .changed
                            .wait(state)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                    if state.1 {
                        break;
                    }
                    let (next, timeout) = thread_timer
                        .changed
                        .wait_timeout(state, Duration::from_millis(10))
                        .unwrap_or_else(|e| e.into_inner());
                    state = next;
                    if state.0 > 0 && timeout.timed_out() {
                        thread_engine.increment_epoch();
                    }
                }
            })) {
                state.0 -= 1;
                return Err(err);
            }
            state.2 = true;
        }
        if state.0 == 1 {
            self.0.timer.changed.notify_one();
        }
        Ok(ExecutionGuard(self.clone()))
    }

    /// Run only on a background worker. Compilation cannot be epoch-interrupted;
    /// queued cancellation is observed and the two compiler slots are bounded.
    pub(crate) fn compile(
        &self,
        bytes: &[u8],
        cancel: &CancelToken,
    ) -> Result<Arc<CompiledModule>, ErrorCode> {
        if bytes.len() > WASM_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        if !bytes.starts_with(b"\0asm\x01\0\0\0") {
            return Err(ErrorCode::Unsupported);
        }
        let key: [u8; 32] = digest(&SHA256, bytes)
            .as_ref()
            .try_into()
            .map_err(|_| ErrorCode::Internal)?;
        let mut cache = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if let Some(module) = cache.get_hit(&key) {
            self.0
                .telemetry
                .module_cache_hits
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            return Ok(module);
        }
        if cache.in_flight.contains(&key) || cache.compiling >= 2 {
            if cache.waiting >= 4 {
                return Err(ErrorCode::Backpressure);
            }
            cache.waiting += 1;
            while (cache.in_flight.contains(&key) || cache.compiling >= 2) && !cancel.is_cancelled()
            {
                cache = self
                    .0
                    .changed
                    .wait_timeout(cache, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            cache.waiting -= 1;
            if cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            if let Some(module) = cache.get_hit(&key) {
                self.0
                    .telemetry
                    .module_cache_hits
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                return Ok(module);
            }
        }
        // Evict only oldest idle modules when needed to stay within CACHE_LIMIT.
        cache.evict_idle_for(bytes.len().max(1));
        if cache.total_cost() >= CACHE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        cache.compiling += 1;
        cache.in_flight.insert(key);
        drop(cache);
        self.0
            .telemetry
            .wasm_compiles
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let result = Module::from_binary(self.engine(), bytes)
            .map_err(|_| ErrorCode::InvalidArgument)
            .and_then(validate_module);
        let mut cache = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.compiling -= 1;
        cache.in_flight.remove(&key);
        let finish = (|| {
            let module = result?;
            if cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            if let Some(existing) = cache.get_hit(&key) {
                return Ok(existing);
            }
            let image = module.image_range();
            // Image bytes plus bounded input/type metadata allowance, not an RSS claim.
            let cost = (image.end as usize - image.start as usize).saturating_add(bytes.len());
            cache.evict_idle_for(cost);
            if cost > CACHE_LIMIT.saturating_sub(cache.total_cost()) {
                return Err(ErrorCode::QuotaExceeded);
            }
            let seq = cache.next_seq();
            let module = Arc::new(CompiledModule { module, cost });
            cache.modules.insert(
                key,
                CacheEntry {
                    module: module.clone(),
                    last_used: seq,
                },
            );
            Ok(module)
        })();
        self.0.changed.notify_all();
        finish
    }
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.0
            .0
            .timer
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0 -= 1;
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.timer.state.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.timer.changed.notify_one();
    }
}

fn validate_module(module: Module) -> Result<Module, ErrorCode> {
    let resources = module.resources_required();
    if resources.num_memories != 1
        || resources.num_tables > 1
        || resources.max_initial_table_size.unwrap_or(0) > 16384
    {
        return Err(ErrorCode::Unsupported);
    }
    match module.get_export("memory") {
        Some(ExternType::Memory(m)) if !m.is_64() && !m.is_shared() => {}
        _ => return Err(ErrorCode::Unsupported),
    }
    const IMPORTS: &[&str] = &[
        "host_submit",
        "host_blob_new",
        "host_blob_len",
        "host_blob_read",
        "host_close",
        "host_stream_reply",
        "host_stream_fail",
        "host_crypto",
        "host_random",
        "host_clock",
    ];
    for import in module.imports() {
        if import.module() != "iris_v2"
            || !IMPORTS.contains(&import.name())
            || !matches!(import.ty(), ExternType::Func(_))
        {
            return Err(ErrorCode::Unsupported);
        }
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::RuntimeEngine;
    use crate::{
        instance::{Instance, InstanceConfig},
        ledger::{Ledger, Resource},
    };
    use iris_api::v2::{ErrorCode, Role};
    use iris_base::rt::CancelToken;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    impl RuntimeEngine {
        pub(crate) fn cached_bytes(&self) -> usize {
            self.0
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .total_cost()
        }
    }

    #[test]
    fn cache_retains_idle_modules_across_unrelated_compiles_within_budget() {
        let engine = RuntimeEngine::new().unwrap();
        let cancel = CancelToken::new();
        let wasm_a = wat::parse_str(
            r#"(module
            (memory (export "memory") 1 2)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
        )
        .unwrap();
        let wasm_b = wat::parse_str(
            r#"(module
            (memory (export "memory") 1 3)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 2048)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
        )
        .unwrap();
        let mod_a = engine.compile(&wasm_a, &cancel).unwrap();
        let ptr_a = Arc::as_ptr(&mod_a);
        drop(mod_a);
        let _mod_b = engine.compile(&wasm_b, &cancel).unwrap();
        let mod_a_again = engine.compile(&wasm_a, &cancel).unwrap();
        assert_eq!(Arc::as_ptr(&mod_a_again), ptr_a);
    }

    #[test]
    fn execution_spawn_failure_rolls_back_active_count_and_fails_closed() {
        let engine = RuntimeEngine::new().unwrap();
        let wasm = wat::parse_str(
            r#"(module
            (memory (export "memory") 1 2)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
        )
        .unwrap();
        let module = engine.compile(&wasm, &CancelToken::new()).unwrap();
        let ledger = Ledger::default();

        assert_eq!(
            engine.execution_with(|_| Err(ErrorCode::Internal)).err(),
            Some(ErrorCode::Internal)
        );
        assert_eq!(
            *engine
                .0
                .timer
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            (0, false, false)
        );

        let inst = Instance::new(InstanceConfig {
            engine: engine.clone(),
            module,
            role: Role::Control,
            owner: "epoch-ok".into(),
            grants: BTreeSet::new(),
            ledger: ledger.clone(),
            cancel: CancelToken::new(),
        })
        .unwrap();
        assert!(
            engine
                .0
                .timer
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .2
        );
        drop(inst);
        assert_eq!(ledger.used(None, Resource::WasmBytes), 0);
    }

    #[test]
    #[ignore = "comparative Cranelift vs Pulley64 micro-benchmark for decision record"]
    fn compare_pulley64_vs_cranelift_dispatch_and_plugins() {
        use crate::package::{Package, Provenance};
        use std::time::Instant;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let pins = crate::official::Bootstrap::embedded().unwrap().pins();
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            (
                "iris.guides",
                std::fs::read(root.join("Resources/Plugins/iris.guides.irisplugin")).unwrap(),
                true,
            ),
            (
                "iris.webdav",
                std::fs::read(root.join("Resources/Plugins/iris.webdav.irisplugin")).unwrap(),
                true,
            ),
        ];

        for (mode, pulley) in [("cranelift", false), ("pulley64", true)] {
            let engine = RuntimeEngine::with_pulley(pulley).unwrap();
            let ledger = Ledger::default();
            for (label, zip_bytes, bundled) in &cases {
                let prov = if *bundled {
                    Provenance::Bundled(&pins)
                } else {
                    Provenance::User
                };
                let pkg = Package::from_zip(zip_bytes, prov).unwrap();
                let wasm = pkg.wasm().unwrap();
                let cancel = CancelToken::new();
                let t0 = Instant::now();
                let module = engine.compile(wasm, &cancel).unwrap();
                let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;

                let t1 = Instant::now();
                let mut inst = Instance::new(InstanceConfig {
                    engine: engine.clone(),
                    module,
                    role: Role::Control,
                    owner: format!("bench-{mode}-{label}"),
                    grants: pkg.manifest.permissions.iter().copied().collect(),
                    ledger: ledger.clone(),
                    cancel,
                })
                .unwrap();
                let inst_ms = t1.elapsed().as_secs_f64() * 1000.0;

                let t2 = Instant::now();
                for _ in 0..1_000 {
                    let _ = inst.on_event(br#"{"event":"shutdown"}"#).unwrap();
                }
                let dispatch_1000_ms = t2.elapsed().as_secs_f64() * 1000.0;
                println!(
                    "BENCH mode={mode} plugin={label} wasm_bytes={} compile_ms={compile_ms:.3} instantiate_ms={inst_ms:.3} dispatch_1000_ms={dispatch_1000_ms:.3}",
                    wasm.len()
                );
            }
        }
    }
}
