//! Comprehensive sandbox, security, limit, JSX/UI, and language tests for `iris-script`.
use iris_script::{
    CallbackId, CompiledModule, ControlAction, EntryExport, HostBridge, HostError, Limits,
    ScriptError, ScriptInstance,
};
use serde_json::{Value as JsonValue, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
struct TestHost {
    commands: Vec<String>,
    toasts: Vec<String>,
    media_state: BTreeMap<String, JsonValue>,
    resource_text: String,
    deny_commands: bool,
    cancel_after_polls: Option<usize>,
    polls: AtomicUsize,
    cancelled: Arc<AtomicBool>,
    total_host_calls: AtomicUsize,
}

impl TestHost {
    fn new() -> Self {
        Self::default()
    }

    fn with_text(text: impl Into<String>) -> Self {
        Self {
            resource_text: text.into(),
            ..Self::default()
        }
    }
}

fn run_with(src: &str, limits: Limits, host: &mut TestHost) -> Result<(), ScriptError> {
    let m = CompiledModule::compile(src, &limits)?;
    ScriptInstance::new(&m, limits, host)?.run(host)
}

impl HostBridge for TestHost {
    fn run_command(&mut self, id: &str) -> Result<(), HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        if self.deny_commands {
            return Err(HostError::PermissionDenied(format!(
                "command `{id}` denied"
            )));
        }
        self.commands.push(id.to_owned());
        Ok(())
    }

    fn media_get(&mut self, key: &str) -> Result<Option<JsonValue>, HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.media_state.get(key).cloned())
    }

    fn media_set(&mut self, key: &str, value: JsonValue) -> Result<(), HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        self.media_state.insert(key.to_owned(), value);
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        self.toasts.push(text.to_owned());
        Ok(())
    }

    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        if self.resource_text.len() <= max_bytes {
            Ok(self.resource_text.clone())
        } else {
            let mut end = max_bytes;
            while end > 0 && !self.resource_text.is_char_boundary(end) {
                end -= 1;
            }
            Ok(self.resource_text[..end].to_owned())
        }
    }

    fn check_cancelled(&self) -> Result<(), HostError> {
        self.total_host_calls.fetch_add(1, Ordering::SeqCst);
        let n = self.polls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.cancelled.load(Ordering::SeqCst)
            || self.cancel_after_polls.is_some_and(|limit| n >= limit)
        {
            Err(HostError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[test]
fn compile_never_executes_code() {
    let limits = Limits::default();
    let src = r#"// @iris {"id":"sample.mark","contributes":{"commands":["sample.mark"]}}
while (true) {}
export function activate(context) { throw new Error("never execute"); }
"#;
    let module = CompiledModule::compile(src, &limits).expect("static compile must not execute");
    assert_eq!(module.entry_exports(), &[EntryExport::Activate]);
    assert!(module.has_entry(EntryExport::Activate));
    assert_eq!(
        module.iris_header(),
        Some(r#"{"id":"sample.mark","contributes":{"commands":["sample.mark"]}}"#)
    );
}

#[test]
fn executes_mark_template_and_transpiled_main_ts() {
    let src = r#"// @iris {"id":"demo.mark","contributes":{"commands":["demo.mark"]}}
export function activate(context) {
  context.commands.run("bookmark.add");
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    assert!(inst.has_entry(EntryExport::Activate));
    inst.activate(&mut host).unwrap();
    assert_eq!(host.commands, vec!["bookmark.add"]);
}

#[test]
fn executes_counter_script_with_dual_window_independent_media_state() {
    let src = r#"// @iris {"id":"demo.counter","name":"本次计数","when":"media.active"}
export function run(iris) {
  const n = iris.state.media.update("clicks", 0, value => value + 1)
  iris.ui.toast(`本次播放已计数 ${n} 次`)
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    assert!(module.has_entry(EntryExport::Run));

    let mut host_a = TestHost::new();
    let mut host_b = TestHost::new();
    let mut inst_a = ScriptInstance::new(&module, limits, &mut host_a).unwrap();
    let mut inst_b = ScriptInstance::new(&module, limits, &mut host_b).unwrap();

    // Window A clicks twice; Window B starts independently at 1.
    inst_a.run(&mut host_a).unwrap();
    inst_a.run(&mut host_a).unwrap();
    inst_b.run(&mut host_b).unwrap();

    assert_eq!(
        host_a.toasts,
        vec!["本次播放已计数 1 次", "本次播放已计数 2 次"]
    );
    assert_eq!(host_b.toasts, vec!["本次播放已计数 1 次"]);
    assert_eq!(host_a.media_state.get("clicks"), Some(&json!(2)));
    assert_eq!(host_b.media_state.get("clicks"), Some(&json!(1)));

    // Resetting media state (reopen) restarts at 1.
    host_a.media_state.clear();
    inst_a.run(&mut host_a).unwrap();
    assert_eq!(
        host_a.toasts.last().map(String::as_str),
        Some("本次播放已计数 1 次")
    );
}

#[test]
fn executes_deno_transpiled_panel_jsx_and_tsx() {
    let transpiled = r#"/** @jsx createElement */ export function panel(ui) {
  return {
    layout: [
      "restore",
      "mark",
      "close"
    ],
    button: /*#__PURE__*/ createElement(ui.Button, {
      id: "mark",
      label: "标记片段",
      command: "bookmark.add"
    })
  };
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(transpiled, &limits).unwrap();
    assert!(module.has_entry(EntryExport::Panel));

    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    let panel = inst.render_panel_output(&mut host).unwrap();
    assert_eq!(panel.layout, vec!["restore", "mark", "close"]);
    assert_eq!(panel.controls.len(), 1);
    let btn = &panel.controls[0];
    assert_eq!(btn.id, "mark");
    assert_eq!(btn.label, "标记片段");
    assert_eq!(btn.role, "button");
    assert_eq!(btn.action, ControlAction::Command("bookmark.add".into()));
}

#[test]
fn interactive_jsx_callbacks_re_render_and_late_close_rejection() {
    let src = r#"
function ActionRow({ label, onClick }) {
  return createElement(
    Fragment,
    null,
    createElement("button", { id: "inc", label, onClick }),
  );
}

export function panel(ui, iris) {
  const count = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "Session Counter" },
    createElement(ui.Text, { id: "status", label: `Clicks: ${count}` }),
    createElement(ActionRow, {
      label: `Increment (${count})`,
      onClick: () => {
        const next = iris.state.media.update("clicks", 0, (v) => v + 1);
        iris.ui.toast(`clicked ${next}`);
      },
    }),
  );
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();

    let out1 = inst.render_panel_output(&mut host).unwrap();
    assert_eq!(out1.title.as_deref(), Some("Session Counter"));
    assert_eq!(out1.controls.len(), 2);
    assert_eq!(out1.controls[0].label, "Clicks: 0");
    let ControlAction::Callback(cb1) = out1.controls[1].action else {
        panic!("expected callback action");
    };

    inst.invoke_callback(cb1, &mut host).unwrap();
    assert_eq!(host.toasts, vec!["clicked 1"]);

    // Re-rendering invalidates cb1 and mints a fresh CallbackId.
    let controls2 = inst.render_panel(&mut host).unwrap();
    assert_eq!(controls2[0].label, "Clicks: 1");
    let ControlAction::Callback(cb2) = controls2[1].action else {
        panic!("expected callback action");
    };
    assert_ne!(cb1, cb2);
    assert_eq!(
        inst.invoke_callback(cb1, &mut host),
        Err(ScriptError::UnknownCallback { id: cb1 })
    );
    assert_eq!(
        inst.invoke_callback(CallbackId(9999), &mut host),
        Err(ScriptError::UnknownCallback {
            id: CallbackId(9999)
        })
    );

    inst.invoke_callback(cb2, &mut host).unwrap();
    assert_eq!(host.toasts, vec!["clicked 1", "clicked 2"]);

    // Closing permanently drops all callbacks and produces zero side effects on late invocation.
    inst.close();
    assert!(inst.is_closed());
    let calls_before = host.total_host_calls.load(Ordering::SeqCst);
    assert_eq!(
        inst.invoke_callback(cb2, &mut host),
        Err(ScriptError::Closed)
    );
    assert_eq!(inst.render_panel(&mut host), Err(ScriptError::Closed));
    assert_eq!(inst.run(&mut host), Err(ScriptError::Closed));
    assert_eq!(inst.activate(&mut host), Err(ScriptError::Closed));
    assert_eq!(inst.open_viewer(&mut host), Err(ScriptError::Closed));
    assert_eq!(host.total_host_calls.load(Ordering::SeqCst), calls_before);
    assert_eq!(host.toasts.len(), 2);
}

#[test]
fn executes_docs_srt_viewer_example_with_async_await_and_regex_split() {
    let src = r#"// @iris {"id":"demo.srt","contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 2 * 1024 * 1024 })
  const blocks = text.trim().split(/\r?\n[ \t]*\r?\n+/).filter(Boolean)
  return view.ui.list(blocks, block => view.ui.text(block))
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    assert!(module.has_entry(EntryExport::Open));

    let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n\r\n2\n00:00:03,000 --> 00:00:04,000\nWorld\n  \n3\nEnd\n";
    let mut host = TestHost::with_text(srt);
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    let output = inst.open_viewer(&mut host).unwrap();
    assert_eq!(output.blocks.len(), 3);
    assert_eq!(
        output.blocks[0].text,
        "1\r\n00:00:01,000 --> 00:00:02,000\r\nHello"
    );
    assert_eq!(
        output.blocks[1].text,
        "2\n00:00:03,000 --> 00:00:04,000\nWorld"
    );
    assert_eq!(output.blocks[2].text, "3\nEnd");
}

#[test]
fn traps_infinite_loop_with_fuel_limit_even_inside_try_catch() {
    let src = r#"
export function run() {
  try {
    while (true) {}
  } catch (e) {
    // Must never catch step-limit traps.
  }
}
"#;
    let limits = Limits {
        max_steps: 500,
        ..Limits::default()
    };
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    assert_eq!(
        inst.run(&mut host),
        Err(ScriptError::StepLimitExceeded { limit: 500 })
    );
}

#[test]
fn traps_stack_overflow_via_call_depth_limit() {
    let src = r#"
function recurse(n) { return recurse(n + 1); }
export function run() { return recurse(0); }
"#;
    let limits = Limits {
        max_call_depth: 16,
        ..Limits::default()
    };
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    assert_eq!(
        inst.run(&mut host),
        Err(ScriptError::CallDepthExceeded { limit: 16 })
    );
}

#[test]
fn rejects_deeply_nested_syntax_without_rust_stack_overflow() {
    let src = format!("export const x = {}1{};", "(".repeat(300), ")".repeat(300));
    let err = CompiledModule::compile(&src, &Limits::default()).unwrap_err();
    assert!(matches!(err, ScriptError::Syntax { .. }), "got {err:?}");
}

#[test]
fn traps_oom_heap_string_and_collection_limits() {
    // 1. String repeat OOM bomb
    let repeat_src = r#"export function run() { return "a".repeat(1000000); }"#;
    let limits = Limits {
        max_string_bytes: 1024,
        ..Limits::default()
    };
    let m = CompiledModule::compile(repeat_src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&m, limits, &mut host).unwrap();
    assert_eq!(
        inst.run(&mut host),
        Err(ScriptError::StringLimitExceeded { limit: 1024 })
    );

    // 2. Collection length limit
    let arr_src = r#"
export function run() {
  const a = [];
  for (let i = 0; i < 100; i++) a.push(i);
}
"#;
    let col_limits = Limits {
        max_collection_len: 16,
        ..Limits::default()
    };
    let m2 = CompiledModule::compile(arr_src, &col_limits).unwrap();
    let mut inst2 = ScriptInstance::new(&m2, col_limits, &mut host).unwrap();
    assert_eq!(
        inst2.run(&mut host),
        Err(ScriptError::CollectionLimitExceeded { limit: 16 })
    );

    // 3. Heap bytes limit
    let heap_src = r#"
export function run() {
  const chunks = [];
  const block = "x".repeat(512);
  for (let i = 0; i < 50; i++) {
    chunks.push(block + i);
  }
}
"#;
    let heap_limits = Limits {
        max_heap_bytes: 16 * 1024,
        max_string_bytes: 1024,
        max_collection_len: 256,
        ..Limits::default()
    };
    let m3 = CompiledModule::compile(heap_src, &heap_limits).unwrap();
    let mut inst3 = ScriptInstance::new(&m3, heap_limits, &mut host).unwrap();
    assert_eq!(
        inst3.run(&mut host),
        Err(ScriptError::HeapLimitExceeded { limit: 16 * 1024 })
    );
}

#[test]
fn traps_cancellation_and_timeout_promptly() {
    let src = r#"
export function run() {
  let acc = 0;
  for (let i = 0; i < 1000000; i++) { acc += i; }
  return acc;
}
"#;
    let limits = Limits {
        max_steps: 500_000,
        timeout: Duration::from_secs(5),
        ..Limits::default()
    };
    let module = CompiledModule::compile(src, &limits).unwrap();

    // Cancel after 3 polls (~<= 512 steps)
    let mut host = TestHost {
        cancel_after_polls: Some(3),
        ..TestHost::new()
    };
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    host.polls.store(0, Ordering::SeqCst);
    assert_eq!(inst.run(&mut host), Err(ScriptError::Cancelled));
    assert!(host.polls.load(Ordering::SeqCst) >= 3);

    // Zero timeout fails closed immediately even on coarse clocks.
    let zero_timeout = Limits {
        timeout: Duration::ZERO,
        ..Limits::default()
    };
    let mut host2 = TestHost::new();
    let res = ScriptInstance::new(&module, zero_timeout, &mut host2);
    assert_eq!(
        res.err(),
        Some(ScriptError::Timeout {
            limit: Duration::ZERO
        })
    );

    // Non-zero wall-clock timeout interrupts a busy loop cleanly.
    let short_timeout = Limits {
        max_steps: u64::MAX,
        timeout: Duration::from_millis(5),
        ..Limits::default()
    };
    let mut host3 = TestHost::new();
    let busy = CompiledModule::compile("export function run() { while (true) {} }", &short_timeout)
        .unwrap();
    let mut inst3 = ScriptInstance::new(&busy, short_timeout, &mut host3).unwrap();
    assert_eq!(
        inst3.run(&mut host3),
        Err(ScriptError::Timeout {
            limit: Duration::from_millis(5)
        })
    );
}

#[test]
fn rejects_all_forbidden_ambient_globals_imports_and_prototype_escapes() {
    let limits = Limits::default();
    let forbidden_globals = [
        "Deno",
        "process",
        "require",
        "globalThis",
        "window",
        "self",
        "fetch",
        "WebSocket",
        "Worker",
        "eval",
        "Function",
        "Proxy",
        "Reflect",
        "SharedArrayBuffer",
        "Atomics",
        "WebAssembly",
    ];
    for global in forbidden_globals {
        let src = format!("export function run() {{ return {global}; }}");
        let err = CompiledModule::compile(&src, &limits).unwrap_err();
        assert!(
            matches!(err, ScriptError::ForbiddenGlobal { ref name, .. } if name == global),
            "expected ForbiddenGlobal({global}), got {err:?}"
        );
    }

    // Forbidden import/re-export syntax
    for bad_syntax in [
        r#"import x from "fs";"#,
        r#"export { x } from "fs";"#,
        r#"export * from "fs";"#,
        r#"export function run() { return import("fs"); }"#,
        r#"export function run() { return import.meta; }"#,
        r#"export function run(o) { with (o) { return 1; } }"#,
    ] {
        let err = CompiledModule::compile(bad_syntax, &limits).unwrap_err();
        assert!(
            matches!(err, ScriptError::ForbiddenSyntax { .. }),
            "expected ForbiddenSyntax for `{bad_syntax}`, got {err:?}"
        );
    }

    // Static prototype escape rejections
    for bad_proto in [
        r#"export function run(o) { return o.__proto__; }"#,
        r#"export function run(o) { return o.constructor; }"#,
        r#"export function run(o) { return o.prototype; }"#,
        r#"export function run(o) { return o["__proto__"]; }"#,
        r#"export function run() { return { __proto__: {} }; }"#,
        r#"export function run(o) { const { constructor } = o; return constructor; }"#,
    ] {
        let err = CompiledModule::compile(bad_proto, &limits).unwrap_err();
        assert!(
            matches!(err, ScriptError::ForbiddenProperty { .. }),
            "expected ForbiddenProperty for `{bad_proto}`, got {err:?}"
        );
    }

    // Dynamic computed prototype escapes (even wrapped in try/catch!)
    for dynamic_escape in [
        r#"export function run() { try { const k = "__pro" + "to__"; return ({})[k]; } catch (e) { return "escaped"; } }"#,
        r#"export function run() { const k = "const" + "ructor"; const o = {}; o[k] = 1; }"#,
        r#"export function run() { const k = "proto" + "type"; return { [k]: 1 }; }"#,
        r#"export function run() { return JSON.parse('{"__proto__":{"polluted":true}}'); }"#,
        r#"export function run() { const k = "__pro" + "to__"; return Object.fromEntries([[k, 1]]); }"#,
    ] {
        let module = CompiledModule::compile(dynamic_escape, &limits).unwrap();
        let mut host = TestHost::new();
        let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
        let err = inst.run(&mut host).unwrap_err();
        assert!(
            matches!(err, ScriptError::ForbiddenProperty { .. }),
            "expected dynamic ForbiddenProperty for `{dynamic_escape}`, got {err:?}"
        );
    }
}

#[test]
fn host_permission_denial_and_command_limits_cannot_be_caught_by_script() {
    let src = r#"
export function activate(context) {
  try {
    context.commands.run("bookmark.add");
  } catch (e) {
    // Must never swallow host permission errors.
  }
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost {
        deny_commands: true,
        ..TestHost::new()
    };
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    let err = inst.activate(&mut host).unwrap_err();
    assert!(matches!(
        err,
        ScriptError::Host(HostError::PermissionDenied(_))
    ));

    // Command count limit
    let spam = r#"
export function activate(context) {
  context.commands.run("a");
  context.commands.run("b");
  context.commands.run("c");
}
"#;
    let tight = Limits {
        max_commands: 2,
        ..Limits::default()
    };
    let m2 = CompiledModule::compile(spam, &tight).unwrap();
    let mut host2 = TestHost::new();
    let mut inst2 = ScriptInstance::new(&m2, tight, &mut host2).unwrap();
    assert_eq!(
        inst2.activate(&mut host2),
        Err(ScriptError::CommandLimitExceeded { limit: 2 })
    );
    assert_eq!(host2.commands, vec!["a", "b"]);
}

#[test]
fn rejects_invalid_panel_controls_missing_accessible_name() {
    let limits = Limits::default();
    for bad_panel in [
        r#"export function panel(ui) { return createElement(ui.Button, { id: "b", label: "   ", command: "bookmark.add" }); }"#,
        r#"export function panel(ui) { return createElement(ui.Button, { id: "b", command: "bookmark.add" }); }"#,
        r#"export function panel(ui) { return createElement(ui.Button, { label: "Ok", command: "bookmark.add" }); }"#,
        r#"export function panel(ui) { return createElement(ui.Button, { id: "b", label: "Ok", command: "a", onClick: () => {} }); }"#,
    ] {
        let module = CompiledModule::compile(bad_panel, &limits).unwrap();
        let mut host = TestHost::new();
        let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
        let err = inst.render_panel(&mut host).unwrap_err();
        assert!(
            matches!(err, ScriptError::InvalidControl { .. }),
            "expected InvalidControl for `{bad_panel}`, got {err:?}"
        );
    }
}

#[test]
fn comprehensive_es_language_and_builtin_semantics() {
    let src = r#"
const factor = 2;
function helper(a = 3, ...rest) {
  return rest.reduce((acc, x) => acc + x, a * factor);
}

export function run(iris) {
  // Destructuring, spread, closures in for-let, optional chaining, nullish coalescing
  const base = { a: 10, b: 20, nested: { val: 7 } };
  const { a, nested: { val }, missing = 5, ...tail } = base;
  const [first, , third = 99, ...others] = [1, 2, undefined, 4, 5];

  const fns = [];
  for (let i = 0; i < 3; i++) {
    fns.push(() => i * 10);
  }
  const closureSum = fns.map((f) => f()).reduce((x, y) => x + y, 0);

  const opt1 = base?.nested?.val ?? 0;
  const opt2 = base?.absent?.deep() ?? 42;

  // Switch, try/catch/finally, labeled loop
  let sw = "";
  switch (a) {
    case 10:
      sw += "ten";
      break;
    default:
      sw += "other";
  }

  let caught = "";
  let fin = false;
  try {
    throw new Error("expected");
  } catch (e) {
    caught = e.message;
  } finally {
    fin = true;
  }

  // Builtins: Array, String, Object, Math, JSON, Number, RegExp (incl. ReDoS-safe match)
  const nums = [5, 1, 4, 2, 3].sort((x, y) => x - y);
  const evens = nums.filter((n) => n % 2 === 0);
  const flat = [[1, [2]], 3].flat(2);
  const redosSafe = /(a+)+$/.test("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!");
  const entries = Object.fromEntries(Object.entries({ k: 1, m: 2 }).map(([k, v]) => [k, v + 10]));
  const parsed = JSON.parse(JSON.stringify({ nums, evens, flat, entries }));

  const summary = {
    helper: helper(undefined, 1, 2, 3),
    destruct: a + val + missing + tail.b + first + third + others.length,
    closureSum,
    opt: opt1 + opt2,
    sw,
    caught,
    fin,
    redosSafe,
    parsedNums: parsed.nums.join("-"),
    entriesM: parsed.entries.m,
    math: Math.max(1, Math.floor(3.9), Math.abs(-4)),
    num: (3.14159).toFixed(2),
    str: "  Hello World  ".trim().toLowerCase().replace("world", "iris"),
    uri: decodeURIComponent(encodeURIComponent("a b/c")),
    isArr: Array.isArray(nums),
    typeCheck: typeof nonexistentVar,
  };
  iris.state.media.set("summary", summary);
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    inst.run(&mut host).unwrap();

    let summary = host.media_state.get("summary").expect("summary written");
    assert_eq!(summary["helper"], json!(12));
    assert_eq!(summary["destruct"], json!(10 + 7 + 5 + 20 + 1 + 99 + 2));
    assert_eq!(summary["closureSum"], json!(30));
    assert_eq!(summary["opt"], json!(49));
    assert_eq!(summary["sw"], json!("ten"));
    assert_eq!(summary["caught"], json!("expected"));
    assert_eq!(summary["fin"], json!(true));
    assert_eq!(summary["redosSafe"], json!(false));
    assert_eq!(summary["parsedNums"], json!("1-2-3-4-5"));
    assert_eq!(summary["entriesM"], json!(12));
    assert_eq!(summary["math"], json!(4));
    assert_eq!(summary["num"], json!("3.14"));
    assert_eq!(summary["str"], json!("hello iris"));
    assert_eq!(summary["uri"], json!("a b/c"));
    assert_eq!(summary["isArr"], json!(true));
    assert_eq!(summary["typeCheck"], json!("undefined"));
}

#[test]
fn gc_reclaims_temporary_objects_across_repeated_panel_renders() {
    let src = r#"
export function panel(ui, iris) {
  const n = iris.state.media.get("n", 0);
  const scratch = "x".repeat(400);
  return createElement(ui.Button, {
    id: "btn",
    label: `Tick ${n} (${scratch.length})`,
    onClick: () => {
      iris.state.media.update("n", 0, v => v + 1);
    },
  });
}
"#;
    let limits = Limits {
        max_heap_bytes: 32 * 1024,
        ..Limits::default()
    };
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();

    // 100 renders * ~1KB temp allocations = ~100KB > 32KB if GC didn't reclaim!
    for i in 0..100 {
        let controls = inst.render_panel(&mut host).unwrap();
        assert_eq!(controls[0].label, format!("Tick {i} (400)"));
        let ControlAction::Callback(cb) = controls[0].action else {
            panic!("expected callback");
        };
        inst.invoke_callback(cb, &mut host).unwrap();
    }
    assert_eq!(host.media_state.get("n"), Some(&json!(100)));
}

#[test]
fn handles_cyclic_structures_nested_regex_and_all_export_forms_safely() {
    let limits = Limits::default();

    // Cyclic array join / String() does not overflow the Rust stack.
    let cyclic_arr = r#"
export function run(iris) {
  const a = [1];
  a.push(a);
  iris.state.media.set("joined", a.join(","));
}
"#;
    let m = CompiledModule::compile(cyclic_arr, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&m, limits, &mut host).unwrap();
    inst.run(&mut host).unwrap();
    assert_eq!(host.media_state.get("joined"), Some(&json!("1,")));

    // Cyclic object JSON.stringify fails cleanly instead of overflowing stack.
    let cyclic_obj = r#"
export function run() {
  const o = {};
  o.self = o;
  return JSON.stringify(o);
}
"#;
    let m2 = CompiledModule::compile(cyclic_obj, &limits).unwrap();
    let mut inst2 = ScriptInstance::new(&m2, limits, &mut host).unwrap();
    assert!(matches!(
        inst2.run(&mut host),
        Err(ScriptError::Runtime { .. })
    ));

    // Deeply nested regex rejected cleanly.
    let nested_re = format!(
        "export function run() {{ return new RegExp(\"{}\"); }}",
        "(".repeat(80) + &")".repeat(80)
    );
    let m3 = CompiledModule::compile(&nested_re, &limits).unwrap();
    let mut inst3 = ScriptInstance::new(&m3, limits, &mut host).unwrap();
    assert!(matches!(
        inst3.run(&mut host),
        Err(ScriptError::Runtime { .. })
    ));

    // export const, export { a as b }, export default
    let exports_src = r#"
export const VERSION = "1";
const internalRun = (iris) => iris.ui.toast(`v${VERSION}`);
export { internalRun as run };
export default { ready: true };
"#;
    let m4 = CompiledModule::compile(exports_src, &limits).unwrap();
    assert!(m4.has_entry(EntryExport::Run));
    assert_eq!(m4.export_names(), &["VERSION", "default", "run"]);
    let mut inst4 = ScriptInstance::new(&m4, limits, &mut host).unwrap();
    inst4.run(&mut host).unwrap();
    assert_eq!(host.toasts.last().map(String::as_str), Some("v1"));
}

#[test]
fn rejects_deep_parser_chains_without_stack_overflow() {
    let limits = Limits::default();
    let payloads = [
        format!("export const x = 1{};", "**1".repeat(50_000)),
        format!("export const x = {}f();", "new ".repeat(50_000)),
        format!("export const x = 1{};", "+1".repeat(100_000)),
        format!("export const x = a{};", ".b".repeat(100_000)),
        format!("export const x = a{};", "[0]".repeat(100_000)),
        format!("export const x = f{};", "()".repeat(100_000)),
        format!("export const x = a{};", "?.b".repeat(100_000)),
        format!("export const x = {}1;", "!".repeat(300)),
        format!("export const x = {}1{};", "[".repeat(300), "]".repeat(300)),
        format!(
            "export const x = {}1{};",
            "{a:".repeat(300),
            "}".repeat(300)
        ),
        format!("{} {{}}", "if (1) ".repeat(300)),
        format!("{} {{}}", "for (;;) ".repeat(300)),
        format!("{}a{} = 1;", "[".repeat(300), "]".repeat(300)),
        format!("let a = 1; {}1;", "a = ".repeat(300)),
        format!("export const x = {}3;", "1 ? 2 : ".repeat(300)),
    ];
    for src in &payloads {
        assert!(src.len() <= limits.max_source_bytes);
        let err = CompiledModule::compile(src, &limits).unwrap_err();
        assert!(matches!(err, ScriptError::Syntax { .. }), "got {err:?}");
    }
}

#[test]
fn traps_exponential_shared_dag_in_ui_children_and_panel_output() {
    let limits = Limits {
        max_steps: 20_000,
        max_collection_len: 128,
        ..Limits::default()
    };

    let mut host = TestHost::new();
    for dag_panel in [
        r#"export function panel(ui) { let a = [null, null]; for (let i = 0; i < 31; i++) a = [a, a]; return createElement(ui.Section, null, a); }"#,
        r#"export function panel() { let a = [null, null]; for (let i = 0; i < 31; i++) a = [a, a]; return a; }"#,
    ] {
        let m = CompiledModule::compile(dag_panel, &limits).unwrap();
        let err = ScriptInstance::new(&m, limits, &mut host)
            .unwrap()
            .render_panel(&mut host)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ScriptError::CollectionLimitExceeded { .. } | ScriptError::StepLimitExceeded { .. }
            ),
            "got {err:?}"
        );
    }

    let dag_viewer = r#"export function open() { let a = [null, null]; for (let i = 0; i < 31; i++) a = [a, a]; return a; }"#;
    let m3 = CompiledModule::compile(dag_viewer, &limits).unwrap();
    let err3 = ScriptInstance::new(&m3, limits, &mut host)
        .unwrap()
        .open_viewer(&mut host)
        .unwrap_err();
    assert!(
        matches!(
            err3,
            ScriptError::CollectionLimitExceeded { .. } | ScriptError::StepLimitExceeded { .. }
        ),
        "expected bounded trap on open() DAG, got {err3:?}"
    );
}

#[test]
fn blocks_oom_bypasses_in_json_object_spread_and_regex() {
    let limits = Limits {
        max_heap_bytes: 512 * 1024,
        max_string_bytes: 64 * 1024,
        max_collection_len: 1024,
        ..Limits::default()
    };
    let mut host = TestHost::new();

    for str_bomb in [
        r#"export function run() { const s = "a".repeat(32000); let a = [s, s]; for (let i = 0; i < 14; i++) a = [a, a]; return JSON.stringify(a); }"#,
        r#"export function run() { const arr = []; for (let i = 0; i < 900; i++) arr.push([1, 2, 3, 4, 5, 6, 7, 8]); return JSON.stringify(arr, null, 10); }"#,
    ] {
        assert_eq!(
            run_with(str_bomb, limits, &mut host),
            Err(ScriptError::StringLimitExceeded {
                limit: limits.max_string_bytes
            })
        );
    }

    for heap_bomb in [
        r#"export function run(iris) { const s = "a".repeat(32000); let a = [s, s]; for (let i = 0; i < 14; i++) a = [a, a]; iris.state.media.set("dag", a); }"#,
        r#"export function run() { const k1 = "k".repeat(40000), k2 = "m".repeat(40000), base = { [k1]: 1, [k2]: 2 }, copies = []; for (let i = 0; i < 20; i++) copies.push({ ...base }); }"#,
    ] {
        assert_eq!(
            run_with(heap_bomb, limits, &mut host),
            Err(ScriptError::HeapLimitExceeded {
                limit: limits.max_heap_bytes
            })
        );
    }

    assert!(matches!(
        run_with(
            r#"export function run() { return new RegExp("[" + "a".repeat(2000) + "]{250}"); }"#,
            limits,
            &mut host
        ),
        Err(ScriptError::Runtime { .. })
    ));

    let tight_regex = Limits {
        max_heap_bytes: 64 * 1024,
        ..limits
    };
    assert_eq!(
        run_with(
            r#"export function run() { const res = []; for (let i = 0; i < 200; i++) res.push(new RegExp("[a-z0-9]{20}")); }"#,
            tight_regex,
            &mut host
        ),
        Err(ScriptError::HeapLimitExceeded {
            limit: tight_regex.max_heap_bytes
        })
    );
}

#[test]
fn catch_uncatchable_error_never_runs_finally_or_gets_swallowed() {
    let limits = Limits {
        max_steps: 2_000,
        ..Limits::default()
    };

    // 1. PermissionDenied in catch must bypass finally { return }
    let perm_src = r#"
export function activate(context) {
  try {
    throw new Error("boom");
  } catch (e) {
    context.commands.run("bookmark.add");
  } finally {
    context.ui.toast("should-not-run");
    return;
  }
}
"#;
    let m1 = CompiledModule::compile(perm_src, &limits).unwrap();
    let mut host = TestHost {
        deny_commands: true,
        ..TestHost::new()
    };
    let mut inst1 = ScriptInstance::new(&m1, limits, &mut host).unwrap();
    let err1 = inst1.activate(&mut host).unwrap_err();
    assert!(matches!(
        err1,
        ScriptError::Host(HostError::PermissionDenied(_))
    ));
    assert!(host.toasts.is_empty());

    // 2. ForbiddenProperty in catch must bypass finally { return }
    let proto_src = r#"
export function run(iris) {
  try {
    throw 1;
  } catch {
    const k = "__pro" + "to__";
    return ({})[k];
  } finally {
    iris.ui.toast("should-not-run");
    return;
  }
}
"#;
    let m2 = CompiledModule::compile(proto_src, &limits).unwrap();
    let mut host2 = TestHost::new();
    let mut inst2 = ScriptInstance::new(&m2, limits, &mut host2).unwrap();
    assert!(matches!(
        inst2.run(&mut host2),
        Err(ScriptError::ForbiddenProperty { .. })
    ));
    assert!(host2.toasts.is_empty());

    // 3. StepLimitExceeded in catch must bypass finally { return }
    let loop_src = r#"
export function run(iris) {
  try {
    throw 1;
  } catch {
    while (true) {}
  } finally {
    iris.ui.toast("should-not-run");
    return;
  }
}
"#;
    let m3 = CompiledModule::compile(loop_src, &limits).unwrap();
    let mut host3 = TestHost::new();
    let mut inst3 = ScriptInstance::new(&m3, limits, &mut host3).unwrap();
    assert_eq!(
        inst3.run(&mut host3),
        Err(ScriptError::StepLimitExceeded { limit: 2_000 })
    );
    assert!(host3.toasts.is_empty());
}

#[test]
fn ui_toggle_emits_canonical_toggle_role_and_callback() {
    let src = r#"
export function panel(ui, iris) {
  const muted = iris.state.media.get("muted", false);
  return createElement(ui.Toggle, {
    id: "mute",
    label: "Mute audio",
    value: muted,
    onChange: () => {
      const next = iris.state.media.update("muted", false, (v) => !v);
      iris.ui.toast(`muted:${next}`);
    },
  });
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();

    let controls = inst.render_panel(&mut host).unwrap();
    assert_eq!(controls.len(), 1);
    assert_eq!(controls[0].id, "mute");
    assert_eq!(controls[0].label, "Mute audio");
    assert_eq!(controls[0].role, "toggle");
    assert_eq!(controls[0].value.as_deref(), Some("false"));
    let ControlAction::Callback(cb) = controls[0].action else {
        panic!("expected callback action on ui.Toggle");
    };
    inst.invoke_callback(cb, &mut host).unwrap();
    assert_eq!(host.toasts, vec!["muted:true"]);
    assert_eq!(host.media_state.get("muted"), Some(&json!(true)));
}

#[test]
fn tight_loops_reclaim_unescaped_envs_without_heap_leak() {
    let short_timeout = Limits {
        max_steps: u64::MAX,
        max_heap_bytes: 16 * 1024,
        timeout: Duration::from_millis(5),
        ..Limits::default()
    };

    for src in [
        "export function run() { while (true) {} }",
        "export function run() { while (true) { let x = 1; const y = x + 1; } }",
        "function bump(v) { let n = v + 1; return n; } export function run() { let a = 0; while (true) { a = bump(a); } }",
        "export function run() { while (true) { switch (1) { case 1: { let x = 1; break; } } } }",
    ] {
        let module = CompiledModule::compile(src, &short_timeout).unwrap();
        let mut host = TestHost::new();
        let mut inst = ScriptInstance::new(&module, short_timeout, &mut host).unwrap();
        assert_eq!(
            inst.run(&mut host),
            Err(ScriptError::Timeout {
                limit: Duration::from_millis(5)
            }),
            "unexpected result for `{src}`"
        );
    }

    // High-iteration loop with lexical `for-let`, block `let`, `try/catch/finally`, and `for-of`
    // must complete cleanly under a tight 16 KiB heap cap when no closures escape.
    let counting_src = r#"
export function run(iris) {
  let acc = 0;
  for (let i = 0; i < 20000; i++) {
    let delta = i & 3;
    acc += delta;
  }
  for (let i = 0; i < 1000; i++) {
    try {
      let x = i;
      throw x;
    } catch (e) {
      let y = e & 1;
      acc += y;
    } finally {
      let z = 1;
      acc += z;
    }
  }
  const items = [1, 2, 3, 4];
  for (let r = 0; r < 500; r++) {
    for (const v of items) {
      let doubled = v * 2;
      acc += doubled;
    }
  }
  iris.state.media.set("acc", acc);
}
"#;
    let tight_limits = Limits {
        max_steps: 2_000_000,
        max_heap_bytes: 16 * 1024,
        timeout: Duration::from_secs(5),
        ..Limits::default()
    };
    let module = CompiledModule::compile(counting_src, &tight_limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, tight_limits, &mut host).unwrap();
    inst.run(&mut host).unwrap();
    // 20000 * avg(0,1,2,3)=30000 + 500 (odd catches) + 1000 (finally) + 500 * 20 (for-of) = 41500
    assert_eq!(host.media_state.get("acc"), Some(&json!(41_500)));
}

#[test]
fn escaped_closures_preserve_per_iteration_envs_and_still_enforce_heap_limit() {
    let semantics_src = r#"
export function run(iris) {
  const bodyFns = [];
  for (let i = 0; i < 5; i++) {
    const scaled = i * 10;
    if (i === 1 || i === 3) {
      bodyFns.push(() => i + scaled);
    }
  }

  const nestedFns = [];
  for (let i = 0; i < 3; i++) {
    for (let j = 0; j < 3; j++) {
      if (j === 1) {
        nestedFns.push(() => i * 10 + j);
      }
    }
  }

  const condFns = [];
  for (let i = 0; (condFns.push(() => i), i < 3); i++) {}

  const updateFns = [];
  for (let i = 0; i < 3; updateFns.push(() => i), i++) {}

  const forOfFns = [];
  for (const v of [7, 8, 9]) {
    if (v !== 8) {
      forOfFns.push(() => v);
    }
  }

  iris.state.media.set("results", {
    body: bodyFns.map(f => f()),
    nested: nestedFns.map(f => f()),
    cond: condFns.map(f => f()),
    update: updateFns.map(f => f()),
    forOf: forOfFns.map(f => f()),
  });
}
"#;
    let limits = Limits::default();
    let module = CompiledModule::compile(semantics_src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    inst.run(&mut host).unwrap();
    assert_eq!(
        host.media_state.get("results"),
        Some(&json!({
            "body": [11, 33],
            "nested": [1, 11, 21],
            "cond": [0, 1, 2, 3],
            "update": [1, 2, 3],
            "forOf": [7, 9],
        }))
    );

    // Genuinely escaping closures retain their per-iteration environments and must still
    // trigger HeapLimitExceeded when heap budget is exhausted.
    let leak_closures_src = r#"
export function run() {
  const fns = [];
  for (let i = 0; i < 500; i++) {
    fns.push(() => i);
  }
  return fns.length;
}
"#;
    let tight = Limits {
        max_heap_bytes: 16 * 1024,
        ..Limits::default()
    };
    let m2 = CompiledModule::compile(leak_closures_src, &tight).unwrap();
    let mut inst2 = ScriptInstance::new(&m2, tight, &mut host).unwrap();
    assert_eq!(
        inst2.run(&mut host),
        Err(ScriptError::HeapLimitExceeded { limit: 16 * 1024 })
    );
}

#[test]
#[ignore = "perf benchmark: run with --ignored --nocapture"]
fn perf_bench_iris_script() {
    use std::time::Instant;

    // 1. Compile (lex + parse + validate) a realistic ~35KB JSX/ES script x 20
    let mut big_src = String::with_capacity(40_000);
    for i in 0..40 {
        big_src.push_str(&format!(
            r#"
function Row{i}({{ id, label, count, onClick }}) {{
  const title = `Item ${{id}}: ${{label}} (${{count}})`;
  const clean = title.trim().replace(/\s+/g, " ");
  return createElement("button", {{ id: `row-{i}-${{id}}`, label: clean, onClick }});
}}
"#
        ));
    }
    big_src.push_str(
        r#"
export function panel(ui, iris) {
  const n = iris.state.media.get("n", 0);
  const items = [0, 1, 2, 3, 4, 5, 6, 7];
  return createElement(
    ui.Section,
    { title: "Bench" },
    items.map((x) => createElement(Row0, { id: x, label: "Item", count: n + x, onClick: () => iris.ui.toast(`t${x}`) }))
  );
}
"#,
    );
    let limits = Limits::default();
    let t0 = Instant::now();
    for _ in 0..20 {
        let m = CompiledModule::compile(&big_src, &limits).unwrap();
        std::hint::black_box(m);
    }
    let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. Interpreter hot loop + object/array/closure/regex literal eval
    let loop_src = r#"
function stepObj(o, i) {
  o.x = (o.x + i) & 65535;
  o.y = o.x ^ (i * 3);
  return o.x + o.y;
}
export function run(iris) {
  const o = { x: 1, y: 2, tag: "bench" };
  let acc = 0;
  for (let i = 0; i < 4000; i++) {
    acc += stepObj(o, i);
  }
  const arr = [];
  for (let i = 0; i < 300; i++) arr.push(i);
  const sum = arr
    .map((v) => v * 2 + 1)
    .filter((v) => (v & 3) === 1)
    .reduce((a, b) => a + b, 0);
  let reHits = 0;
  for (let i = 0; i < 300; i++) {
    if (/^item-\d+$/.test(`item-${i}`)) reHits++;
  }
  iris.state.media.set("res", acc + sum + reHits);
}
"#;
    let loop_limits = Limits {
        max_steps: 2_000_000,
        timeout: Duration::from_secs(30),
        ..Limits::default()
    };
    let loop_mod = CompiledModule::compile(loop_src, &loop_limits).unwrap();
    let mut host = TestHost::new();
    let mut loop_inst = ScriptInstance::new(&loop_mod, loop_limits, &mut host).unwrap();
    let t1 = Instant::now();
    loop_inst.run(&mut host).unwrap();
    let eval_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // 3. Regex SRT split + unanchored miss on realistic large SRT (400 blocks, ~24KB)
    let mut srt = String::with_capacity(28_000);
    for i in 1..=400 {
        srt.push_str(&format!(
            "{i}\r\n00:01:{:02},000 --> 00:01:{:02},500\r\nSubtitle line {i} with sample text.\r\n\r\n",
            i % 60,
            (i + 1) % 60
        ));
    }
    let srt_src = r#"
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 256 * 1024 });
  const blocks = text.trim().split(/\r?\n[ \t]*\r?\n+/).filter(Boolean);
  const miss = /NOMATCH_TOKEN_XYZ/.test(text);
  return { title: miss ? "hit" : "ok", blocks: blocks.map((b) => ({ kind: "text", text: b })) };
}
"#;
    let srt_limits = Limits {
        max_steps: 5_000_000,
        max_heap_bytes: 16 * 1024 * 1024,
        timeout: Duration::from_secs(30),
        ..Limits::default()
    };
    let srt_mod = CompiledModule::compile(srt_src, &srt_limits).unwrap();
    let mut srt_host = TestHost::with_text(srt);
    let mut srt_inst = ScriptInstance::new(&srt_mod, srt_limits, &mut srt_host).unwrap();
    let t2 = Instant::now();
    let srt_out = srt_inst.open_viewer(&mut srt_host).unwrap();
    let regex_srt_ms = t2.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(srt_out.blocks.len(), 400);

    // 4. String indexing & slicing ops on 8KB ASCII string
    let str_src = r#"
export function run(iris) {
  const s = "abcdefghij0123456789".repeat(400);
  let acc = 0;
  for (let i = 0; i < 300; i++) {
    acc += s.length;
    acc += s.charCodeAt(i * 17);
    acc += s[i * 19].length;
    acc += s.slice(i * 10, i * 10 + 32).length;
    acc += s.substring(i * 10, i * 10 + 16).length;
    acc += s.indexOf("56789", i * 5);
  }
  iris.state.media.set("s", acc);
}
"#;
    let str_mod = CompiledModule::compile(str_src, &loop_limits).unwrap();
    let mut str_inst = ScriptInstance::new(&str_mod, loop_limits, &mut host).unwrap();
    let t3 = Instant::now();
    str_inst.run(&mut host).unwrap();
    let string_ops_ms = t3.elapsed().as_secs_f64() * 1000.0;

    // 5. Repeated JSX panel render + JSON roundtrip + callback (100 renders of 25 controls)
    let panel_src = r#"
export function panel(ui, iris) {
  const n = iris.state.media.get("n", 0);
  const meta = JSON.parse(JSON.stringify({ n, tags: ["a", "b", "c", "d"], active: true }));
  const items = [];
  for (let i = 0; i < 25; i++) {
    items.push(createElement(ui.Button, {
      id: `btn-${i}`,
      label: `Action ${i} (${meta.n})`,
      description: `Run item ${i}`,
      onClick: () => iris.state.media.update("n", 0, (v) => v + 1),
    }));
  }
  return createElement(ui.Section, { title: "Bench Panel" }, items);
}
"#;
    let panel_mod = CompiledModule::compile(panel_src, &limits).unwrap();
    let mut panel_host = TestHost::new();
    let mut panel_inst = ScriptInstance::new(&panel_mod, limits, &mut panel_host).unwrap();
    let t4 = Instant::now();
    for _ in 0..100 {
        let out = panel_inst.render_panel_output(&mut panel_host).unwrap();
        assert_eq!(out.controls.len(), 25);
        if let ControlAction::Callback(cb) = out.controls[0].action {
            panel_inst.invoke_callback(cb, &mut panel_host).unwrap();
        }
    }
    let panel_json_ms = t4.elapsed().as_secs_f64() * 1000.0;

    // 6-9. Heavy string, incremental `+=`, and JSON roundtrip benchmarks
    let heavy_limits = Limits {
        max_steps: 10_000_000,
        max_heap_bytes: 128 * 1024 * 1024,
        timeout: Duration::from_secs(60),
        ..Limits::default()
    };
    let mut bench_run = |src: &str, run_limits: Limits| -> f64 {
        let m = CompiledModule::compile(src, &heavy_limits).unwrap();
        let mut inst = ScriptInstance::new(&m, run_limits, &mut host).unwrap();
        let t = Instant::now();
        inst.run(&mut host).unwrap();
        t.elapsed().as_secs_f64() * 1000.0
    };
    let ascii_64kb_ms = bench_run(
        r#"export function run(iris) {
          const s = "abcdefghij0123456789klmnopqrst01".repeat(2048);
          let acc = 0;
          for (let i = 0; i < 4000; i++) {
            const pos = (i * 15) & 65503;
            acc += s.length + s.charCodeAt(pos) + s[pos].length + s.slice(pos, pos + 16).length;
          }
          iris.state.media.set("a64", acc);
        }"#,
        heavy_limits,
    );
    let unicode_32kb_ms = bench_run(
        r#"export function run(iris) {
          const s = "字幕😀测试Line".repeat(1600);
          let acc = 0;
          for (let i = 0; i < 1500; i++) {
            const pos = i * 10;
            acc += s.length + s.charCodeAt(pos) + s.slice(pos, pos + 12).length;
          }
          iris.state.media.set("u32", acc);
        }"#,
        heavy_limits,
    );
    let concat_3k_ms = bench_run(
        r#"export function run(iris) {
          let out = "";
          for (let i = 0; i < 3000; i++) { out += "segment-entry-" + i + "\n"; }
          iris.state.media.set("cat", out.length);
        }"#,
        Limits::default(),
    );
    let json_rt_ms = bench_run(
        r#"const PAYLOAD = [];
        for (let i = 0; i < 150; i++) {
          PAYLOAD.push({ id: "ch-" + i, title: "Chapter " + i, start: i * 1500, active: (i & 1) === 0 });
        }
        export function run(iris) {
          let total = 0;
          for (let r = 0; r < 40; r++) { total += JSON.parse(JSON.stringify(PAYLOAD)).length; }
          iris.state.media.set("json_rt", total);
        }"#,
        heavy_limits,
    );

    eprintln!(
        "BENCH iris-script: compile_35kb_x20={compile_ms:.2}ms eval_loop={eval_ms:.2}ms regex_srt_400={regex_srt_ms:.2}ms string_ops_8kb={string_ops_ms:.2}ms panel_jsx_json_x100={panel_json_ms:.2}ms ascii_64kb_x4k={ascii_64kb_ms:.2}ms unicode_32kb_x1500={unicode_32kb_ms:.2}ms concat_3k={concat_3k_ms:.2}ms json_rt_150_x40={json_rt_ms:.2}ms"
    );
}

#[test]
fn regression_edge_cases_and_security_fixes() {
    let src = r#"
const shadowed = "outer";
function testVarHoist() {
  const before = typeof innerVar;
  if (false) {
    var innerVar = 42;
  }
  var shadowed = "inner";
  return [before, innerVar === undefined, shadowed];
}

function testFinallyPreservesOuterThrow() {
  let caught = "none";
  try {
    try {
      throw new Error("outer-err");
    } finally {
      try {
        throw new Error("inner-err");
      } catch (_e) {}
    }
  } catch (e) {
    caught = e.message;
  }
  return caught;
}

export function run(iris) {
  // 1. Optional call preserves `this` receiver
  const obj = { tag: "ok", getTag() { return this.tag; } };
  const optThis = [
    obj.getTag?.(),
    obj.missing?.(),
    "abc".toUpperCase?.(),
    [1, 2, 3].join?.("-"),
  ];

  // 2. var hoisting shadows outer const & hoists from unexecuted blocks
  const varHoist = testVarHoist();

  // 3. pending_throw preserved across finally with nested try/catch
  const finallyErr = testFinallyPreservesOuterThrow();

  // 4. JSON.stringify(2**63) must not saturate to i64::MAX
  const bigJson = JSON.stringify(9223372036854775808);

  // 5. Number.prototype.toPrecision & format_int_radix edge cases
  const numFmt = [
    (123.456).toPrecision(2),
    (123.456).toPrecision(4),
    (0.0012345).toPrecision(2),
    (0).toPrecision(3),
    (-255).toString(16),
    (1e40).toString(16) !== "7fffffffffffffffffffffffffffffff",
  ];

  // 6. String/Array lastIndexOf 2nd arg (incl. mid-surrogate UTF-16 & repeat emoji) + charAt/charCodeAt/repeat
  const strArr = [
    "banana".lastIndexOf("a", 3),
    "banana".lastIndexOf("a", 2),
    "banana".lastIndexOf("a", -5),
    "banana".lastIndexOf("", 2),
    "😀a".lastIndexOf("a", 1),
    "😀a".lastIndexOf("a", 2),
    "😀a".lastIndexOf("", 1),
    "😀a".lastIndexOf("😀", 1),
    "😀x😀".lastIndexOf("😀", 2),
    [1, 2, 1, 2].lastIndexOf(2, 2),
    [1, 2, 1, 2].lastIndexOf(2, -2),
    [1, 2, 1, 2].lastIndexOf(1, -10),
    "abc".charAt(NaN),
    "abc".charAt(-0.5),
    "abc".charCodeAt(NaN),
    "abc".charCodeAt(-0.5),
    "abc".charAt(-1),
    Number.isNaN("abc".charCodeAt(-1)),
    "".repeat(1e20),
  ];

  // 7. Regex case-insensitive range across Z..a, Unicode /i Kelvin & Long S, & sticky flag `y`
  const stickyRe = /foo/y;
  const stickyCtor = new RegExp("foo", "y");
  const regexRes = [
    /[A-z]/i.test("_"),
    /[Z-a]/i.test("z"),
    /[Z-a]/i.test("A"),
    /k/i.test("\u212A"),
    /[a-z]/i.test("\u212A"),
    /s/i.test("\u017F"),
    /[A-Z]/i.test("\u017F"),
    stickyRe.sticky,
    stickyCtor.sticky,
    stickyRe.test("barfoo"),
    stickyRe.test("foobar"),
  ];

  // 8. Template literal with actual CR+LF+LF bytes preserves both newlines
  const tpl = `a__CRLF_LF__b`;

  iris.state.media.set("out", {
    optThis,
    varHoist,
    shadowed,
    finallyErr,
    bigJsonNotMax: bigJson !== "9223372036854775807",
    numFmt,
    strArr,
    regexRes,
    tplLen: tpl.length,
    tplExact: tpl === "a\n\nb",
  });
}
"#;
    let src = src.replace("__CRLF_LF__", "\r\n\n");
    let limits = Limits::default();
    let module = CompiledModule::compile(&src, &limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&module, limits, &mut host).unwrap();
    inst.run(&mut host).unwrap();
    assert_eq!(
        host.media_state.get("out"),
        Some(&json!({
            "optThis": ["ok", null, "ABC", "1-2-3"],
            "varHoist": ["undefined", true, "inner"],
            "shadowed": "outer",
            "finallyErr": "outer-err",
            "bigJsonNotMax": true,
            "numFmt": ["1.2e+2", "123.5", "0.0012", "0.00", "-ff", true],
            "strArr": [3, 1, -1, 2, -1, 2, 1, 0, 0, 1, 1, -1, "a", "a", 97, 97, "", true, ""],
            "regexRes": [true, true, true, true, true, true, true, true, true, false, true],
            "tplLen": 4,
            "tplExact": true,
        }))
    );

    // 9. Lexer unterminated unicode brace escape at EOF fails cleanly
    assert!(matches!(
        CompiledModule::compile("const s = \"\\u{41", &limits),
        Err(ScriptError::Syntax { .. })
    ));

    // 10. Computed static template forbidden property key rejected at compile time
    assert!(matches!(
        CompiledModule::compile(
            "export function run() { return { [`__proto__`]: 1 }; }",
            &limits
        ),
        Err(ScriptError::ForbiddenProperty { .. })
    ));

    let tight_str = Limits {
        max_string_bytes: 32,
        ..Limits::default()
    };
    for s in [
        r#"export function run() { return "aaaaaaaaaa".replaceAll("a", "12345"); }"#,
        r#"export function run() { return "a".padStart(1000, "x"); }"#,
        r#"export function run() { return "a".padEnd(15, "你"); }"#,
        r#"export function run() { return Object.fromEntries([["k".repeat(30) + "zzzz", 1]]); }"#,
    ] {
        assert_eq!(
            run_with(s, tight_str, &mut host),
            Err(ScriptError::StringLimitExceeded { limit: 32 }),
            "{s}"
        );
    }

    let tight_col = Limits {
        max_collection_len: 20,
        ..Limits::default()
    };
    let viewer_mod = CompiledModule::compile(
        r#"export function open() { const blocks = []; for (let i = 0; i < 20; i++) blocks.push({ kind: "text", text: String(i) }); return { title: "v", body: "hi", blocks }; }"#,
        &tight_col,
    )
    .unwrap();
    assert_eq!(
        ScriptInstance::new(&viewer_mod, tight_col, &mut host)
            .unwrap()
            .open_viewer(&mut host),
        Err(ScriptError::CollectionLimitExceeded { limit: 20 })
    );

    run_with(
        r#"export function run(iris) {
          const ctx = { bias: 10 }, mapped = [1, 2, 3].map(function (x) { return x + this.bias; }, ctx);
          const splitSticky = "ba".split(/a/y), hypotVal = Math.hypot(1e200, 1e200);
          const redos = /^(a+)+$/.test("a".repeat(60) + "!");
          let arrowNewThrew = false;
          try { new (() => {})(); } catch (_e) { arrowNewThrew = true; }
          iris.state.media.set("w3", { mapped, splitSticky, hypotFinite: Number.isFinite(hypotVal) && hypotVal > 1.4e200, redos, arrowNewThrew });
        }"#,
        limits,
        &mut host,
    )
    .unwrap();
    assert_eq!(
        host.media_state.get("w3"),
        Some(&json!({
            "mapped": [11, 12, 13],
            "splitSticky": ["b", ""],
            "hypotFinite": true,
            "redos": false,
            "arrowNewThrew": true,
        }))
    );

    assert_eq!(
        run_with(
            r#"export function run() { return [..."abcdefghijklmnopqrstu"]; }"#,
            tight_col,
            &mut host
        ),
        Err(ScriptError::CollectionLimitExceeded { limit: 20 })
    );

    run_with(
        r#"export function run(iris) {
          const o = { k0:0, k1:1, k2:2, k3:3, k4:4, k5:5, k6:6, k7:7, k8:8, k9:9, k10:10, k11:11, k12:12, k13:13, k14:14, k15:15, k16:16, k17:17, k18:18, k19:19, k0:99 };
          const f = Object.fromEntries([["x", 1], ["y", 2], ["x", 7]]);
          iris.state.media.set("dup", { k0: o.k0, len: Object.keys(o).length, fx: f.x });
        }"#,
        tight_col,
        &mut host,
    )
    .unwrap();
    assert_eq!(
        host.media_state.get("dup"),
        Some(&json!({ "k0": 99, "len": 20, "fx": 7 }))
    );

    // 14. Wave 3 Pass 2: arrow parser backtracking DoS, Array.fill(start > end) panic,
    //     string index usize::MAX overflow, canonical array indices, .at(Infinity),
    //     Array.from thisArg, repeat(-0.5), Array(2**32), UTF-16 string comparison.
    let nested_assign = format!(
        "export function run() {{ let a = 0; return {}; }}",
        "(a=".repeat(21) + "1" + &")".repeat(21)
    );
    let t0 = std::time::Instant::now();
    let backtrack_mod = CompiledModule::compile(&nested_assign, &limits).unwrap();
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(250),
        "arrow lookahead backtracking must stay polynomial, took {:?}",
        t0.elapsed()
    );
    let mut bt_inst = ScriptInstance::new(&backtrack_mod, limits, &mut host).unwrap();
    bt_inst.run(&mut host).unwrap();

    let p2_mod = CompiledModule::compile(
        r#"
export function run(iris) {
  const filled = [1, 2, 3].fill(9, 2, 1);
  const maxIdx = "abc"["18446744073709551615"];
  const bigCharAt = "abc".charAt(1e30);
  const arr = [10, 20];
  const plusZeroGet = arr["+0"];
  const leadingZeroGet = arr["00"];
  const plusZeroIn = "+0" in arr;
  const plusZeroHasOwn = Object.hasOwn(arr, "+0");
  const atInfArr = arr.at(Infinity);
  const atInfStr = "abc".at(Infinity);
  const fromCtx = Array.from([1, 2], function (x) { return x + this.bias; }, { bias: 5 });
  const negHalfRepeat = "a".repeat(-0.5);
  let hugeArrayThrew = false;
  try {
    Array(4294967296);
  } catch (_e) {
    hugeArrayThrew = true;
  }
  const utf16Cmp = "\u{10000}" < "\u{FFFF}";
  iris.state.media.set("p2", {
    filled,
    maxIdxUndef: maxIdx === undefined,
    bigCharAt,
    plusZeroUndef: plusZeroGet === undefined,
    leadingZeroUndef: leadingZeroGet === undefined,
    plusZeroIn,
    plusZeroHasOwn,
    atInfArrUndef: atInfArr === undefined,
    atInfStrUndef: atInfStr === undefined,
    fromCtx,
    negHalfRepeat,
    hugeArrayThrew,
    utf16Cmp,
  });
}
"#,
        &limits,
    )
    .unwrap();
    let mut p2_inst = ScriptInstance::new(&p2_mod, limits, &mut host).unwrap();
    p2_inst.run(&mut host).unwrap();
    assert_eq!(
        host.media_state.get("p2"),
        Some(&json!({
            "filled": [1, 2, 3],
            "maxIdxUndef": true,
            "bigCharAt": "",
            "plusZeroUndef": true,
            "leadingZeroUndef": true,
            "plusZeroIn": false,
            "plusZeroHasOwn": false,
            "atInfArrUndef": true,
            "atInfStrUndef": true,
            "fromCtx": [6, 7],
            "negHalfRepeat": "",
            "hugeArrayThrew": true,
            "utf16Cmp": true,
        }))
    );
}

#[test]
fn gc_counts_default_export_and_deduplicates_shared_strings() {
    let mut host = TestHost::default();
    let limits = Limits {
        max_heap_bytes: 96 * 1024,
        max_string_bytes: 64 * 1024,
        ..Limits::default()
    };
    let bypass_src = r#"export default "x".repeat(49152);
export function panel() { return { id: "btn", label: "ok" }; }
export function run() { return "y".repeat(57344).length; }"#;
    let bypass_mod = CompiledModule::compile(bypass_src, &limits).unwrap();
    let mut inst = ScriptInstance::new(&bypass_mod, limits, &mut host).unwrap();
    inst.render_panel(&mut host).unwrap();
    assert!(matches!(
        inst.run(&mut host),
        Err(ScriptError::HeapLimitExceeded { .. })
    ));

    let shared_src = r#"const SHARED = "s".repeat(16384), REFS = Array(500).fill(SHARED);
export function panel() { return { id: "btn", label: String(REFS.length) }; }"#;
    let shared_mod = CompiledModule::compile(shared_src, &limits).unwrap();
    let mut shared_inst = ScriptInstance::new(&shared_mod, limits, &mut host).unwrap();
    for _ in 0..4 {
        assert_eq!(shared_inst.render_panel(&mut host).unwrap()[0].label, "500");
    }
}

#[test]
fn array_pop_shift_splice_and_length_shrink_refund_heap_slots() {
    let mut host = TestHost::default();
    let limits = Limits {
        max_heap_bytes: 64 * 1024,
        max_steps: 400_000,
        ..Limits::default()
    };
    let src = r#"export function run(iris) {
      const a = [];
      for (let r = 0; r < 50; r++) {
        for (let i = 0; i < 64; i++) a.push(i);
        for (let i = 0; i < 16; i++) { a.pop(); a.shift(); }
        a.splice(0, 16); a.length = 0;
      }
      iris.state.media.set("len", a.length);
    }"#;
    let module = CompiledModule::compile(src, &limits).unwrap();
    ScriptInstance::new(&module, limits, &mut host)
        .unwrap()
        .run(&mut host)
        .unwrap();
    assert_eq!(host.media_state.get("len"), Some(&json!(0)));
}

#[test]
fn json_parse_streams_fuel_depth_and_collection_limits_without_intermediate_oom() {
    let mut host = TestHost::default();
    let nums: Vec<_> = (0..200).map(|i| i.to_string()).collect();
    let src = format!(
        "const RAW = {:?}; export function run() {{ return JSON.parse(RAW).length; }}",
        format!("[{}]", nums.join(","))
    );
    let tight_fuel = Limits {
        max_steps: 40,
        ..Limits::default()
    };
    let module = CompiledModule::compile(&src, &tight_fuel).unwrap();
    let mut exec = |lim| {
        ScriptInstance::new(&module, lim, &mut host)
            .unwrap()
            .run(&mut host)
    };
    assert!(matches!(
        exec(tight_fuel),
        Err(ScriptError::StepLimitExceeded { .. })
    ));
    assert!(matches!(
        exec(Limits {
            max_collection_len: 32,
            ..Limits::default()
        }),
        Err(ScriptError::CollectionLimitExceeded { .. })
    ));
}

#[test]
fn delete_operator_evaluates_side_effects_and_enforces_optional_chain_forbidden_props() {
    let mut host = TestHost::default();
    let limits = Limits::default();
    let m = CompiledModule::compile(
        r#"export function run(iris) {
          let calls = 0;
          function side() { calls += 1; return 123; }
          const obj = { a: 1, b: 2 }, nul = null;
          iris.state.media.set("del", [calls, delete side(), delete obj?.a, delete nul?.a, "a" in obj, obj.b, calls]);
        }"#,
        &limits,
    )
    .unwrap();
    ScriptInstance::new(&m, limits, &mut host)
        .unwrap()
        .run(&mut host)
        .unwrap();
    assert_eq!(
        host.media_state.get("del"),
        Some(&json!([0, true, true, true, false, 2, 1]))
    );

    let bad = CompiledModule::compile(
        r#"export function run() { const obj = { x: 1 }, k = ["__pro", "to__"].join(""); return delete obj?.[k]; }"#,
        &limits,
    )
    .unwrap();
    assert!(matches!(
        ScriptInstance::new(&bad, limits, &mut host)
            .unwrap()
            .run(&mut host),
        Err(ScriptError::ForbiddenProperty { .. })
    ));
}

#[test]
fn utf16_surrogate_starts_with_ends_with_and_empty_index_of_accuracy() {
    let mut host = TestHost::default();
    let limits = Limits::default();
    let m = CompiledModule::compile(
        r#"export function run(iris) {
          const s = "😀abc";
          iris.state.media.set("u16", [
            s.startsWith("😀", 0), s.startsWith("abc", 1), s.startsWith("abc", 2),
            "😀".endsWith("😀", 1), "😀".endsWith("😀", 2),
            "😀".indexOf("", 1), "😀".indexOf("", 5), s.slice(2, 5),
          ]);
        }"#,
        &limits,
    )
    .unwrap();
    ScriptInstance::new(&m, limits, &mut host)
        .unwrap()
        .run(&mut host)
        .unwrap();
    assert_eq!(
        host.media_state.get("u16"),
        Some(&json!([true, false, true, false, true, 1, 2, "abc"]))
    );
}

#[test]
fn lexer_rejects_trailing_ident_after_numbers_bad_separators_and_handles_ls_ps_continuations() {
    let limits = Limits::default();
    for bad in [
        "export const x = 123abc;",
        "export const x = 0x1g;",
        "export const x = 1__2;",
        "export const x = 123_;",
        "export const x = 0._5;",
    ] {
        assert!(
            matches!(
                CompiledModule::compile(bad, &limits),
                Err(ScriptError::Syntax { .. })
            ),
            "{bad}"
        );
    }
    let mut host = TestHost::default();
    let src = format!(
        "export function run(iris) {{ iris.state.media.set(\"cont\", \"ab\\{}cd\\{}ef\"); }}",
        '\u{2028}', '\u{2029}'
    );
    let m = CompiledModule::compile(&src, &limits).unwrap();
    ScriptInstance::new(&m, limits, &mut host)
        .unwrap()
        .run(&mut host)
        .unwrap();
    assert_eq!(host.media_state.get("cont"), Some(&json!("abcdef")));
}

#[test]
fn string_plus_equals_runs_under_default_4mib_heap_without_false_oom() {
    let mut host = TestHost::default();
    let limits = Limits::default();
    let m = CompiledModule::compile(
        r#"export function run(iris) { let s = ""; for (let i = 0; i < 3000; i++) s += "entry-" + i + ";"; iris.state.media.set("len", s.length); }"#,
        &limits,
    )
    .unwrap();
    ScriptInstance::new(&m, limits, &mut host)
        .unwrap()
        .run(&mut host)
        .unwrap();
    assert_eq!(host.media_state.get("len"), Some(&json!(31890)));
}

#[test]
fn failed_string_plus_equals_preserves_live_binding_across_string_and_heap_limits() {
    let mut host = TestHost::default();
    let str_lim = Limits {
        max_string_bytes: 64,
        ..Limits::default()
    };
    let m_str = CompiledModule::compile(
        r#"let buf = "seed"; buf += "-ok";
        export function run() { buf += "x".repeat(60); }
        export function panel() { return { id: "p", label: buf }; }"#,
        &str_lim,
    )
    .unwrap();
    let mut inst_str = ScriptInstance::new(&m_str, str_lim, &mut host).unwrap();
    assert_eq!(
        inst_str.run(&mut host),
        Err(ScriptError::StringLimitExceeded { limit: 64 })
    );
    assert_eq!(
        inst_str.render_panel(&mut host).unwrap()[0].label,
        "seed-ok"
    );

    let heap_lim = Limits {
        max_heap_bytes: 64 * 1024,
        max_string_bytes: 64 * 1024,
        ..Limits::default()
    };
    for src in [
        r#"let buf = "a".repeat(32768); const alias = buf;
        export function run() { buf += "b".repeat(28672); }
        export function panel() { return { id: "p", label: `${typeof buf}:${buf.length}:${buf === alias}` }; }"#,
        r#"let buf = "a".repeat(32768); buf += "!";
        export function run() { buf += "b".repeat(32000); }
        export function panel() { return { id: "p", label: `${typeof buf}:${buf.length}` }; }"#,
    ] {
        let m = CompiledModule::compile(src, &heap_lim).unwrap();
        let mut inst = ScriptInstance::new(&m, heap_lim, &mut host).unwrap();
        assert_eq!(
            inst.run(&mut host),
            Err(ScriptError::HeapLimitExceeded { limit: 64 * 1024 })
        );
        let label = &inst.render_panel(&mut host).unwrap()[0].label;
        assert!(label.starts_with("string:3276"), "got {label}");
    }
}

#[test]
fn browse_receives_only_data_and_honors_cancellation_and_close() {
    let limits = Limits::default();
    let mut host = TestHost::new();
    let module = CompiledModule::compile(
        r#"export function browse(request) {
            if (request.commands || request.readText || request.media_state || request.toast) throw "ambient host";
            return {entries: request.entries.map(item => item.id)};
        }"#,
        &limits,
    )
    .unwrap();
    assert_eq!(module.entry_exports(), &[EntryExport::Browse]);
    let mut live = ScriptInstance::new(&module, limits, &mut host).unwrap();
    let request = json!({"entries": [{"id": 1}, {"id": 2}]});
    assert_eq!(
        live.browse(&request, &mut host).unwrap(),
        json!({"entries":[1, 2]})
    );
    host.cancelled.store(true, Ordering::SeqCst);
    assert!(matches!(
        live.browse(&request, &mut host),
        Err(ScriptError::Cancelled)
    ));
    live.close();
    assert!(matches!(
        live.browse(&request, &mut host),
        Err(ScriptError::Closed)
    ));
    assert!(host.toasts.is_empty() && host.commands.is_empty() && host.media_state.is_empty());
}

#[test]
fn ui_and_viewer_extraction_enforce_cumulative_byte_budget() {
    let limits = Limits {
        max_heap_bytes: 64 * 1024,
        max_string_bytes: 16 * 1024,
        max_collection_len: 512,
        ..Limits::default()
    };
    let mut host = TestHost::new();

    // Counterexamples: single shared JsStr amplified across controls/layout/blocks/JSX text
    // stays well under 64 KiB VM heap, but would materialize 8-16 MiB without a byte budget.
    for (name, src) in [
        (
            "panel_controls",
            r#"export function panel() {
                const s = "a".repeat(16384);
                return Array(512).fill({ id: s, label: s });
            }"#,
        ),
        (
            "panel_layout",
            r#"export function panel() {
                const s = "a".repeat(16384);
                return { layout: Array(512).fill(s), controls: [] };
            }"#,
        ),
        (
            "panel_inline_jsx",
            r#"export function panel(ui) {
                const s = "a".repeat(16384);
                return Array(16).fill(createElement(ui.Text, { id: "t" }, s));
            }"#,
        ),
    ] {
        let m = CompiledModule::compile(src, &limits).unwrap();
        let mut inst = ScriptInstance::new(&m, limits, &mut host).unwrap();
        assert_eq!(
            inst.render_panel_output(&mut host),
            Err(ScriptError::HeapLimitExceeded {
                limit: limits.max_heap_bytes
            }),
            "panel amplification `{name}` must hit cumulative output byte budget"
        );
    }

    for (name, src) in [
        (
            "viewer_blocks",
            r#"export function open() {
                const s = "a".repeat(16384);
                return { blocks: Array(512).fill({ kind: "text", text: s }) };
            }"#,
        ),
        (
            "viewer_string_array",
            r#"export function open() {
                const s = "a".repeat(16384);
                return Array(512).fill(s);
            }"#,
        ),
        (
            "viewer_jsx_text",
            r#"export function open(view) {
                const s = "a".repeat(16384);
                return Array(16).fill(createElement(view.ui.Text, null, s));
            }"#,
        ),
    ] {
        let m = CompiledModule::compile(src, &limits).unwrap();
        let mut inst = ScriptInstance::new(&m, limits, &mut host).unwrap();
        assert_eq!(
            inst.open_viewer(&mut host),
            Err(ScriptError::HeapLimitExceeded {
                limit: limits.max_heap_bytes
            }),
            "viewer amplification `{name}` must hit cumulative output byte budget"
        );
    }

    // Normal control: modest panel & viewer outputs succeed under the same tight 64 KiB budget.
    let ok_panel_src = r#"export function panel(ui) {
        return {
            title: "Normal Panel",
            layout: ["status", "act"],
            controls: [
                createElement(ui.Text, { id: "status" }, "Ready"),
                createElement(ui.Button, { id: "act", label: "Mark", command: "bookmark.add" }),
            ],
        };
    }"#;
    let ok_panel_mod = CompiledModule::compile(ok_panel_src, &limits).unwrap();
    let mut ok_panel_inst = ScriptInstance::new(&ok_panel_mod, limits, &mut host).unwrap();
    let panel_out = ok_panel_inst.render_panel_output(&mut host).unwrap();
    assert_eq!(panel_out.title.as_deref(), Some("Normal Panel"));
    assert_eq!(panel_out.controls.len(), 2);

    let ok_viewer_src = r#"export function open() {
        return {
            title: "Notes",
            blocks: [
                { kind: "text", text: "Line one" },
                { kind: "text", text: "Line two" },
            ],
        };
    }"#;
    let ok_viewer_mod = CompiledModule::compile(ok_viewer_src, &limits).unwrap();
    let mut ok_viewer_inst = ScriptInstance::new(&ok_viewer_mod, limits, &mut host).unwrap();
    let viewer_out = ok_viewer_inst.open_viewer(&mut host).unwrap();
    assert_eq!(viewer_out.blocks.len(), 2);
}

#[test]
fn array_sort_charges_auxiliary_buffers_and_writeback_delta_preventing_heap_arbitrage() {
    // 1. Comparator shrink arbitrage: shrinking `a.length = 0` inside sort comparator
    //    must not refund slots that `Array.prototype.sort` then writes back uncharged.
    let shrink_limits = Limits {
        max_heap_bytes: 32 * 1024,
        max_steps: 200_000,
        ..Limits::default()
    };
    let shrink_src = r#"export function run() {
        const a = Array(64);
        for (let i = 0; i < 64; i++) a[i] = 64 - i;
        const bag = [];
        for (let r = 0; r < 60; r++) {
            a.sort(() => { a.length = 0; return 0; });
            bag.push({ x: r, y: r + 1, z: r + 2, w: r + 3 });
        }
        return bag.length;
    }"#;
    let m = CompiledModule::compile(shrink_src, &shrink_limits).unwrap();
    let mut host = TestHost::new();
    let mut inst = ScriptInstance::new(&m, shrink_limits, &mut host).unwrap();
    assert_eq!(
        inst.run(&mut host),
        Err(ScriptError::HeapLimitExceeded {
            limit: shrink_limits.max_heap_bytes
        }),
        "Array.prototype.sort comparator shrink must not allow heap budget arbitrage"
    );

    // 2. Recursive sort uncharged auxiliary buffer amplification must hit max_heap_bytes.
    let rec_limits = Limits {
        max_heap_bytes: 256 * 1024,
        max_collection_len: 4096,
        ..Limits::default()
    };
    let rec_src = r#"export function run() {
        const a = Array(1024);
        for (let i = 0; i < 1024; i++) a[i] = 1024 - i;
        let depth = 0;
        function cmp() {
            if (depth < 16) {
                depth++;
                a.sort(cmp);
            }
            return 0;
        }
        a.sort(cmp);
    }"#;
    let m2 = CompiledModule::compile(rec_src, &rec_limits).unwrap();
    let mut inst2 = ScriptInstance::new(&m2, rec_limits, &mut host).unwrap();
    assert_eq!(
        inst2.run(&mut host),
        Err(ScriptError::HeapLimitExceeded {
            limit: rec_limits.max_heap_bytes
        }),
        "nested Array.prototype.sort auxiliary buffers must be charged against max_heap_bytes"
    );

    // 3. Normal controls: sorting works and unwinding from a thrown comparator refunds aux buffers.
    let ctrl_limits = Limits {
        max_heap_bytes: 48 * 1024,
        ..Limits::default()
    };
    let ctrl_src = r#"export function run(iris) {
        const a = [3, 1, 4, 1, 5, 9, 2];
        for (let i = 0; i < 40; i++) {
            try {
                a.sort(() => { throw new Error("abort"); });
            } catch (_) {}
        }
        a.sort((x, y) => x - y);
        iris.ui.toast(a.join(","));
    }"#;
    let m3 = CompiledModule::compile(ctrl_src, &ctrl_limits).unwrap();
    let mut inst3 = ScriptInstance::new(&m3, ctrl_limits, &mut host).unwrap();
    inst3.run(&mut host).unwrap();
    assert_eq!(
        host.toasts.last().map(String::as_str),
        Some("1,1,2,3,4,5,9")
    );
}
