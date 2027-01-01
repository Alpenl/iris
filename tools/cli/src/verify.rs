//! Translate tool results to stable local diagnostics. Raw command output may
//! contain submitted source, local paths or diagnostics from the system.
use crate::{
    Diagnostic, Position,
    deno::{Deno, Failure, Output},
    input::{self, Template},
    samples,
};
use iris_script::EntryExport;
use serde_json::{Value, json};

pub(crate) struct VerifiedScript {
    pub scope: &'static str,
    pub controls: Value,
    pub compiled_js: Option<String>,
}

fn problem(file: &str, field: &str, reason: &'static str, hint: &'static str) -> Diagnostic {
    Diagnostic::new(file, field, "IRIS-PLUGIN-003", reason, hint)
}

impl From<Failure> for Diagnostic {
    fn from(error: Failure) -> Self {
        let reason = match error {
            Failure::Version => "unsupported Deno or bundled TypeScript version",
            Failure::Untrusted => "expected an absolute Deno installation outside the project",
            Failure::Unavailable => "offline tool unavailable or output exceeds the limit",
            Failure::Timeout => "offline tool exceeded the time limit",
        };
        Diagnostic::new(
            "deno",
            "toolchain",
            "IRIS-PLUGIN-002",
            reason,
            "Pass --deno with a trusted absolute path matching iris-cli --version.",
        )
    }
}

fn lint(output: Output, file: &str, panel: bool) -> Result<Value, Diagnostic> {
    let invalid = || {
        problem(
            file,
            "source",
            "syntax or lint check failed",
            "Check the local source with the pinned tool. Keep the starter self-contained.",
        )
    };
    let report: Value = serde_json::from_slice(&output.stdout).map_err(|_| invalid())?;
    if !output.success
        || report["version"] != 1
        || !report["diagnostics"].as_array().is_some_and(Vec::is_empty)
        || !report["errors"].as_array().is_some_and(Vec::is_empty)
    {
        let first = &report["diagnostics"][0];
        let mut error = if first["code"] == "iris/starter" {
            Diagnostic::new(
                file,
                "capabilities",
                "IRIS-PLUGIN-001",
                "dependency or operation outside the offline starter",
                "Remove imports, forbidden globals and unsupported commands.",
            )
        } else {
            invalid()
        };
        let start = &first["range"]["start"];
        if let (Some(line), Some(col)) = (start["line"].as_u64(), start["col"].as_u64()) {
            error.position = Some(Position {
                line: line as usize,
                column: (col as usize).saturating_add(1),
            });
        }
        return Err(error);
    }
    // The bundled rule emits exactly one record derived from Deno's parsed AST.
    // Refuse a suppressed rule or an unrecognized result.
    let record: Value = serde_json::from_slice(&output.stderr).map_err(|_| invalid())?;
    let shape = record.get("panel").ok_or_else(invalid)?;
    if panel {
        if !shape.is_null() {
            if !shape["button"]["label"].is_string() {
                return Err(Diagnostic::new(
                    file,
                    "button.label",
                    "IRIS-UI-002",
                    "missing accessible name",
                    "Give the button a visible non-empty label.",
                ));
            }
            let data = serde_json::to_vec(shape).map_err(|_| invalid())?;
            samples::workspace(&data, shape).map_err(|mut issue| {
                issue.file = file.into();
                issue
            })?;
            return Ok(shape.clone());
        }
        let jsx_panel = record.get("jsx_panel").ok_or_else(invalid)?;
        if jsx_panel["has_panel"].as_bool() != Some(true) {
            return Err(problem(
                file,
                "panel",
                "unsupported panel shape",
                "Export a panel(ui, context) function returning valid Iris UI controls.",
            ));
        }
        if let Some(issues) = jsx_panel["issues"].as_array()
            && let Some(first) = issues.first()
        {
            if first["code"] == "IRIS-UI-002" {
                return Err(Diagnostic::new(
                    file,
                    "button.label",
                    "IRIS-UI-002",
                    "missing accessible name",
                    "Give every interactive control a visible non-empty label.",
                ));
            }
            return Err(Diagnostic::new(
                file,
                "button.command",
                "IRIS-UI-003",
                "unknown sample action",
                "Use a supported host command or an interactive onClick callback.",
            ));
        }
        return Ok(json!({ "jsx_panel": true }));
    } else if !shape.is_null() {
        return Err(invalid());
    }
    Ok(shape.clone())
}

fn type_error(file: &str, stderr: &[u8]) -> Diagnostic {
    let mut error = problem(
        file,
        "types",
        "TypeScript check failed",
        "Check the parameter, return and property types against the starter.",
    );
    error.position = String::from_utf8_lossy(stderr).lines().find_map(|line| {
        let mut parts = line.trim().rsplitn(3, ':');
        let column = parts.next()?.parse::<usize>().ok()?;
        let line = parts.next()?.parse::<usize>().ok()?;
        parts
            .next()?
            .ends_with(file)
            .then_some(Position { line, column })
    });
    error
}

pub(crate) fn script(
    tool: &Deno,
    file: &str,
    kind: Template,
    data: &[u8],
    full: bool,
) -> Result<VerifiedScript, Diagnostic> {
    // Never let a directive switch the checker, load type files or suppress
    // the AST gate. The small starter has no dependency graph.
    let utf8 = std::str::from_utf8(data).map_err(|_| {
        problem(
            file,
            "source",
            "invalid encoding or unsupported tool directive",
            "Keep UTF-8 and remove dependency, suppression and source map directives.",
        )
    })?;
    let lower = utf8.to_ascii_lowercase();
    if [
        "deno-lint-ignore",
        "deno-fmt-ignore",
        "@ts-",
        "@deno-",
        "@import",
        "@types",
        "<reference",
        "@jsximportsource",
        "@jsxruntime",
        "sourcemappingurl",
        "sourceurl",
    ]
    .iter()
    .any(|&word| lower.contains(word))
    {
        return Err(problem(
            file,
            "source",
            "invalid encoding or unsupported tool directive",
            "Keep UTF-8 and remove dependency, suppression and source map directives.",
        ));
    }
    tool.stage(data)?;
    let panel = matches!(kind, Template::Jsx | Template::Tsx);
    let controls = lint(tool.lint()?, file, panel)?;
    if !full || matches!(kind, Template::Js | Template::Counter) {
        if matches!(kind, Template::Js | Template::Counter) {
            samples::compile_static(file, utf8)?;
        }
        return Ok(VerifiedScript {
            scope: "starter_syntax_and_lint",
            controls,
            compiled_js: matches!(kind, Template::Js | Template::Counter).then(|| utf8.to_owned()),
        });
    }
    if matches!(kind, Template::Ts | Template::Tsx) {
        let report = tool.check()?;
        if !report.success {
            return Err(type_error(file, &report.stderr));
        }
    }
    let output = tool.transpile()?;
    if !output.success || output.stdout.is_empty() {
        return Err(problem(
            file,
            "source",
            "transpilation failed",
            "Use a single source file compatible with the pinned tool.",
        ));
    }
    let compiled_text = std::str::from_utf8(&output.stdout).map_err(|_| {
        problem(
            file,
            "source",
            "transpiled output is not valid UTF-8",
            "Ensure the source file uses valid UTF-8 characters.",
        )
    })?;
    let module = samples::compile_static(file, compiled_text)?;
    let header_changed = || {
        problem(
            file,
            "@iris",
            "transpilation changed the declaration",
            "Use a single unchanged first-line header.",
        )
    };
    if panel {
        let compiled_controls = lint(tool.lint_compiled()?, file, true)?;
        if controls.get("layout").is_some() && compiled_controls != controls {
            return Err(problem(
                file,
                "panel",
                "compiled JSX controls changed",
                "Use the starter createElement factory and ui.Button.",
            ));
        }
        if !module.has_entry(EntryExport::Panel) {
            return Err(problem(
                file,
                "panel",
                "compiled script missing panel export",
                "Export a panel(ui, context) function.",
            ));
        }
        let had_header = samples::optional_header(file, utf8)?.is_some();
        let compiled_has_header = samples::optional_header(file, compiled_text)?.is_some();
        if had_header != compiled_has_header
            || (had_header
                && input::script(compiled_text).map(|s| s.0) != input::script(utf8).map(|s| s.0))
        {
            return Err(header_changed());
        }
    } else {
        samples::javascript_checked(file, &output.stdout)?;
        if input::script(compiled_text).map(|s| s.0) != input::script(utf8).map(|s| s.0) {
            return Err(header_changed());
        }
    }
    Ok(VerifiedScript {
        scope: if kind == Template::Jsx {
            "jsx_controls_and_transpile"
        } else {
            "typescript_and_transpile"
        },
        controls,
        compiled_js: Some(compiled_text.to_owned()),
    })
}
