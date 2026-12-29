//! Resolve one input once, then validate the same bytes before any requested write.
use crate::{
    Diagnostic, Mode, Position, USAGE,
    deno::{Deno, Failure},
    input::{self, InputError, Request, Template},
    json, package, samples, starter, verify,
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
            return Ok((package::inspect(&self.root, data, mode)?, Value::Null));
        }
        if matches!(self.kind, Template::Js | Template::Ts) {
            let scope = samples::javascript(data).map_err(|mut error| {
                error.file = self.name().into();
                error
            })?;
            if self.kind == Template::Js && tool.is_none() {
                return Ok((scope, Value::Null));
            }
        }
        verify::script(
            tool.ok_or(Failure::Untrusted)?,
            self.name(),
            self.kind,
            data,
            mode != Mode::Lint,
        )
    }

    fn format(
        &self,
        tool: &Deno,
        data: &[u8],
        write: bool,
        controls: Value,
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
        let (_, after) = self.validate(&formatted, Mode::Check, Some(tool))?;
        let unchanged = match self.kind {
            Template::Config => json::parse(file, data)? == json::parse(file, &formatted)?,
            Template::Ts | Template::Js => {
                String::from_utf8_lossy(data).lines().next()
                    == String::from_utf8_lossy(&formatted).lines().next()
            }
            Template::Jsx | Template::Tsx => controls == after,
        };
        if !unchanged {
            return Err(Diagnostic::new(
                file,
                "format",
                "IRIS-PLUGIN-003",
                "formatter changed the declaration",
                "Review metadata and permissions manually.",
            ));
        }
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
}

pub fn execute(request: &Request) -> Result<&'static str, Diagnostic> {
    if request.mode == Mode::Reference {
        crate::reference::check(&request.path)?;
        return Ok("sdk_wire_samples");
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
        return Ok("starter_created");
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
        let (_, controls) = source.validate(&data, Mode::Check, tool.as_ref())?;
        source.format(
            tool.as_ref().ok_or(Failure::Untrusted)?,
            &data,
            write,
            controls,
        )
    } else {
        source
            .validate(&data, request.mode, tool.as_ref())
            .map(|(scope, _)| scope)
    }
}
