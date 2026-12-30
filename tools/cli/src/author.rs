//! Resolve one input once, then validate the same bytes before any requested write.
use crate::{
    Diagnostic, Mode, Position, USAGE,
    deno::{Deno, Failure},
    input::{self, InputError, Request, Template},
    package, samples, starter, verify,
};
use iris_api::v2::MESSAGE_LIMIT;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn unsupported() -> Diagnostic {
    Diagnostic::new(
        "input",
        "$",
        "IRIS-PLUGIN-004",
        "unsupported or ambiguous project entry",
        USAGE,
    )
}

fn pin_error(name: &str) -> Diagnostic {
    Diagnostic::new(
        name,
        "toolchain",
        "IRIS-PLUGIN-002",
        "missing or modified starter configuration, tool version or dependency lock",
        "Compare the pinned files with a fresh starter from this version of iris-cli.",
    )
}

/// Prepared script source and canonical V2 manifest ready for packaging or sandbox execution.
pub(crate) struct PreparedScript {
    pub scope: &'static str,
    pub manifest: Value,
    pub js_source: String,
}

pub(super) struct Source {
    pub root: PathBuf,
    pub path: PathBuf,
    pub kind: Template,
}

impl Source {
    pub(super) fn resolve(path: &Path) -> Result<Self, Diagnostic> {
        let metadata = input::metadata(path).map_err(|err| Diagnostic::input("input", "$", err))?;
        let root = if metadata.is_dir() {
            path
        } else {
            starter::parent(path)
        };
        input::metadata(root).map_err(|err| Diagnostic::input("input", "$", err))?;
        let kind = if metadata.is_dir() {
            let mut found = None;
            for candidate in starter::PROJECTS {
                let name = candidate.source().0;
                match root.join(name).symlink_metadata() {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return Err(Diagnostic::input(name, "$", InputError::Unreadable)),
                    Ok(_) if found.is_some() => return Err(unsupported()),
                    Ok(_) => found = Some(candidate),
                }
            }
            found.ok_or_else(unsupported)?
        } else if path.extension().is_some_and(|ext| ext == "js") {
            Template::Js
        } else {
            starter::PROJECTS
                .into_iter()
                .find(|candidate| {
                    path.file_name()
                        .is_some_and(|file| file == candidate.source().0)
                })
                .ok_or_else(unsupported)?
        };
        if kind.requires_pins() {
            starter::pin_check(root).map_err(pin_error)?;
        }
        let entry = if metadata.is_dir() {
            root.join(kind.source().0)
        } else {
            path.to_owned()
        };
        Ok(Self {
            root: root.to_owned(),
            path: entry,
            kind,
        })
    }

    pub(super) fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|v| v.to_str())
            .filter(|name| iris_api::validate_package_path(name).is_ok())
            .unwrap_or(self.kind.source().0)
    }

    pub(super) fn validate(
        &self,
        data: &[u8],
        mode: Mode,
        tool: Option<&Deno>,
    ) -> Result<(&'static str, Value), Diagnostic> {
        if data.len() > MESSAGE_LIMIT {
            return Err(Diagnostic::input(self.name(), "$", InputError::TooLarge));
        }
        if self.kind == Template::Config {
            return package::inspect(&self.root, data, mode);
        }
        if self.kind == Template::Js {
            samples::javascript_checked(self.name(), data)?;
            if tool.is_none() {
                return Ok(("script_declaration", Value::Null));
            }
        } else if self.kind == Template::Ts {
            samples::typescript_header(data).map_err(|mut error| {
                error.file = self.name().into();
                error
            })?;
        }
        let verified = verify::script(
            tool.ok_or(Failure::Untrusted)?,
            self.name(),
            self.kind,
            data,
            mode != Mode::Lint,
        )?;
        Ok((verified.scope, verified.controls))
    }

    /// Validate and (when TS/JSX/TSX) transpile a script source into clean ES JS +
    /// canonical V2 `plugin.json` manifest with ZERO execution.
    pub(crate) fn prepare_script(
        &self,
        data: &[u8],
        tool: Option<&Deno>,
    ) -> Result<PreparedScript, Diagnostic> {
        if data.len() > MESSAGE_LIMIT {
            return Err(Diagnostic::input(self.name(), "$", InputError::TooLarge));
        }
        match self.kind {
            Template::Config => {
                let mut display = package::Display::default();
                let (scope, manifest) = package::inspect_with_display(
                    &self.root,
                    data,
                    Mode::Check,
                    Some(&mut display),
                )?;
                let Some(js_source) = display.script_source else {
                    return Err(Diagnostic::new(
                        self.name(),
                        "entry",
                        "IRIS-PLUGIN-004",
                        "expected a script entry plugin.js",
                        "Declare \"entry\": \"plugin.js\" in plugin.json.",
                    ));
                };
                Ok(PreparedScript {
                    scope,
                    manifest,
                    js_source,
                })
            }
            Template::Js | Template::Counter => {
                let (header, module) = samples::javascript_checked(self.name(), data)?;
                let scope = if let Some(tool) = tool {
                    verify::script(tool, self.name(), self.kind, data, true)?.scope
                } else {
                    "script_declaration"
                };
                let text = std::str::from_utf8(data)
                    .map_err(|_| Diagnostic::input(self.name(), "$", InputError::Unreadable))?;
                let manifest = samples::synthesize_manifest(
                    self.name(),
                    Some(&header),
                    "demo.script",
                    "Script",
                    text,
                    &module,
                )?;
                Ok(PreparedScript {
                    scope,
                    manifest,
                    js_source: text.to_owned(),
                })
            }
            Template::Ts => {
                let header = samples::typescript_header(data).map_err(|mut error| {
                    error.file = self.name().into();
                    error
                })?;
                let verified = verify::script(
                    tool.ok_or(Failure::Untrusted)?,
                    self.name(),
                    self.kind,
                    data,
                    true,
                )?;
                let js_source = verified.compiled_js.ok_or_else(|| {
                    Diagnostic::new(
                        self.name(),
                        "source",
                        "IRIS-PLUGIN-003",
                        "missing transpiled JavaScript output",
                        "Pass --deno to transpile TypeScript sources offline.",
                    )
                })?;
                let module = samples::compile_static(self.name(), &js_source)?;
                let manifest = samples::synthesize_manifest(
                    self.name(),
                    Some(&header),
                    "demo.script",
                    "Script",
                    &js_source,
                    &module,
                )?;
                Ok(PreparedScript {
                    scope: verified.scope,
                    manifest,
                    js_source,
                })
            }
            Template::Jsx | Template::Tsx => {
                let raw_text = std::str::from_utf8(data)
                    .map_err(|_| Diagnostic::input(self.name(), "$", InputError::Unreadable))?;
                let header = samples::optional_header(self.name(), raw_text)?;
                let verified = verify::script(
                    tool.ok_or(Failure::Untrusted)?,
                    self.name(),
                    self.kind,
                    data,
                    true,
                )?;
                let js_source = verified.compiled_js.ok_or_else(|| {
                    Diagnostic::new(
                        self.name(),
                        "source",
                        "IRIS-PLUGIN-003",
                        "missing transpiled JavaScript output",
                        "Pass --deno to transpile JSX/TSX sources offline.",
                    )
                })?;
                let module = samples::compile_static(self.name(), &js_source)?;
                let manifest = samples::synthesize_manifest(
                    self.name(),
                    header.as_ref(),
                    "demo.panel",
                    "Controls",
                    &js_source,
                    &module,
                )?;
                Ok(PreparedScript {
                    scope: verified.scope,
                    manifest,
                    js_source,
                })
            }
        }
    }

    fn format(
        &self,
        tool: &Deno,
        data: &[u8],
        write: bool,
        declaration: &Value,
    ) -> Result<&'static str, Diagnostic> {
        let file = self.name();
        tool.stage(data)?;
        let output = tool.format()?;
        if !output.success || output.stdout.is_empty() || output.stdout.len() > MESSAGE_LIMIT {
            return Err(Diagnostic::new(
                file,
                "format",
                "IRIS-PLUGIN-003",
                "formatting failed or exceeded the size limit",
                "Check the source syntax and size.",
            ));
        }
        let formatted = output.stdout;
        if formatted == data {
            return Ok("format_unchanged");
        }
        if !write {
            let offset = data
                .iter()
                .zip(&formatted)
                .take_while(|(a, b)| a == b)
                .count();
            let prefix = &data[..offset];
            let mut issue = Diagnostic::new(
                file,
                "format",
                "IRIS-PLUGIN-003",
                "formatting differs",
                "Review the source and explicitly pass fmt --write to apply.",
            );
            issue.position = Some(Position {
                line: prefix.iter().filter(|&&b| b == b'\n').count() + 1,
                column: prefix.iter().rev().take_while(|&&b| b != b'\n').count() + 1,
            });
            return Err(issue);
        }
        self.validate_format(data, &formatted, declaration, Some(tool))?;
        if self.kind.requires_pins() {
            starter::pin_check(&self.root).map_err(pin_error)?;
        }
        starter::replace(&self.path, data, &formatted).map_err(|_| {
            Diagnostic::new(
                file,
                "format",
                "IRIS-PLUGIN-004",
                "write refused, source changed or unavailable",
                "Confirm the path and permissions. Recheck the current file before retrying.",
            )
        })?;
        Ok("format_applied")
    }

    fn validate_format(
        &self,
        data: &[u8],
        formatted: &[u8],
        declaration: &Value,
        tool: Option<&Deno>,
    ) -> Result<(), Diagnostic> {
        // Compare the full validated JSON, not a reserialized Manifest that
        // could normalize away an explicit selector or permission change.
        let (_, after) = self.validate(formatted, Mode::Check, tool)?;
        let unchanged = match self.kind {
            Template::Ts | Template::Js | Template::Counter => {
                String::from_utf8_lossy(data).lines().next()
                    == String::from_utf8_lossy(formatted).lines().next()
            }
            Template::Config => declaration == &after,
            Template::Jsx | Template::Tsx => {
                let old_first = String::from_utf8_lossy(data)
                    .lines()
                    .next()
                    .map(str::to_owned);
                let new_first = String::from_utf8_lossy(formatted)
                    .lines()
                    .next()
                    .map(str::to_owned);
                let header_ok = !old_first
                    .as_deref()
                    .is_some_and(|line| line.starts_with(input::PREFIX))
                    || old_first == new_first;
                declaration == &after && header_ok
            }
        };
        if !unchanged {
            return Err(Diagnostic::new(
                self.name(),
                "format",
                "IRIS-PLUGIN-003",
                "formatter changed the declaration",
                "Review metadata and permissions manually.",
            ));
        }
        Ok(())
    }
}

pub fn execute(request: &Request) -> Result<(&'static str, Value), Diagnostic> {
    if request.mode == Mode::Reference {
        crate::reference::check(&request.path)?;
        return Ok(("sdk_wire_samples", Value::Null));
    }
    if let Mode::Create(kind) = request.mode {
        starter::create(kind, &request.path).map_err(|err| {
            let reason = if err.kind() == std::io::ErrorKind::AlreadyExists {
                "target already exists"
            } else {
                "cannot create starter at this target"
            };
            Diagnostic::new(
                "target",
                "path",
                "IRIS-PLUGIN-004",
                reason,
                "Choose a new target in a writable folder. A single JS target must end in .js.",
            )
        })?;
        return Ok(("starter_created", Value::Null));
    }
    let source = Source::resolve(&request.path)?;
    let data = input::read(&source.path, MESSAGE_LIMIT)
        .map_err(|err| Diagnostic::input(source.name(), "$", err))?;
    let executable = request.deno.as_deref();
    let tool = if source.kind.requires_pins()
        || matches!(request.mode, Mode::Format { .. })
        || executable.is_some()
    {
        Some(Deno::open(
            executable.ok_or(Failure::Untrusted)?,
            &source.root,
            source.kind,
        )?)
    } else {
        None
    };
    if let Mode::Format { write } = request.mode {
        let (_, declaration) = source.validate(&data, Mode::Check, tool.as_ref())?;
        let scope = source.format(
            tool.as_ref().ok_or(Failure::Untrusted)?,
            &data,
            write,
            &declaration,
        )?;
        Ok((scope, declaration))
    } else {
        source.validate(&data, request.mode, tool.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn formatting_preserves_explicit_viewer_selectors_and_ungranted_permissions() {
        let dir = starter::temporary(&std::env::temp_dir());
        fs::create_dir(&dir).unwrap();
        let wire = json!({
            "id":"demo.reader","name":"Reader","version":"0.0.1",
            "protocol":2,"abi":2,"api_version":"0.0.10","entry":"plugin.wasm",
            "permissions":["read_selected_resource"],
            "viewer":{"experiment":1,"extensions":[],"magic_hex":"00"}
        });
        let original = serde_json::to_vec(&wire).unwrap();
        starter::write_new(&dir.join("plugin.json"), &original).unwrap();
        starter::write_new(&dir.join("plugin.wasm"), &crate::wasm::minimal_v2_module()).unwrap();
        let source = Source::resolve(&dir).unwrap();
        let (_, declaration) = source.validate(&original, Mode::Check, None).unwrap();
        let check = |after: &Value| {
            source.validate_format(
                &original,
                &serde_json::to_vec_pretty(after).unwrap(),
                &declaration,
                None,
            )
        };
        check(&wire).unwrap();
        for (field, value) in [
            ("viewer", json!({"experiment":1,"magic_hex":"00"})),
            (
                "viewer",
                json!({"experiment":1,"extensions":["txt"],"magic_hex":"00"}),
            ),
            (
                "permissions",
                json!(["read_selected_resource", "read_state"]),
            ),
        ] {
            let mut changed = wire.clone();
            changed[field] = value;
            assert_eq!(check(&changed).unwrap_err().field, "format");
        }
        let mut invalid = wire;
        invalid["viewer"]["experiment"] = json!(2);
        assert_eq!(check(&invalid).unwrap_err().field, "viewer");
        assert_eq!(fs::read(&source.path).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }
}
