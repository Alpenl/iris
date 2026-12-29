//! Development only. A single Mac JavaScriptCore context, with no native JS
//! bridges or module resolver. Never accept a file path or arbitrary program.
#![cfg(target_os = "macos")]
use std::{
    ffi::{CString, c_char, c_void},
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
    ptr::null_mut,
};

type Ref = *mut c_void;
#[link(name = "JavaScriptCore", kind = "framework")]
unsafe extern "C" {
    fn JSGlobalContextCreate(class: Ref) -> Ref;
    fn JSGlobalContextRelease(context: Ref);
    fn JSStringCreateWithUTF8CString(bytes: *const c_char) -> Ref;
    fn JSStringRelease(string: Ref);
    fn JSEvaluateScript(
        context: Ref,
        script: Ref,
        this: Ref,
        url: Ref,
        line: i32,
        error: *mut Ref,
    ) -> Ref;
    fn JSValueIsString(context: Ref, value: Ref) -> bool;
    fn JSValueToStringCopy(context: Ref, value: Ref, error: *mut Ref) -> Ref;
    fn JSStringGetMaximumUTF8CStringSize(string: Ref) -> usize;
    fn JSStringGetUTF8CString(string: Ref, buffer: *mut c_char, size: usize) -> usize;
}

const MARK: &str = include_str!("../plugin_ui/command.js");
const FIXTURES: [&str; 4] = [
    MARK,
    include_str!("offline.js"),
    include_str!("blocked.js"),
    include_str!("slow.js"),
];
const MAX_SCRIPT: u64 = 4096;

fn restricted() -> bool {
    fn denied<T>(result: io::Result<T>) -> bool {
        result.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
    }
    #[repr(C)]
    struct Limits {
        soft: u64,
        hard: u64,
    }
    unsafe extern "C" {
        fn getrlimit(resource: i32, limits: *mut Limits) -> i32;
        fn setrlimit(resource: i32, limits: *const Limits) -> i32;
    }
    // Darwin CPU, output files, core dumps and open descriptors.
    for (kind, limit) in [(0, 3), (1, 0), (4, 0), (8, 64)] {
        let mut bounds = Limits { soft: 0, hard: 0 };
        // SAFETY: both words are initialized by the call on success.
        if unsafe { getrlimit(kind, &mut bounds) } != 0 {
            return false;
        }
        bounds.soft = bounds.soft.min(limit);
        bounds.hard = bounds.hard.min(limit);
        // SAFETY: the SDK copies these two rlim_t values before returning.
        if unsafe { setrlimit(kind, &bounds) } != 0 {
            return false;
        }
    }
    denied(File::open("neighbor"))
        && denied(File::create_new("denied"))
        && denied(std::net::TcpListener::bind(("127.0.0.1", 0)))
}

/// M0-6a's exact header and exported function form. The only adaptation is
/// evaluating the approved function as a script, without an ES module loader.
fn prepare(source: &str) -> Option<CString> {
    if !FIXTURES.contains(&source) {
        return None;
    }
    let (header, body) = source.split_once('\n')?;
    if header != r#"// @iris {"id":"probe.mark","contributes":{"commands":["probe.mark"]}}"#
        || !body.starts_with("export function activate(context) {")
    {
        return None;
    }
    let body = body.strip_prefix("export ")?;
    CString::new(format!(r#"
    (() => {{
      "use strict";
      const activateFixture = (() => {{
        {body}
        return activate;
      }})();
      const calls = [];
      const commands = Object.freeze({{run(command) {{
        if (calls.length !== 0 || command !== "bookmark.add") throw new Error("denied");
        calls.push(command);
      }}}});
      if (activateFixture(Object.freeze({{commands}})) !== undefined) throw new Error("async unsupported");
      return JSON.stringify(calls);
    }})()
    "#)).ok()
}

struct Owned(Ref, unsafe extern "C" fn(Ref));
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the paired release consumes one owned non-null API reference.
        unsafe { (self.1)(self.0) }
    }
}
fn owned(value: Ref, release: unsafe extern "C" fn(Ref)) -> Option<Owned> {
    if value.is_null() {
        return None;
    }
    Some(Owned(value, release))
}

fn evaluate(source: &CString) -> Option<Vec<u8>> {
    // SAFETY: JavaScriptCore receives a NUL-terminated, bounded UTF-8 script.
    // Retain the context for the entire evaluation, convert only an existing
    // string value, and never serialize the exception or trace the JS input.
    unsafe {
        let context = owned(JSGlobalContextCreate(null_mut()), JSGlobalContextRelease)?;
        let script = owned(
            JSStringCreateWithUTF8CString(source.as_ptr()),
            JSStringRelease,
        )?;
        let mut exception = null_mut();
        let value = JSEvaluateScript(
            context.0,
            script.0,
            null_mut(),
            null_mut(),
            1,
            &mut exception,
        );
        if !exception.is_null() || value.is_null() || !JSValueIsString(context.0, value) {
            return None;
        }
        let text = owned(
            JSValueToStringCopy(context.0, value, &mut exception),
            JSStringRelease,
        )?;
        if !exception.is_null() {
            return None;
        }
        let limit = JSStringGetMaximumUTF8CStringSize(text.0);
        if !(1..=256).contains(&limit) {
            return None;
        }
        let mut bytes = vec![0u8; limit];
        let size = JSStringGetUTF8CString(text.0, bytes.as_mut_ptr().cast(), limit);
        if !(1..=limit).contains(&size) || bytes[size - 1] != 0 {
            return None;
        }
        bytes.truncate(size - 1);
        Some(bytes)
    }
}

fn run() -> Result<(), u8> {
    if std::env::args_os().len() != 1 || !restricted() {
        return Err(2);
    }
    let mut out = io::stdout().lock();
    out.write_all(b"DDD")
        .and_then(|()| out.flush())
        .map_err(|_| 3)?;
    let mut source = String::new();
    if io::stdin()
        .take(MAX_SCRIPT + 1)
        .read_to_string(&mut source)
        .map_err(|_| 4)? as u64
        > MAX_SCRIPT
    {
        return Err(4);
    }
    let script = prepare(&source).ok_or(4)?;
    out.write_all(b"R")
        .and_then(|()| out.flush())
        .map_err(|_| 3)?;
    let reply = evaluate(&script).ok_or(5)?;
    out.write_all(&reply)
        .and_then(|()| out.flush())
        .map_err(|_| 3)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}
