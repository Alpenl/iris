//! Offline preview. Publish only complete, validated revisions. No handles,
//! executable code or runtime grants are transferred between revisions.
use crate::{
    Diagnostic, Mode, PLUGIN_API_VERSION, archive,
    author::Source,
    deno::{Deno, Failure},
    input::{self, Template},
    json,
    package::{self, Display},
    reference::{self, Landing},
    screen::Screen,
    session::{Options, Session},
};
use iris_api::v2::MESSAGE_LIMIT;
use serde_json::Value;
use std::io::{self, Write};

#[derive(PartialEq)]
struct Frame {
    kind: Template,
    data: Vec<u8>,
    scope: &'static str,
    screen: Screen,
    archive: Option<Value>,
}

type Checked = Result<(&'static str, Value), Diagnostic>;
struct LastBuild {
    kind: Template,
    data: Vec<u8>,
    result: Checked,
}

fn build(source: &Source, data: &[u8], options: &Options) -> Checked {
    if options.deno.is_none() && (source.kind.requires_pins() || options.deadline.until.is_some()) {
        return Err(Failure::Untrusted.into());
    }
    let tool = options
        .deno
        .as_ref()
        .map(|exe| Deno::open_bounded(exe, &source.root, source.kind, options.deadline.clone()))
        .transpose()?;
    let (scope, controls) = source.validate(data, Mode::Check, tool.as_ref())?;
    if matches!(source.kind, Template::Js | Template::Ts) {
        let declaration = std::str::from_utf8(data)
            .ok()
            .and_then(|text| input::script(text).ok())
            .map(|s| s.0)
            .ok_or_else(|| {
                Diagnostic::new(
                    source.name(),
                    "@iris",
                    "IRIS-PLUGIN-003",
                    "missing script declaration",
                    "Keep one declaration before the leading export.",
                )
            })?;
        return Ok((scope, json::parse(source.name(), declaration.as_bytes())?));
    }
    Ok((scope, controls))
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
        let screen = Screen::build(Template::Config, &checked.wire, &display, sample)?;
        expect_position(&screen, options.expected_position, crate::MANIFEST)?;
        return Ok(Frame {
            kind: Template::Config,
            data: Vec::new(),
            scope: "local_v2_archive",
            screen,
            archive: Some(checked.report),
        });
    }
    let source = Source::resolve(&options.path)?;
    let data = input::read(&source.path, MESSAGE_LIMIT)
        .map_err(|e| Diagnostic::input(source.name(), "$", e))?;
    let mut display = Display::default();
    let (scope, wire) = if source.kind == Template::Config {
        package::inspect_with_display(&source.root, &data, Mode::Check, Some(&mut display))?
    } else if let Some(previous) = cache
        .as_ref()
        .filter(|entry| entry.data == data && entry.kind == source.kind)
    {
        previous.result.clone()?
    } else {
        let result = build(&source, &data, options);
        // Don't resubmit the same broken source on every poll. A missing
        // executable may be restored independently, so retry tool errors.
        if !matches!(&result, Err(error) if error.field=="toolchain") {
            *cache = Some(LastBuild {
                kind: source.kind,
                data: data.clone(),
                result: result.clone(),
            });
        }
        result?
    };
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
    // An editor may replace the entry, lock or translations while a slower
    // checker is running. Always re-resolve displayed inputs before committing.
    let current = Source::resolve(&options.path)?;
    if current.path != source.path
        || current.kind != source.kind
        || input::read(&current.path, MESSAGE_LIMIT).as_ref() != Ok(&data)
    {
        return Err(changed(source.name()));
    }
    for (name, bytes) in display.checked {
        if input::reference(&source.root, &name)
            .and_then(|path| input::read(&path, MESSAGE_LIMIT))
            .as_ref()
            != Ok(&bytes)
        {
            return Err(changed(&name));
        }
    }
    if let Some(root) = &options.reference
        && reference::check(root)? != sample
    {
        return Err(changed("reference"));
    }
    Ok(Frame {
        kind: source.kind,
        data,
        scope,
        screen,
        archive: None,
    })
}

type Live = Session<Frame, Diagnostic>;

fn publish(
    options: &Options,
    output: &mut impl Write,
    state: &Live,
    phase: &str,
    stop: Option<&str>,
) -> io::Result<()> {
    if options.plain {
        writeln!(
            output,
            "Iris · offline preview · {phase} · revision {}",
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
                writeln!(
                    output,
                    "Archive · SHA-256 {hash} · UNVERIFIED · no execution or grants"
                )?;
            }
            let screen = &frame.screen;
            if !screen.permissions.is_empty() {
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
        }
        if let Some(reason) = stop {
            writeln!(output, "Stopped · {reason}")?;
        }
    } else {
        let scope = if options.expected_position.is_some() {
            "seek_preview_scenario"
        } else {
            "offline_preview"
        };
        let result = serde_json::json!({
            "scope":scope, "api_version":PLUGIN_API_VERSION,
            "state":phase, "revision":state.revision, "stop_reason":stop,
            "ok":state.failure.is_none() && state.current.is_some(),
            "runtime_executed":false, "grants":[],
            "validation":state.current.as_ref().map(|f|f.scope),
            "archive":state.current.as_ref().and_then(|f| f.archive.as_ref()),
            "preview":state.current.as_ref().map(|f|&f.screen),
            "diagnostics":state.failure.iter().collect::<Vec<_>>()
        });
        writeln!(output, "{result}")?;
    }
    output.flush()
}

pub fn run(options: &Options, output: &mut impl Write) -> io::Result<u8> {
    let mut cache = None;
    Live::new().run(
        &options.deadline,
        |last| prepare(options, last, &mut cache),
        |state, phase, stop| publish(options, output, state, phase, stop),
    )
}
