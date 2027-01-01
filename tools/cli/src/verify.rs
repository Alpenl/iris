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

fn ensure_prob(
    ok: bool,
    file: &str,
    field: &str,
    reason: &'static str,
    hint: &'static str,
) -> Result<(), Diagnostic> {
    if ok {
        Ok(())
    } else {
        Err(problem(file, field, reason, hint))
    }
}

impl From<Failure> for Diagnostic {
    fn from(error: Failure) -> Self {
        let binary = "Pass --deno with a trusted absolute path matching iris-cli --version.";
        let scratch = "Set TMPDIR (TMP or TEMP on Windows) to an existing writable directory outside the project. A single file's project is its parent directory.";
        let (reason, hint) = match error {
            Failure::Version => ("unsupported Deno or bundled TypeScript version", binary),
            Failure::Untrusted => (
                "expected an absolute Deno installation outside the project",
                binary,
            ),
            Failure::ProjectTemp => ("temporary directory is inside the project", scratch),
            Failure::UnavailableTemp => (
                "cannot create a private workspace in the temporary directory",
                scratch,
            ),
            Failure::Unavailable => (
                "offline tool unavailable or output exceeds the limit",
                binary,
            ),
            Failure::Timeout => ("offline tool exceeded the time limit", binary),
        };
        Diagnostic::new("deno", "toolchain", "IRIS-PLUGIN-002", reason, hint)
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
        } else if let Some(rule) = first["code"].as_str().filter(|code| {
            // Only return the pinned linter's plain rule identifier. Diagnostic
            // messages, paths, hints and excerpts may contain submitted data.
            report["version"] == 1
                && (1..=64).contains(&code.len())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }) {
            problem(
                file,
                &format!("source.lint.{rule}"),
                "Deno lint rule failed",
                "Formatting also checks lint. Inspect the rule at this location with the pinned deno lint --no-config.",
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
    let record: Value = serde_json::from_slice(&output.stderr).map_err(|_| invalid())?;
    let shape = record.get("panel").ok_or_else(invalid)?;
    if panel {
        let missing_label = || {
            Diagnostic::new(
                file,
                "button.label",
                "IRIS-UI-002",
                "missing accessible name",
                "Give the button a visible non-empty label.",
            )
        };
        if !shape.is_null() {
            if !shape["button"]["label"].is_string() {
                return Err(missing_label());
            }
            let data = serde_json::to_vec(shape).map_err(|_| invalid())?;
            samples::workspace(&data, shape).map_err(|mut issue| {
                issue.file = file.into();
                issue
            })?;
            return Ok(shape.clone());
        }
        let jsx_panel = record.get("jsx_panel").ok_or_else(invalid)?;
        ensure_prob(
            jsx_panel["has_panel"].as_bool() == Some(true),
            file,
            "panel",
            "unsupported panel shape",
            "Export a panel(ui, context) function returning valid Iris UI controls.",
        )?;
        if let Some(first) = jsx_panel["issues"].as_array().and_then(|i| i.first()) {
            let (field, code, reason, hint) = if first["code"] == "IRIS-UI-002" {
                (
                    "button.label",
                    "IRIS-UI-002",
                    "missing accessible name",
                    "Give every interactive control a visible non-empty label.",
                )
            } else {
                (
                    "button.command",
                    "IRIS-UI-003",
                    "unknown sample action",
                    "Use a supported host command or an interactive onClick callback.",
                )
            };
            return Err(Diagnostic::new(file, field, code, reason, hint));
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
    const DIRECTIVES: &[&str] = &[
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
    ];
    let utf8 = std::str::from_utf8(data).ok();
    let lower = utf8.map(str::to_ascii_lowercase);
    ensure_prob(
        lower
            .as_deref()
            .is_some_and(|s| !DIRECTIVES.iter().any(|w| s.contains(w))),
        file,
        "source",
        "invalid encoding or unsupported tool directive",
        "Keep UTF-8 and remove dependency, suppression and source map directives.",
    )?;
    let utf8 = utf8.expect("checked utf8");
    tool.stage(data)?;
    let panel = matches!(kind, Template::Jsx | Template::Tsx);
    let controls = lint(tool.lint()?, file, panel)?;
    let is_js = matches!(kind, Template::Js | Template::Viewer | Template::Counter);
    if (!full && panel) || is_js {
        if is_js {
            samples::compile_static(file, utf8)?;
        }
        return Ok(VerifiedScript {
            scope: "starter_syntax_and_lint",
            controls,
            compiled_js: is_js.then(|| utf8.to_owned()),
        });
    }
    if full && matches!(kind, Template::Ts | Template::Tsx) {
        let report = tool.check()?;
        if !report.success {
            return Err(type_error(file, &report.stderr));
        }
    }
    let output = tool.transpile()?;
    ensure_prob(
        output.success && !output.stdout.is_empty(),
        file,
        "source",
        "transpilation failed",
        "Use a single source file compatible with the pinned tool.",
    )?;
    let compiled = std::str::from_utf8(&output.stdout).map_err(|_| {
        problem(
            file,
            "source",
            "transpiled output is not valid UTF-8",
            "Ensure the source file uses valid UTF-8 characters.",
        )
    })?;
    let same_hdr = if panel {
        let module = samples::compile_static(file, compiled)?;
        let compiled_controls = lint(tool.lint_compiled()?, file, true)?;
        ensure_prob(
            controls.get("layout").is_none() || compiled_controls == controls,
            file,
            "panel",
            "compiled JSX controls changed",
            "Use the starter createElement factory and ui.Button.",
        )?;
        ensure_prob(
            module.has_entry(EntryExport::Panel),
            file,
            "panel",
            "compiled script missing panel export",
            "Export a panel(ui, context) function.",
        )?;
        let had = samples::optional_header(file, utf8)?.is_some();
        had == samples::optional_header(file, compiled)?.is_some()
            && (!had || input::script(compiled).map(|s| s.0) == input::script(utf8).map(|s| s.0))
    } else {
        samples::javascript_checked(file, &output.stdout)?;
        input::script(compiled).map(|s| s.0) == input::script(utf8).map(|s| s.0)
    };
    ensure_prob(
        same_hdr,
        file,
        "@iris",
        "transpilation changed the declaration",
        "Use a single unchanged first-line header.",
    )?;
    Ok(VerifiedScript {
        scope: if !full {
            "starter_syntax_and_lint"
        } else if kind == Template::Jsx {
            "jsx_controls_and_transpile"
        } else {
            "typescript_and_transpile"
        },
        controls,
        compiled_js: Some(compiled.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_only_exposes_bounded_rule_names_and_locations() {
        let issue = |version: u64, rule: &str| {
            let report = json!({
                "version":version,
                "diagnostics":[{
                    "code":rule,"message":"private data","filename":"/private/project/mark.js",
                    "range":{"start":{"line":4,"col":6}}
                }],
                "errors":[]
            });
            let output = Output {
                success: false,
                stdout: serde_json::to_vec(&report).unwrap(),
                stderr: b"private data".to_vec(),
            };
            let err = lint(output, "mark.js", false).unwrap_err();
            assert!(!serde_json::to_string(&err).unwrap().contains("private"));
            assert_eq!(err.position, Some(Position { line: 4, column: 7 }));
            err.field
        };
        assert_eq!(issue(1, "no-control-regex"), "source.lint.no-control-regex");
        assert_eq!(issue(1, "iris/starter"), "capabilities");
        assert_eq!(issue(2, "no-control-regex"), "source");
        for bad in ["", "/private/path", "private\nvalue", &"a".repeat(65)] {
            assert_eq!(issue(1, bad), "source");
        }
    }
}
