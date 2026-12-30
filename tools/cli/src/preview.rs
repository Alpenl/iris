//! Offline declarative preview and real sandboxed script `dev`/`test` sessions.
//! Only complete, validated revisions replace the active instance. Failed edits
//! or privilege expansions keep the last valid running instance alive.
use crate::{
    Diagnostic, MANIFEST, Mode, PLUGIN_API_VERSION, archive,
    author::{PreparedScript, Source},
    deno::{Deno, Failure},
    input::{self, Template},
    package::{self, Display, SCRIPT_ENTRY},
    reference::{self, Landing},
    sandbox::{self, LiveScript, RuntimeSnapshot},
    screen::{self, Screen},
    session::{Options, Session},
};
use iris_api::v2::MESSAGE_LIMIT;
use serde_json::{Value, json};
use std::io::{self, Write};

struct Frame {
    kind: Template,
    data: Vec<u8>,
    script_source: Option<String>,
    scope: &'static str,
    screen: Screen,
    archive: Option<Value>,
    runtime: Option<RuntimeSnapshot>,
    /// Live sandboxed instance kept open across rejected reloads; dropped on replace/stop.
    live: Option<LiveScript>,
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.data == other.data
            && self.script_source == other.script_source
            && self.scope == other.scope
            && self.screen == other.screen
            && self.archive == other.archive
            && self.runtime == other.runtime
    }
}

type Prepared = Result<PreparedScript, Diagnostic>;

struct LastBuild {
    kind: Template,
    data: Vec<u8>,
    result: Result<(&'static str, Value, String), Diagnostic>,
}

fn prepare_script_source(source: &Source, data: &[u8], options: &Options) -> Prepared {
    if options.deno.is_none() && source.kind.requires_pins() {
        return Err(Failure::Untrusted.into());
    }
    let tool = options
        .deno
        .as_ref()
        .map(|exe| Deno::open_bounded(exe, &source.root, source.kind, options.deadline.clone()))
        .transpose()?;
    source.prepare_script(data, tool.as_ref())
}

fn changed(file: &str) -> Diagnostic {
    Diagnostic::new(
        file,
        "source",
        "IRIS-PLUGIN-004",
        "input changed during validation",
        "Wait until the editor finishes saving. The next poll checks the complete revision.",
    )
}

fn expect_position(screen: &Screen, expected: Option<f64>, file: &str) -> Result<(), Diagnostic> {
    if let Some(expected) = expected
        && screen
            .sample_seek_target_seconds
            .is_none_or(|target| (target - expected).abs() > 1e-9)
    {
        return Err(Diagnostic::new(
            file,
            "preset.playback.seek_step",
            "IRIS-PLUGIN-003",
            "unexpected preview seek position",
            "Check dev's sample_seek_target_seconds with the same reference and compare the step in seconds.",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_script_frame(
    file: &str,
    kind: Template,
    data: Vec<u8>,
    scope: &'static str,
    wire: &Value,
    js_source: String,
    archive: Option<Value>,
    sample: Landing,
    options: &Options,
    last: Option<&Frame>,
) -> Result<Frame, Diagnostic> {
    let perms = screen::preview_permissions(wire)?;
    // Enforce plugin identity and privilege-expansion guard BEFORE starting a new instance,
    // ensuring the previous live ScriptInstance stays intact on rejection.
    if let Some(previous) = last {
        if kind != previous.kind {
            return Err(Diagnostic::new(
                file,
                "entry",
                "IRIS-PLUGIN-001",
                "project entry changed",
                "Start a separate dev session for a different source type.",
            ));
        }
        let mut probe = Screen::from_script(wire, perms.clone(), None, None, sample);
        probe.inherit(&previous.screen)?;
    }

    // Fast path when polling an unchanged valid script during --watch: keep existing live instance.
    if let Some(previous) = last
        && previous.kind == kind
        && previous.data == data
        && previous.script_source.as_deref() == Some(js_source.as_str())
        && previous.scope == scope
        && previous.archive == archive
        && previous.live.is_some()
    {
        return Ok(Frame {
            kind,
            data,
            script_source: Some(js_source),
            scope,
            screen: previous.screen.clone(),
            archive,
            runtime: previous.runtime.clone(),
            // Session::update sees candidate == previous and drops candidate, keeping previous.live open.
            live: None,
        });
    }

    let declared = sandbox::declared_capabilities(wire);
    let grants = match &options.grants {
        Some(requested) => {
            if !requested.is_subset(&declared) {
                return Err(Diagnostic::new(
                    file,
                    "permissions",
                    "IRIS-PLUGIN-001",
                    "cannot grant a permission not declared by the manifest",
                    "Pass only capabilities declared in the plugin manifest's permissions list.",
                ));
            }
            requested.clone()
        }
        None => declared,
    };
    let live = LiveScript::start(
        file,
        wire,
        &js_source,
        grants,
        &options.invocations,
        Some(options.deadline.clone()),
    )?;
    let mut screen = Screen::from_script(wire, perms, live.panel(), live.viewer(), sample);
    if let Some(previous) = last {
        screen.inherit(&previous.screen)?;
    }
    let runtime = live.snapshot();
    Ok(Frame {
        kind,
        data,
        script_source: Some(js_source),
        scope,
        screen,
        archive,
        runtime: Some(runtime),
        live: Some(live),
    })
}

fn prepare(
    options: &Options,
    last: Option<&Frame>,
    cache: &mut Option<LastBuild>,
) -> Result<Frame, Diagnostic> {
    let sample = options
        .reference
        .as_deref()
        .map(reference::check)
        .transpose()?
        .unwrap_or(Landing {
            window: 1,
            seconds: 0.0,
        });
    if let Some(hash) = options.sha256.as_deref() {
        let mut display = Display::default();
        let checked = archive::open(&options.path, Some(hash), Some(&mut display))?;
        if let Some(js_source) = checked.script_source {
            if options.expected_position.is_some() {
                return Err(Diagnostic::new(
                    MANIFEST,
                    "entry",
                    "IRIS-PLUGIN-001",
                    "seek-position scenario applies to declarative preset packages only",
                    "Run `iris-cli test --sha256 <HEX> <ARCHIVE>` without --expect-position for script packages.",
                ));
            }
            return build_script_frame(
                SCRIPT_ENTRY,
                Template::Config,
                Vec::new(),
                "local_v2_archive",
                &checked.wire,
                js_source,
                Some(checked.report),
                sample,
                options,
                last,
            );
        }
        let screen = Screen::build(Template::Config, &checked.wire, &display, sample)?;
        expect_position(&screen, options.expected_position, MANIFEST)?;
        return Ok(Frame {
            kind: Template::Config,
            data: Vec::new(),
            script_source: None,
            scope: "local_v2_archive",
            screen,
            archive: Some(checked.report),
            runtime: None,
            live: None,
        });
    }
    let source = Source::resolve(&options.path)?;
    let data = input::read(&source.path, MESSAGE_LIMIT)
        .map_err(|e| Diagnostic::input(source.name(), "$", e))?;
    let mut display = Display::default();
    if source.kind == Template::Config {
        let (scope, wire) =
            package::inspect_with_display(&source.root, &data, Mode::Check, Some(&mut display))?;
        if let Some(js_source) = display.script_source.take() {
            if options.expected_position.is_some() {
                return Err(Diagnostic::new(
                    source.name(),
                    "entry",
                    "IRIS-PLUGIN-001",
                    "seek-position scenario applies to declarative preset packages only",
                    "Run `iris-cli test <PROJECT>` without --expect-position for script packages.",
                ));
            }
            let frame = build_script_frame(
                SCRIPT_ENTRY,
                source.kind,
                data.clone(),
                scope,
                &wire,
                js_source,
                None,
                sample,
                options,
                last,
            )?;
            verify_stable_inputs(&source, options, &data, &display.checked, sample)?;
            return Ok(frame);
        }
        let mut screen = Screen::build(source.kind, &wire, &display, sample)?;
        expect_position(&screen, options.expected_position, source.name())?;
        if let Some(previous) = last {
            if source.kind != previous.kind {
                return Err(Diagnostic::new(
                    source.name(),
                    "entry",
                    "IRIS-PLUGIN-001",
                    "project entry changed",
                    "Start a separate preview for a different source type.",
                ));
            }
            screen.inherit(&previous.screen)?;
        }
        verify_stable_inputs(&source, options, &data, &display.checked, sample)?;
        return Ok(Frame {
            kind: source.kind,
            data,
            script_source: None,
            scope,
            screen,
            archive: None,
            runtime: None,
            live: None,
        });
    }

    let (scope, wire, js_source) = if let Some(previous) = cache
        .as_ref()
        .filter(|entry| entry.data == data && entry.kind == source.kind)
    {
        previous.result.clone()?
    } else {
        let result = prepare_script_source(&source, &data, options)
            .map(|p| (p.scope, p.manifest, p.js_source));
        // Don't resubmit the same broken source on every poll. A missing
        // executable may be restored independently, so retry tool errors.
        if !matches!(&result, Err(error) if error.field == "toolchain") {
            *cache = Some(LastBuild {
                kind: source.kind,
                data: data.clone(),
                result: result.clone(),
            });
        }
        result?
    };

    let frame = build_script_frame(
        source.name(),
        source.kind,
        data.clone(),
        scope,
        &wire,
        js_source,
        None,
        sample,
        options,
        last,
    )?;
    verify_stable_inputs(&source, options, &data, &[], sample)?;
    Ok(frame)
}

fn verify_stable_inputs(
    source: &Source,
    options: &Options,
    data: &[u8],
    checked: &[(String, Vec<u8>)],
    sample: Landing,
) -> Result<(), Diagnostic> {
    // An editor may replace the entry, lock or translations while a slower
    // checker is running. Always re-resolve displayed inputs before committing.
    let current = Source::resolve(&options.path)?;
    if current.path != source.path
        || current.kind != source.kind
        || input::read(&current.path, MESSAGE_LIMIT).as_ref() != Ok(&data.to_vec())
    {
        return Err(changed(source.name()));
    }
    for (name, bytes) in checked {
        if input::reference(&source.root, name)
            .and_then(|path| input::read(&path, MESSAGE_LIMIT))
            .as_ref()
            != Ok(bytes)
        {
            return Err(changed(name));
        }
    }
    if let Some(root) = &options.reference
        && reference::check(root)? != sample
    {
        return Err(changed("reference"));
    }
    Ok(())
}

type Live = Session<Frame, Diagnostic>;

fn publish(
    options: &Options,
    output: &mut impl Write,
    state: &Live,
    phase: &str,
    stop: Option<&str>,
) -> io::Result<()> {
    let runtime_executed = state.current.as_ref().is_some_and(|f| f.runtime.is_some())
        || state.failure.as_ref().is_some_and(|err| {
            matches!(
                err.field.as_str(),
                "runtime" | "sandbox" | "invoke" | "lifecycle" | "media_state"
            ) || (err.field == "permissions" && err.reason.starts_with("permission denied"))
        });
    let grants = state
        .current
        .as_ref()
        .and_then(|f| f.runtime.as_ref())
        .map(|r| r.grants.clone())
        .unwrap_or_default();

    if options.plain {
        let mode_label = if runtime_executed {
            "sandboxed dev"
        } else {
            "offline preview"
        };
        writeln!(
            output,
            "Iris · {mode_label} · {phase} · revision {}",
            state.revision
        )?;
        if let Some(error) = &state.failure {
            writeln!(
                output,
                "{} · {} · {} · {}",
                error.code, error.file, error.field, error.reason
            )?;
            writeln!(output, "{}", error.hint)?;
        }
        if let Some(frame) = &state.current {
            if let Some(hash) = frame.archive.as_ref().and_then(|a| a["sha256"].as_str()) {
                let note = if runtime_executed {
                    "sandboxed script"
                } else {
                    "no execution or grants"
                };
                writeln!(output, "Archive · SHA-256 {hash} · UNVERIFIED · {note}")?;
            }
            let screen = &frame.screen;
            if runtime_executed {
                if !grants.is_empty() {
                    writeln!(output, "Granted permissions · {}", grants.join(", "))?;
                }
            } else if !screen.permissions.is_empty() {
                let names = screen
                    .permissions
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                writeln!(
                    output,
                    "Requested permissions · {} · none granted",
                    names.join(", ")
                )?;
            }
            writeln!(
                output,
                "{} · sample window {} · {} s",
                screen.title, screen.sample_window, screen.sample_position_seconds
            )?;
            for item in &screen.controls {
                let cursor = if screen.focus.as_ref() == Some(&item.id) {
                    ">"
                } else {
                    " "
                };
                writeln!(output, "{cursor} [{}] {}", item.role, item.label)?;
            }
            if let Some(rt) = &frame.runtime {
                for toast in &rt.toasts {
                    writeln!(output, "Toast · {toast}")?;
                }
                for cmd in &rt.commands {
                    writeln!(output, "Command · {cmd}")?;
                }
            }
        }
        if let Some(reason) = stop {
            writeln!(output, "Stopped · {reason}")?;
        }
    } else {
        let scope = if options.expected_position.is_some() {
            "seek_preview_scenario"
        } else if runtime_executed {
            "script_dev_session"
        } else {
            "offline_preview"
        };
        let mut result = json!({
            "scope": scope,
            "api_version": PLUGIN_API_VERSION,
            "state": phase,
            "revision": state.revision,
            "stop_reason": stop,
            "ok": state.failure.is_none() && state.current.is_some(),
            "runtime_executed": runtime_executed,
            "grants": grants,
            "validation": state.current.as_ref().map(|f| f.scope),
            "archive": state.current.as_ref().and_then(|f| f.archive.as_ref()),
            "preview": state.current.as_ref().map(|f| &f.screen),
            "diagnostics": state.failure.iter().collect::<Vec<_>>()
        });
        if let Some(rt) = state.current.as_ref().and_then(|f| f.runtime.as_ref()) {
            result["runtime"] = json!(rt);
        }
        writeln!(output, "{result}")?;
    }
    output.flush()
}

fn run_script_test(options: &Options, output: &mut impl Write) -> io::Result<u8> {
    let result: Result<Value, Diagnostic> = (|| {
        if let Some(hash) = options.sha256.as_deref() {
            let mut display = Display::default();
            let checked = archive::open(&options.path, Some(hash), Some(&mut display))?;
            let Some(js_source) = checked.script_source else {
                return Err(Diagnostic::new(
                    MANIFEST,
                    "entry",
                    "IRIS-PLUGIN-001",
                    "script test requires an archive with entry \"plugin.js\"",
                    "For declarative presets pass --expect-position; Wasm modules are not executed by iris-cli.",
                ));
            };
            return sandbox::run_script_tests(
                SCRIPT_ENTRY,
                &checked.wire,
                &js_source,
                Some(&checked.report),
            );
        }
        let source = Source::resolve(&options.path)?;
        let data = input::read(&source.path, MESSAGE_LIMIT)
            .map_err(|err| Diagnostic::input(source.name(), "$", err))?;
        let prepared = prepare_script_source(&source, &data, options)?;
        sandbox::run_script_tests(source.name(), &prepared.manifest, &prepared.js_source, None)
    })();

    match result {
        Ok(report) => {
            writeln!(output, "{report}")?;
            output.flush()?;
            Ok(0)
        }
        Err(diagnostic) => {
            let report = json!({
                "ok": false,
                "scope": "script_sandbox_test",
                "api_version": PLUGIN_API_VERSION,
                "runtime_executed": matches!(
                    diagnostic.field.as_str(),
                    "permissions" | "sandbox" | "runtime" | "lifecycle" | "media_state" | "button.label" | "controls.id" | "controls.role"
                ),
                "diagnostics": [diagnostic],
            });
            writeln!(output, "{report}")?;
            output.flush()?;
            Ok(1)
        }
    }
}

pub fn run(options: &Options, output: &mut impl Write) -> io::Result<u8> {
    if options.script_test {
        return run_script_test(options, output);
    }
    let mut cache = None;
    let mut session = Live::new();
    let status = session.run(
        &options.deadline,
        |last| prepare(options, last, &mut cache),
        |state, phase, stop| publish(options, output, state, phase, stop),
    )?;
    if let Some(frame) = session.current.as_mut()
        && let Some(live) = frame.live.as_mut()
    {
        live.close();
    }
    Ok(status)
}
