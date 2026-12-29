//! Offline starter creation, read-only validation and explicit formatting.
#![forbid(unsafe_code)]

mod author;
mod deno;
mod input;
mod json;
mod package;
mod preview;
mod reference;
mod samples;
mod screen;
mod session;
mod starter;
mod verify;

use input::{InputError, Mode};
use iris_api::PLUGIN_API_VERSION;
use serde::Serialize;
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write, process::ExitCode};

const MANIFEST: &str = "plugin.json";
const SCRIPT: &str = "script.js";
const USAGE: &str = "iris-cli create [--template ts|tsx|jsx|js|config] [--] TARGET\niris-cli <check|lint> [--deno ABSOLUTE_PATH] [--] INPUT\niris-cli fmt [--check|--write] --deno ABSOLUTE_PATH [--] INPUT\niris-cli check --sdk-reference DIRECTORY\niris-cli test --expect-position SECONDS [--sdk-reference DIRECTORY] [--] INPUT\niris-cli dev [--plain] [--watch SECONDS [--stop-file PATH]] [--deno ABSOLUTE_PATH] [--sdk-reference DIRECTORY] [--] INPUT";
const HELP: &str = "create makes a new project (default ts) or a new .js file. check and lint are read-only. The JS declaration and plugin.json need no external tools. The TS, JSX and TSX starters and all formatting require explicit --deno with a pinned local executable. fmt checks by default. Only fmt --write replaces a validated source. dev (alias preview) renders a local terminal preview. --watch is limited to 1..120 seconds and requires --deno for JS. Failed changes keep the last validated preview. --sdk-reference verifies the public wire examples. test checks a preset seek target in the offline sample. No project code is run. No archives, signatures or installation. Exit 0 for success, 1 for a rejection or formatting differences, 2 for usage.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Position {
    line: usize,
    column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Diagnostic {
    file: String,
    field: String,
    code: &'static str,
    reason: &'static str,
    hint: &'static str,
    #[serde(flatten)]
    position: Option<Position>,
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
        }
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
    match author::execute(&request) {
        Ok(scope) => (
            0,
            json!({"ok":true, "api_version": PLUGIN_API_VERSION, "scope":scope,
                                "diagnostics": []}),
        ),
        Err(diagnostic) => (
            1,
            json!({"ok":false, "api_version": PLUGIN_API_VERSION,
                                      "diagnostics":[diagnostic]}),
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
        return ExitCode::FAILURE;
    }
    ExitCode::from(status)
}

#[cfg(test)]
mod tests;
