//! Sandboxed, fuel-metered ES JavaScript and lightweight JSX (`createElement`) runtime
//! shared by `iris-plugin-host` and `iris-cli`.
//!
//! Security & isolation invariants:
//! - `#![forbid(unsafe_code)]`, zero filesystem/network/process/thread/OS calls.
//! - `CompiledModule::compile` performs static syntax and security validation ONLY
//!   with zero code execution (`runtime_executed = false`).
//! - Ambient globals (`Deno`, `process`, `require`, `globalThis`, `window`, `self`,
//!   `fetch`, `WebSocket`, `Worker`, `eval`, `Function`, `Proxy`, `Reflect`,
//!   `SharedArrayBuffer`, `Atomics`, `WebAssembly`), module imports (`import`,
//!   `import()`, `import.meta`, `export ... from`), and prototype escapes (`__proto__`,
//!   `prototype`, `constructor`) are rejected both statically and dynamically.
//! - Hard budgets (`Limits`) and `HostBridge::check_cancelled()` are enforced continuously
//!   and cannot be caught or suppressed by script `try/catch/finally` blocks.
#![forbid(unsafe_code)]

mod ast;
mod error;
mod eval;
mod heap;
mod lexer;
mod limits;
mod parser;
mod regex;
mod types;
mod validate;
mod value;

pub use crate::{
    error::{CallbackId, HostError, ScriptError, SourceSpan},
    limits::Limits,
    types::{
        ControlAction, ControlDescriptor, EntryExport, HostBridge, PanelOutput, StaticHostUsage,
        ViewerBlock, ViewerOutput,
    },
};

use crate::{ast::Program, eval::Vm};
use std::sync::Arc;

/// Statically parsed and sandbox-validated script module.
///
/// Compilation NEVER executes any script code.
#[derive(Clone, Debug)]
pub struct CompiledModule {
    program: Arc<Program>,
    entry_exports: Vec<EntryExport>,
    export_names: Vec<String>,
    host_usage: StaticHostUsage,
}

impl CompiledModule {
    /// Parse and statically validate ES JavaScript source under `limits` without executing it.
    pub fn compile(source: &str, limits: &Limits) -> Result<Self, ScriptError> {
        if source.len() > limits.max_source_bytes {
            return Err(ScriptError::SourceTooLarge {
                size: source.len(),
                limit: limits.max_source_bytes,
            });
        }
        let program = parser::parse_program(source)?;
        let summary = validate::validate_program(&program)?;
        Ok(Self {
            program: Arc::new(program),
            entry_exports: summary.entry_exports,
            export_names: summary.export_names,
            host_usage: summary.host_usage,
        })
    }

    /// Static AST summary of host commands and bridge methods referenced in the module.
    pub fn static_host_usage(&self) -> StaticHostUsage {
        self.host_usage
    }

    /// Recognized entry exports declared by this module.
    pub fn entry_exports(&self) -> &[EntryExport] {
        &self.entry_exports
    }

    /// Whether this module declares the given entry export.
    pub fn has_entry(&self, entry: EntryExport) -> bool {
        self.entry_exports.contains(&entry)
    }

    /// All statically declared export names (including `"default"` when present).
    pub fn export_names(&self) -> &[String] {
        &self.export_names
    }

    /// Leading `// @iris {...}` JSON header payload if present on line 1.
    pub fn iris_header(&self) -> Option<&str> {
        self.program.iris_header.as_deref()
    }
}

/// Live isolated execution instance of a [`CompiledModule`].
///
/// Each instance owns an independent heap arena and callback table. Calling [`Self::close`]
/// permanently drops all callbacks and state so any late invocation returns [`ScriptError::Closed`]
/// with zero side effects.
pub struct ScriptInstance {
    vm: Vm,
}

impl ScriptInstance {
    /// Evaluate top-level module bindings and exports under `limits` and `host`.
    pub fn new(
        module: &CompiledModule,
        limits: Limits,
        host: &mut dyn HostBridge,
    ) -> Result<Self, ScriptError> {
        let vm = Vm::instantiate(&module.program, limits, host)?;
        Ok(Self { vm })
    }

    /// Whether [`Self::close`] has permanently shut down this instance.
    pub fn is_closed(&self) -> bool {
        self.vm.is_closed()
    }

    /// Whether the live instance exposes the given entry export.
    pub fn has_entry(&self, entry: EntryExport) -> bool {
        self.vm.has_export(entry.as_str())
    }

    /// Invoke exported `activate(context)`.
    pub fn activate(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.vm.invoke_activate(host)
    }

    /// Invoke exported `run(iris)`.
    pub fn run(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.vm.invoke_run(host)
    }

    /// Invoke exported `panel(ui, context)` and return validated semantic controls.
    ///
    /// Replaces any callbacks registered by an earlier render of this instance.
    pub fn render_panel(
        &mut self,
        host: &mut dyn HostBridge,
    ) -> Result<Vec<ControlDescriptor>, ScriptError> {
        Ok(self.render_panel_output(host)?.controls)
    }

    /// Invoke exported `panel(ui, context)` and return full [`PanelOutput`]
    /// including optional title, layout slots, and validated controls.
    ///
    /// Replaces any callbacks registered by an earlier render of this instance.
    pub fn render_panel_output(
        &mut self,
        host: &mut dyn HostBridge,
    ) -> Result<PanelOutput, ScriptError> {
        self.vm.invoke_panel(host)
    }

    /// Invoke a live callback registered during [`Self::render_panel`],
    /// [`Self::render_panel_output`], or [`Self::open_viewer`].
    ///
    /// Returns [`ScriptError::Closed`] after [`Self::close`] with zero host calls or side effects.
    pub fn invoke_callback(
        &mut self,
        id: CallbackId,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.vm.invoke_callback(id, host)
    }

    /// Invoke exported `open(view)` and return structured [`ViewerOutput`].
    pub fn open_viewer(&mut self, host: &mut dyn HostBridge) -> Result<ViewerOutput, ScriptError> {
        self.vm.invoke_viewer(host)
    }

    /// Evaluate a source's `browse(request)` proposal without injecting any
    /// host methods. The host validates the returned data before use.
    pub fn browse(
        &mut self,
        request: &serde_json::Value,
        host: &mut dyn HostBridge,
    ) -> Result<serde_json::Value, ScriptError> {
        self.vm.invoke_browse(request, host)
    }

    /// Permanently close this instance, clearing all registered callbacks and VM heap state.
    pub fn close(&mut self) {
        self.vm.close();
    }
}

#[cfg(test)]
mod send_sync_checks {
    use super::*;

    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    #[test]
    fn public_types_are_send_safe_for_worker_lanes() {
        assert_send::<CompiledModule>();
        assert_sync::<CompiledModule>();
        assert_send::<ScriptInstance>();
        assert_send::<Limits>();
        assert_sync::<Limits>();
        assert_send::<ScriptError>();
        assert_sync::<ScriptError>();
        assert_send::<HostError>();
        assert_sync::<HostError>();
        assert_send::<ControlDescriptor>();
        assert_sync::<ControlDescriptor>();
        assert_send::<PanelOutput>();
        assert_sync::<PanelOutput>();
        assert_send::<ViewerOutput>();
        assert_sync::<ViewerOutput>();
        assert_send::<StaticHostUsage>();
        assert_sync::<StaticHostUsage>();
    }
}
