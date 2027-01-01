//! Offline starter creation, validation, local builds/packaging, explicit formatting,
//! and real sandboxed script `dev`/`test` execution backed by `iris-script`.
#![forbid(unsafe_code)]

mod archive;
mod author;
mod deno;
mod input;
mod json;
mod package;
mod preview;
mod reference;
mod samples;
mod sandbox;
mod screen;
mod session;
mod starter;
mod verify;
mod viewer;
mod wasm;

use input::{InputError, Mode};
use iris_api::PLUGIN_API_VERSION;
use serde::Serialize;
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write, process::ExitCode};

const MANIFEST: &str = "plugin.json";
const SCRIPT: &str = "script.js";
const USAGE: &str = "iris-cli create [--template ts|tsx|jsx|js|counter|viewer|config] [--] TARGET\niris-cli <check|lint> [--deno ABSOLUTE_PATH] [--] INPUT\niris-cli fmt [--check|--write] --deno ABSOLUTE_PATH [--] INPUT\niris-cli check --sdk-reference DIRECTORY\niris-cli build --out NEW_DIRECTORY [--deno ABSOLUTE_PATH] [--] INPUT\niris-cli pack --out NEW_DIRECTORY [--deno ABSOLUTE_PATH] [--wasm FILE --wasm-sha256 HEX] [--] INPUT\niris-cli check [--sha256 HEX] [--] FILE.irisplugin\niris-cli check --against OLD.irisplugin --against-sha256 HEX --sha256 HEX [--] NEW.irisplugin\niris-cli test [--sample-file FILE] [--deno ABSOLUTE_PATH] [--sha256 HEX] [--] SCRIPT_OR_ARCHIVE\niris-cli test --expect-position SECONDS [--sha256 HEX] [--sdk-reference DIRECTORY] [--] CONFIG_INPUT\niris-cli preview [--plain] [--sample-file FILE] --sha256 HEX [--sdk-reference DIRECTORY] [--invoke TARGET]... [--grant CAP | --no-grants] [--] FILE.irisplugin\niris-cli dev [--plain] [--sample-file FILE] [--watch SECONDS [--stop-file PATH]] [--deno ABSOLUTE_PATH] [--sdk-reference DIRECTORY] [--invoke TARGET]... [--grant CAP | --no-grants] [--] INPUT";
const HELP: &str = "create makes a new project (default ts), a counter script package (or single counter.js), a config directory, or a single .js file (js or viewer). For a script viewer use dev, preview or test --sample-file FILE to select an offline text sample up to 4 MiB. Wasm viewers use cargo test with the SDK mock host. check and lint are strictly read-only with runtime_executed=false. config, js, viewer, counter, and packed .irisplugin archives need zero external tools. TS, JSX and TSX authoring and all formatting require explicit --deno with a pinned local executable. fmt checks by default; only fmt --write replaces a validated source. build emits an unpacked V2 package directory and SHA256SUMS. pack writes a reproducible local V2 Stored ZIP and SHA256SUMS for config, Wasm, js, viewer, counter, or --deno-transpiled ts/jsx/tsx projects (runtime_executed=false). dev (alias preview) runs scripts in the iris-script sandbox (runtime_executed=true) with interactive --invoke callbacks, explicit permission enforcement (--grant/--no-grants), and --watch hot reload (keeping the last valid live instance on syntax errors or privilege expansion). Declarative configs preview with runtime_executed=false. test executes real sandboxed dual-window media-state, late-callback, permission-refusal, and fuel/OOM/global isolation checks on scripts and script archives (runtime_executed=true), or verifies seek presets with --expect-position. Local archives remain UNVERIFIED for release. Exit 0 for success, 1 for rejection or formatting differences, 2 for usage.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Position {
    line: usize,
    column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Diagnostic {
    file: Box<str>,
    field: String,
    code: &'static str,
    reason: &'static str,
    hint: &'static str,
    #[serde(flatten)]
    position: Option<Position>,
    #[serde(skip)]
    runtime_executed: bool,
}

impl Diagnostic {
    fn new(
        file: &str,
        field: &str,
        code: &'static str,
        reason: &'static str,
        hint: &'static str,
    ) -> Self {
        Self {
            file: file.into(),
            field: field.into(),
            code,
            reason,
            hint,
            position: None,
            runtime_executed: false,
        }
    }

    fn during_execution(mut self) -> Self {
        self.runtime_executed = true;
        self
    }

    fn input(file: &str, field: &str, error: InputError) -> Self {
        let reason = match error {
            InputError::Unsafe => "unsafe path, link or non-regular file",
            InputError::Unreadable => "local file missing or unreadable",
            InputError::TooLarge => "file exceeds the allowed size",
        };
        Self::new(
            file,
            field,
            "IRIS-PLUGIN-004",
            reason,
            "Supply a readable regular file inside the project within the declared size limit.",
        )
    }
}

fn execute(args: Vec<OsString>) -> (u8, Value) {
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => {
            return (0, json!({"usage": USAGE, "help": HELP}));
        }
        [arg] if arg == "--version" => {
            return (
                0,
                json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "api_version": PLUGIN_API_VERSION,
                    "deno": starter::PINS[0].1.trim(),
                    "typescript": deno::TYPESCRIPT
                }),
            );
        }
        _ => (),
    }
    let Some(request) = input::parse(args) else {
        return (2, json!({"ok": false, "usage": USAGE}));
    };
    let result = if let Some(out) = &request.output {
        if request.mode == Mode::Build {
            archive::build(&request.path, out, request.deno.as_deref())
        } else {
            archive::pack(
                &request.path,
                out,
                request.companion.as_ref(),
                request.deno.as_deref(),
            )
        }
    } else if request.mode == Mode::Check && input::is_archive(&request.path) {
        archive::check(&request)
    } else {
        author::execute(&request).map(|(scope, declaration)| {
            let mut report = json!({
                "ok": true, "api_version": PLUGIN_API_VERSION, "scope": scope,
                "runtime_executed": false, "diagnostics": []
            });
            package::mark_viewer(&mut report, &declaration);
            if request.mode == Mode::Reference {
                report["experimental"] = json!(true);
                report["publishable"] = json!(false);
                report["grants"] = json!([]);
            }
            report
        })
    };
    match result {
        Ok(report) => (0, report),
        Err(diag) => (
            1,
            json!({"ok": false, "api_version": PLUGIN_API_VERSION, "runtime_executed": false, "diagnostics": [diag]}),
        ),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let preview = match args.first().and_then(|name| name.to_str()) {
        Some("dev" | "preview") => session::parse(args[1..].to_vec()),
        Some("test") => session::parse_scenario(&args[1..]),
        _ => None,
    };
    if let Some(options) = preview {
        return preview::run(&options, &mut std::io::stdout().lock())
            .map(ExitCode::from)
            .unwrap_or(ExitCode::FAILURE);
    }
    let (status, report) = execute(args);
    if writeln!(std::io::stdout().lock(), "{report}").is_err() {
        ExitCode::FAILURE
    } else {
        ExitCode::from(status)
    }
}

#[cfg(test)]
mod tests;
