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

struct LastBuild {
    kind: Template,
    data: Vec<u8>,
    result: Result<(&'static str, Value, String), Diagnostic>,
}

struct FrameCtx<'a> {
    options: &'a Options,
    sample: Landing,
    last: Option<&'a Frame>,
}

fn prepare_script_source(
    source: &Source,
    data: &[u8],
    options: &Options,
) -> Result<PreparedScript, Diagnostic> {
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

fn reject_seek_on_script(file: &str, hint: &'static str) -> Diagnostic {
    Diagnostic::new(
        file,
        "entry",
        "IRIS-PLUGIN-001",
        "seek-position scenario applies to declarative preset packages only",
        hint,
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

fn build_script_frame(
    ctx: &FrameCtx<'_>,
    (file, kind, scope): (&str, Template, &'static str),
    data: Vec<u8>,
    wire: &Value,
    js_source: String,
    archive: Option<Value>,
) -> Result<Frame, Diagnostic> {
    if ctx.options.expected_position.is_some() {
        return Err(reject_seek_on_script(
            if archive.is_some() { MANIFEST } else { file },
            "Run `iris-cli test` without --expect-position for script packages.",
        ));
    }
    let perms = screen::preview_permissions(wire)?;
    if let Some(previous) = ctx.last {
        if kind != previous.kind {
            return Err(Diagnostic::new(
                file,
                "entry",
                "IRIS-PLUGIN-001",
                "project entry changed",
                "Start a separate dev session for a different source type.",
            ));
        }
        Screen::from_script(wire, perms.clone(), None, None, ctx.sample)
            .inherit(&previous.screen)?;
    }
    if let Some(previous) = ctx.last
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
            live: None,
        });
    }
    let declared = sandbox::declared_capabilities(wire);
    let grants = match &ctx.options.grants {
        Some(requested) if requested.is_subset(&declared) => requested.clone(),
        Some(_) => {
            return Err(Diagnostic::new(
                file,
                "permissions",
                "IRIS-PLUGIN-001",
                "cannot grant a permission not declared by the manifest",
                "Pass only capabilities declared in the plugin manifest's permissions list.",
            ));
        }
        None => declared,
    };
    let live = LiveScript::start(
        file,
        wire,
        &js_source,
        grants,
        &ctx.options.invocations,
        Some(ctx.options.deadline.clone()),
    )?;
    let mut screen = Screen::from_script(wire, perms, live.panel(), live.viewer(), ctx.sample);
    if let Some(previous) = ctx.last {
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

fn declarative_frame(
    kind: Template,
    data: Vec<u8>,
    scope: &'static str,
    screen: Screen,
    archive: Option<Value>,
) -> Frame {
    Frame {
        kind,
        data,
        script_source: None,
        scope,
        screen,
        archive,
        runtime: None,
        live: None,
    }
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
    let ctx = FrameCtx {
        options,
        sample,
        last,
    };
    if let Some(hash) = options.sha256.as_deref() {
        let mut display = Display::default();
        let checked = archive::open(&options.path, Some(hash), Some(&mut display))?;
        if let Some(js_source) = checked.script_source {
            return build_script_frame(
                &ctx,
                (SCRIPT_ENTRY, Template::Config, "local_v2_archive"),
                Vec::new(),
                &checked.wire,
                js_source,
                Some(checked.report),
            );
        }
        let screen = Screen::build(Template::Config, &checked.wire, &display, sample)?;
        expect_position(&screen, options.expected_position, MANIFEST)?;
        return Ok(declarative_frame(
            Template::Config,
            Vec::new(),
            "local_v2_archive",
            screen,
            Some(checked.report),
        ));
    }
    let source = Source::resolve(&options.path)?;
    let data = input::read(&source.path, MESSAGE_LIMIT)
        .map_err(|e| Diagnostic::input(source.name(), "$", e))?;
    if source.kind == Template::Config {
        let mut display = Display::default();
        let (scope, wire) =
            package::inspect_with_display(&source.root, &data, Mode::Check, Some(&mut display))?;
        let frame = if let Some(js_source) = display.script_source.take() {
            build_script_frame(
                &ctx,
                (SCRIPT_ENTRY, source.kind, scope),
                data.clone(),
                &wire,
                js_source,
                None,
            )?
        } else {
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
            declarative_frame(source.kind, data.clone(), scope, screen, None)
        };
        verify_stable_inputs(&source, options, &data, &display.checked, sample)?;
        return Ok(frame);
    }

    let (scope, wire, js_source) = if let Some(previous) = cache
        .as_ref()
        .filter(|entry| entry.data == data && entry.kind == source.kind)
    {
        previous.result.clone()?
    } else {
        let result = prepare_script_source(&source, &data, options)
            .map(|p| (p.scope, p.manifest, p.js_source));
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
        &ctx,
        (source.name(), source.kind, scope),
        data.clone(),
        &wire,
        js_source,
        None,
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
    let current = Source::resolve(&options.path)?;
    if current.path != source.path
        || current.kind != source.kind
        || input::read(&current.path, MESSAGE_LIMIT).as_deref() != Ok(data)
    {
        return Err(changed(source.name()));
    }
    for (name, bytes) in checked {
        if input::read_reference(&source.root, name, MESSAGE_LIMIT).as_ref() != Ok(bytes) {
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

fn is_runtime_error_field(field: &str) -> bool {
    matches!(
        field,
        "runtime"
            | "sandbox"
            | "invoke"
            | "lifecycle"
            | "media_state"
            | "controls.layout"
            | "controls.description"
            | "viewer.blocks"
            | "panel.title"
            | "viewer.title"
    )
}

type Live = Session<Frame, Diagnostic>;

fn publish(
    options: &Options,
    output: &mut impl Write,
    state: &Live,
    phase: &str,
    stop: Option<&str>,
) -> io::Result<()> {
    let rt = state.current.as_ref().and_then(|f| f.runtime.as_ref());
    let runtime_executed = rt.is_some()
        || state.failure.as_ref().is_some_and(|err| {
            is_runtime_error_field(&err.field)
                || (err.field == "permissions" && err.reason.starts_with("permission denied"))
        });
    let grants = rt.map(|r| r.grants.clone()).unwrap_or_default();

    let is_plain = options.plain;
    let mode_label = if runtime_executed {
        "sandboxed dev"
    } else {
        "offline preview"
    };
    if is_plain {
        writeln!(
            output,
            "Iris · {mode_label} · {phase} · revision {}",
            state.revision
        )?;
        if let Some(err) = &state.failure {
            writeln!(
                output,
                "{} · {} · {} · {}\n{}",
                err.code, err.file, err.field, err.reason, err.hint
            )?;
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
            if runtime_executed && !grants.is_empty() {
                writeln!(output, "Granted permissions · {}", grants.join(", "))?;
            } else if !runtime_executed && !screen.permissions.is_empty() {
                let names: Vec<_> = screen.permissions.iter().map(String::as_str).collect();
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
            "scope": scope, "api_version": PLUGIN_API_VERSION, "state": phase,
            "revision": state.revision, "stop_reason": stop,
            "ok": state.failure.is_none() && state.current.is_some(),
            "runtime_executed": runtime_executed, "grants": grants,
            "validation": state.current.as_ref().map(|f| f.scope),
            "archive": state.current.as_ref().and_then(|f| f.archive.as_ref()),
            "preview": state.current.as_ref().map(|f| &f.screen),
            "diagnostics": state.failure.iter().collect::<Vec<_>>()
        });
        if let Some(rt) = rt {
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
            let js_source = checked.script_source.ok_or_else(|| {
                Diagnostic::new(
                    MANIFEST,
                    "entry",
                    "IRIS-PLUGIN-001",
                    "script test requires an archive with entry \"plugin.js\"",
                    "For declarative presets pass --expect-position; Wasm modules are not executed by iris-cli.",
                )
            })?;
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

    let (code, report) = match result {
        Ok(report) => (0, report),
        Err(diagnostic) => (
            1,
            json!({
                "ok": false,
                "scope": "script_sandbox_test",
                "api_version": PLUGIN_API_VERSION,
                "runtime_executed": is_runtime_error_field(&diagnostic.field)
                    || matches!(diagnostic.field.as_str(), "permissions" | "button.label" | "controls.id" | "controls.role"),
                "diagnostics": [diagnostic],
            }),
        ),
    };
    writeln!(output, "{report}")?;
    output.flush()?;
    Ok(code)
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
    if let Some(live) = session.current.as_mut().and_then(|f| f.live.as_mut()) {
        live.close();
    }
    Ok(status)
}
