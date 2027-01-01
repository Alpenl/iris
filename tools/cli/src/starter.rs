//! One optional source file and immutable tool inputs per dependency-free starter.
//! No project file controls which executable or configuration the CLI loads.
use crate::input::{self, Template};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const PINS: [(&str, &str); 3] = [
    (".deno-version", include_str!("../templates/.deno-version")),
    ("deno.json", include_str!("../templates/deno.json")),
    ("deno.lock", include_str!("../templates/deno.lock")),
];

pub const COUNTER_MANIFEST: &str = include_str!("../templates/counter.plugin.json");

pub const PROJECTS: [Template; 4] = [Template::Config, Template::Ts, Template::Jsx, Template::Tsx];

impl Template {
    pub fn source(self) -> (&'static str, &'static str) {
        match self {
            Self::Js => ("mark.js", include_str!("../templates/mark.js")),
            Self::Viewer => ("viewer.js", include_str!("../templates/viewer.js")),
            Self::Counter => ("plugin.js", include_str!("../templates/counter.js")),
            Self::Config => ("plugin.json", include_str!("../templates/plugin.json")),
            Self::Ts => ("main.ts", include_str!("../templates/main.ts")),
            Self::Jsx => ("panel.jsx", include_str!("../templates/panel.jsx")),
            Self::Tsx => ("panel.tsx", include_str!("../templates/panel.tsx")),
        }
    }

    pub fn requires_pins(self) -> bool {
        matches!(self, Self::Ts | Self::Jsx | Self::Tsx)
    }

    pub fn extension(self) -> &'static str {
        self.source().0.rsplit('.').next().unwrap_or("js")
    }
}

pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn pin_check(root: &Path) -> Result<(), &'static str> {
    fn norm(s: &str) -> impl Iterator<Item = &str> {
        s.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
    }
    for (name, expected) in PINS {
        let data = input::read(&root.join(name), 4096).map_err(|_| name)?;
        let actual = std::str::from_utf8(&data).map_err(|_| name)?;
        if !norm(actual).eq(norm(expected)) {
            return Err(name);
        }
    }
    Ok(())
}

pub(super) fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    let result = file.write_all(data).and_then(|()| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    result
}

pub fn create(template: Template, path: &Path) -> io::Result<()> {
    if !input::metadata(parent(path)).is_ok_and(|m| m.is_dir()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (name, contents) = template.source();
    if matches!(template, Template::Js | Template::Viewer) {
        if path.extension().is_none_or(|ext| ext != "js") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return write_new(path, contents.as_bytes());
    }
    if template == Template::Counter && path.extension().is_some_and(|ext| ext == "js") {
        return write_new(path, contents.as_bytes());
    }
    fs::create_dir(path)?;
    let mut written = Vec::new();
    let mut files: Vec<(&'static str, &'static str)> = vec![(name, contents)];
    if template == Template::Counter {
        files.push(("plugin.json", COUNTER_MANIFEST));
    }
    if template.requires_pins() {
        files.extend(PINS);
    }
    for (relative, contents) in files {
        let file = path.join(relative);
        if let Err(err) = write_new(&file, contents.as_bytes()) {
            for owned in written {
                let _ = fs::remove_file(owned);
            }
            // Only remove our directory if empty. Never recursively delete the target.
            let _ = fs::remove_dir(path);
            return Err(err);
        }
        written.push(file);
    }
    Ok(())
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

pub fn temporary(dir: &Path) -> PathBuf {
    let id = SERIAL.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".iris-author-{}-{id}", std::process::id()))
}

/// Stage next to the source and re-read the original before the final rename.
pub fn replace(path: &Path, original: &[u8], formatted: &[u8]) -> io::Result<()> {
    let meta = input::metadata(path).map_err(|_| io::ErrorKind::InvalidInput)?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    let tmp = temporary(parent(path));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| {
        file.write_all(formatted)?;
        file.set_permissions(meta.permissions())?;
        file.sync_all()?;
        drop(file);
        if input::read(path, original.len()).as_deref() != Ok(original) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_refuses_a_stale_snapshot_and_cleans_the_staged_copy() {
        let root = temporary(&std::env::temp_dir());
        fs::create_dir(&root).unwrap();
        let path = root.join("mark.js");
        create(Template::Js, &path).unwrap();
        let original = fs::read(&path).unwrap();
        replace(&path, &original, b"newer edit").unwrap();
        assert!(replace(&path, &original, b"stale edit").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"newer edit");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
