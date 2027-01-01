//! File selection and bounded local reads. Never evaluate an author-supplied command.
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Check,
    Lint,
    Build,
    Pack,
    Reference,
    Create(Template),
    Format { write: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Template {
    Js,
    Counter,
    Config,
    Ts,
    Jsx,
    Tsx,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PinnedFile {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub mode: Mode,
    pub path: PathBuf,
    pub deno: Option<PathBuf>,
    pub output: Option<PathBuf>,
    /// pack selects a module, check selects an earlier archive.
    pub companion: Option<PinnedFile>,
    pub sha256: Option<String>,
}

pub(crate) fn digest_arg(value: &OsStr) -> Option<String> {
    let value = value.to_str()?;
    (value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

pub(crate) fn is_archive(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "irisplugin")
}

pub(crate) fn local(name: &OsStr) -> bool {
    let text = name.to_string_lossy();
    !text.is_empty()
        && !text.contains("://")
        && !matches!(text.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..])
}

pub(crate) fn parse(args: Vec<OsString>) -> Option<Request> {
    if let [cmd, flag, path] = args.as_slice()
        && cmd == "check"
        && flag == "--sdk-reference"
        && local(path)
        && !path.to_string_lossy().starts_with('-')
    {
        return Some(Request {
            mode: Mode::Reference,
            path: path.into(),
            deno: None,
            output: None,
            companion: None,
            sha256: None,
        });
    }
    let mut args = args.into_iter();
    let cmd = args.next()?;
    let cmd = cmd.to_str()?;
    let mut deno = None;
    let mut template = None;
    let mut write = None;
    let mut output = None;
    let mut companion = None;
    let mut companion_sha256 = None;
    let mut sha256 = None;
    let path = loop {
        let arg = args.next()?;
        match arg.to_str() {
            Some("--") => break args.next()?,
            Some("--template") if cmd == "create" && template.is_none() => {
                template = Some(match args.next()?.to_str()? {
                    "js" => Template::Js,
                    "counter" => Template::Counter,
                    "config" => Template::Config,
                    "ts" => Template::Ts,
                    "jsx" => Template::Jsx,
                    "tsx" => Template::Tsx,
                    _ => return None,
                });
            }
            Some(flag)
                if matches!(
                    (cmd, flag),
                    ("pack" | "build", "--out") | ("pack", "--wasm") | ("check", "--against")
                ) =>
            {
                let value = args.next()?;
                let target = if arg == "--out" {
                    &mut output
                } else {
                    &mut companion
                };
                if target.is_some() || !local(&value) || value.to_string_lossy().starts_with('-') {
                    return None;
                }
                *target = Some(PathBuf::from(value));
            }
            Some(flag)
                if companion_sha256.is_none()
                    && matches!(
                        (cmd, flag),
                        ("pack", "--wasm-sha256") | ("check", "--against-sha256")
                    ) =>
            {
                companion_sha256 = Some(digest_arg(&args.next()?)?);
            }
            Some("--sha256") if cmd == "check" && sha256.is_none() => {
                sha256 = Some(digest_arg(&args.next()?)?);
            }
            Some("--deno")
                if matches!(cmd, "check" | "lint" | "fmt" | "build" | "pack") && deno.is_none() =>
            {
                let executable = args.next()?;
                if !local(&executable) || !Path::new(&executable).is_absolute() {
                    return None;
                }
                deno = Some(PathBuf::from(executable));
            }
            Some("--check" | "--write") if cmd == "fmt" && write.is_none() => {
                write = Some(arg == "--write");
            }
            _ if arg.to_string_lossy().starts_with('-') => return None,
            _ => break arg,
        }
    };
    if args.next().is_some() || !local(&path) {
        return None;
    }
    let archive = is_archive(Path::new(&path));
    if (sha256.is_some() && !archive) || (archive && cmd == "check" && deno.is_some()) {
        return None;
    }
    let companion = match (companion, companion_sha256) {
        (Some(path), Some(sha256)) => Some(PinnedFile { path, sha256 }),
        (None, None) => None,
        _ => return None,
    };
    if cmd == "check"
        && companion
            .as_ref()
            .is_some_and(|prior| sha256.is_none() || !is_archive(&prior.path))
    {
        return None;
    }
    let mode = match cmd {
        "check" => Mode::Check,
        "lint" => Mode::Lint,
        "build" if output.is_some() => Mode::Build,
        "pack" if output.is_some() => Mode::Pack,
        "create" => Mode::Create(template.unwrap_or(Template::Ts)),
        "fmt" => Mode::Format {
            write: write.unwrap_or(false),
        },
        _ => return None,
    };
    Some(Request {
        mode,
        path: path.into(),
        deno,
        output,
        companion,
        sha256,
    })
}

/// Shared by the polling loop and bounded child processes. A marker is
/// checked by existence only. Never open, create or remove it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Deadline {
    pub until: Option<Instant>,
    pub stop_file: Option<PathBuf>,
}

impl Deadline {
    pub fn stopped(&self) -> Option<&'static str> {
        if self.until.is_some_and(|end| Instant::now() >= end) {
            return Some("timeout");
        }
        if let Some(path) = &self.stop_file {
            match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Some("cancelled"),
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputError {
    Unsafe,
    Unreadable,
    TooLarge,
}

pub(crate) fn metadata(path: &Path) -> Result<fs::Metadata, InputError> {
    let meta = fs::symlink_metadata(path).map_err(|_| InputError::Unreadable)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Directory junctions also redirect a package path.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(InputError::Unsafe);
        }
    }
    if meta.is_symlink() || (!meta.is_file() && !meta.is_dir()) {
        return Err(InputError::Unsafe);
    }
    Ok(meta)
}

pub(crate) fn reference_meta(
    root: &Path,
    name: &str,
) -> Result<(PathBuf, fs::Metadata), InputError> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains(['\\', ':', '\0'])
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(InputError::Unsafe);
    }
    let mut file = root.to_owned();
    let mut last = None;
    for segment in path.components() {
        file.push(segment);
        last = Some(metadata(&file)?);
    }
    Ok((file, last.ok_or(InputError::Unsafe)?))
}

fn read_bounded_cap(reader: impl Read, limit: usize, cap: usize) -> Result<Vec<u8>, InputError> {
    let mut data = Vec::with_capacity(cap.min(limit.saturating_add(1)));
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| InputError::Unreadable)?;
    if data.len() > limit {
        Err(InputError::TooLarge)
    } else {
        Ok(data)
    }
}

pub(crate) fn read_with_meta(
    path: &Path,
    meta: &fs::Metadata,
    limit: usize,
) -> Result<Vec<u8>, InputError> {
    if !meta.is_file() {
        return Err(InputError::Unsafe);
    }
    if meta.len() > limit as u64 {
        return Err(InputError::TooLarge);
    }
    let file = File::open(path).map_err(|_| InputError::Unreadable)?;
    let open_meta = file.metadata().map_err(|_| InputError::Unsafe)?;
    if !open_meta.is_file() {
        return Err(InputError::Unsafe);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if open_meta.dev() != meta.dev() || open_meta.ino() != meta.ino() {
            return Err(InputError::Unsafe);
        }
    }
    read_bounded_cap(file, limit, (meta.len() as usize).saturating_add(1))
}

pub(crate) fn read(path: &Path, limit: usize) -> Result<Vec<u8>, InputError> {
    let meta = metadata(path)?;
    read_with_meta(path, &meta, limit)
}

pub(crate) fn read_reference(root: &Path, name: &str, limit: usize) -> Result<Vec<u8>, InputError> {
    let (file, meta) = reference_meta(root, name)?;
    read_with_meta(&file, &meta, limit)
}

pub(crate) const PREFIX: &str = "// @iris ";

pub(crate) fn script(text: &str) -> Result<(&str, &str), &'static str> {
    let (line, body) = text.split_once('\n').ok_or("missing script body")?;
    let json = line
        .trim_end_matches('\r')
        .strip_prefix(PREFIX)
        .ok_or("missing first-line @iris declaration")?;
    if body.trim().is_empty() || body.lines().any(|s| s.trim_start().starts_with(PREFIX)) {
        return Err("expected a script body with a single declaration");
    }
    Ok((json, body))
}

/// Recognize the documented leading named export. This is not a JS parser.
pub(crate) fn exports(body: &str, expected: &str) -> bool {
    let Some((head, rest)) = body.split_once('(') else {
        return false;
    };
    let mut words = head.split_whitespace();
    if words.next() != Some("export") {
        return false;
    }
    let keyword = match words.next() {
        Some("async") => words.next(),
        word => word,
    };
    keyword == Some("function")
        && words.next() == Some(expected)
        && words.next().is_none()
        && rest
            .split_once(')')
            .is_some_and(|(_, tail)| tail.trim_start().starts_with('{') && tail.contains('}'))
}

#[cfg(test)]
fn reference(root: &Path, name: &str) -> Result<PathBuf, InputError> {
    reference_meta(root, name).map(|(file, _)| file)
}

#[cfg(test)]
fn read_bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>, InputError> {
    read_bounded_cap(reader, limit, 0)
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
