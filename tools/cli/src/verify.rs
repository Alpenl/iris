//! Translate tool results to stable local diagnostics. Raw command output may
//! contain submitted source, local paths or diagnostics from the system.
use crate::{
    Diagnostic, Position,
    deno::{Deno, Failure, Output},
    input::{self, Template},
    samples,
};
use serde_json::Value;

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
                "Remove imports and external calls. Keep the sample command bookmark.add.",
            )
        } else {
            invalid()
        };
        let start = &first["range"]["start"];
        if let (Some(line), Some(col)) = (start["line"].as_u64(), start["col"].as_u64()) {
            error.position = Some(Position {
                line: line as usize,
                column: col as usize + 1,
            });
        }
        return Err(error);
    }
    // The bundled rule emits exactly one record derived from Deno's parsed AST.
    // Refuse a suppressed rule or an unrecognized result.
    let record: Value = serde_json::from_slice(&output.stderr).map_err(|_| invalid())?;
    let shape = record.get("panel").ok_or_else(invalid)?;
    if panel {
        if shape.is_null() {
            return Err(problem(
                file,
                "panel",
                "unsupported panel shape",
                "Return a layout and one literal ui.Button as in the UI starter.",
            ));
        }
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

pub fn script(
    tool: &Deno,
    file: &str,
    kind: Template,
    data: &[u8],
    full: bool,
) -> Result<(&'static str, Value), Diagnostic> {
    // Never let a directive switch the checker, load type files or suppress
    // the AST gate. The small starter has no dependency graph.
    let text = String::from_utf8_lossy(data).to_ascii_lowercase();
    if std::str::from_utf8(data).is_err()
        || [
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
        .any(|&word| text.contains(word))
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
    if !full || kind == Template::Js {
        return Ok(("starter_syntax_and_lint", controls));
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
    if panel {
        if lint(tool.lint_compiled()?, file, true)? != controls {
            return Err(problem(
                file,
                "panel",
                "compiled JSX controls changed",
                "Use the starter createElement factory and ui.Button.",
            ));
        }
    } else {
        samples::javascript(&output.stdout).map_err(|mut error| {
            error.file = file.into();
            error
        })?;
        if input::script(&String::from_utf8_lossy(&output.stdout)).map(|s| s.0)
            != input::script(&String::from_utf8_lossy(data)).map(|s| s.0)
        {
            return Err(problem(
                file,
                "@iris",
                "transpilation changed the declaration",
                "Use a single unchanged first-line header.",
            ));
        }
    }
    Ok((
        if kind == Template::Jsx {
            "jsx_controls_and_transpile"
        } else {
            "typescript_and_transpile"
        },
        controls,
    ))
}
