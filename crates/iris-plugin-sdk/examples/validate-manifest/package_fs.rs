//! Safe, symlink-refusing filesystem reading and bounded package asset walking.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use iris_plugin_sdk::api::{ENTRY_LIMIT, EXPANDED_LIMIT, validate_package_path};

use super::hints::Report;

pub(crate) const EXPANDED_MAX_BYTES: u64 = EXPANDED_LIMIT as u64;
const MAX_ASSET_DEPTH: usize = 16;

pub(crate) enum ReadFileError {
    TooLarge(String),
    Other(String),
}

/// Reads `rel` inside `root`, refusing symlinked components, non-regular files, and oversize files.
pub(crate) fn read_package_file(
    root: &Path,
    rel: &str,
    limit: u64,
) -> Result<Vec<u8>, ReadFileError> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ReadFileError::Other(format!(
            "`{rel}` is not a safe relative package path"
        )));
    }
    let mut current = root.to_path_buf();
    for component in rel_path.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current)
            .map_err(|_| ReadFileError::Other(format!("`{rel}` does not exist in the package")))?;
        if meta.file_type().is_symlink() {
            return Err(ReadFileError::Other(format!("`{rel}` traverses a symlink")));
        }
    }
    let meta =
        std::fs::symlink_metadata(&current).map_err(|e| ReadFileError::Other(e.to_string()))?;
    if !meta.is_file() {
        return Err(ReadFileError::Other(format!(
            "`{rel}` is not a regular file"
        )));
    }
    if meta.len() > limit {
        return Err(ReadFileError::TooLarge(format!(
            "`{rel}` exceeds {limit} bytes"
        )));
    }
    std::fs::read(&current).map_err(|e| ReadFileError::Other(format!("cannot read `{rel}`: {e}")))
}

pub(crate) struct PackageBudget<'a> {
    pub(crate) seen_lower: &'a mut BTreeSet<String>,
    pub(crate) entry_count: &'a mut usize,
    pub(crate) total_bytes: &'a mut u64,
}

struct AssetWalker<'a> {
    budget: PackageBudget<'a>,
    reported_entry_limit: bool,
    reported_expanded_limit: bool,
    out: BTreeSet<String>,
    report: &'a mut Report,
}

impl AssetWalker<'_> {
    fn record_entry(&mut self, rel: &str) -> bool {
        *self.budget.entry_count = self.budget.entry_count.saturating_add(1);
        if *self.budget.entry_count > ENTRY_LIMIT {
            if !self.reported_entry_limit {
                self.reported_entry_limit = true;
                self.report.push_file(
                    rel,
                    "entry_limit",
                    format!("package exceeds ENTRY_LIMIT ({ENTRY_LIMIT}) entries"),
                    "reduce the number of packaged files and directories",
                );
            }
            return false;
        }
        true
    }

    fn walk(&mut self, dir: &Path, rel: &str, depth: usize) {
        if depth > MAX_ASSET_DEPTH {
            self.report.push_file(
                rel,
                "asset_depth",
                format!("assets nesting exceeds {MAX_ASSET_DEPTH} levels"),
                "flatten the assets directory",
            );
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            self.report.push_file(
                rel,
                "asset_io",
                "cannot list directory",
                "ensure the assets directory is readable",
            );
            return;
        };
        let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            if !self.record_entry(rel) {
                return;
            }
            let raw_name = entry.file_name();
            let Some(name) = raw_name.to_str() else {
                self.report.push_file(
                    rel,
                    "invalid_asset_path",
                    "asset entry name is not valid UTF-8",
                    "use ASCII path segments matching [A-Za-z0-9._-]",
                );
                continue;
            };
            let child_rel = format!("{rel}/{name}");
            self.inspect_entry(&entry.path(), &child_rel, depth);
        }
    }

    fn inspect_entry(&mut self, path: &Path, child_rel: &str, depth: usize) {
        if let Err(reason) = validate_package_path(child_rel) {
            self.report.push_file(
                child_rel,
                "invalid_asset_path",
                format!("`{child_rel}` is not a valid package path: {reason}"),
                "use ASCII path segments matching [A-Za-z0-9._-], <= 240 chars, no trailing dots, and no Windows reserved names",
            );
        }
        if !self
            .budget
            .seen_lower
            .insert(child_rel.to_ascii_lowercase())
        {
            self.report.push_file(
                child_rel,
                "duplicate_asset_path",
                format!("case-insensitive duplicate package entry `{child_rel}`"),
                "give every asset file and directory a case-insensitively unique path",
            );
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                self.report.push_file(
                    child_rel,
                    "asset_io",
                    format!("cannot inspect `{child_rel}`: {err}"),
                    "ensure every entry in assets/ is a readable regular file or directory",
                );
                return;
            }
        };
        if meta.file_type().is_symlink() {
            self.report.push_file(
                child_rel,
                "asset_symlink",
                "symlinks are rejected in packages",
                "replace the symlink with a regular file",
            );
        } else if meta.is_dir() {
            self.walk(path, child_rel, depth + 1);
        } else if meta.is_file() {
            *self.budget.total_bytes = self.budget.total_bytes.saturating_add(meta.len());
            if *self.budget.total_bytes > EXPANDED_MAX_BYTES && !self.reported_expanded_limit {
                self.reported_expanded_limit = true;
                self.report.push_file(
                    child_rel,
                    "package_too_large",
                    format!("expanded package size exceeds {EXPANDED_LIMIT} bytes (64 MiB)"),
                    "shrink or remove large assets so total package size stays within 64 MiB",
                );
            }
            self.out.insert(child_rel.to_owned());
        } else {
            self.report.push_file(
                child_rel,
                "asset_non_regular",
                format!("non-regular filesystem object `{child_rel}` is rejected in packages"),
                "remove FIFOs, sockets, and device nodes from assets/",
            );
        }
    }
}

fn check_root_case_collisions(root: &Path, report: &mut Report) {
    // Reject case-colliding root package entries on case-sensitive filesystems
    // (e.g. `Plugin.json`, `PLUGIN.WASM`, `ASSETS`).
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut root_names: Vec<_> = entries.filter_map(Result::ok).collect();
    root_names.sort_by_key(|e| e.file_name());
    for entry in root_names {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "plugin.json" | "plugin.wasm" | "plugin.js" | "assets"
        ) && name != lower
        {
            report.push_file(
                &name,
                "duplicate_asset_path",
                format!("package entry `{name}` collides case-insensitively with `{lower}`"),
                "use exact lowercase names (`plugin.json`, `plugin.wasm`, `plugin.js`, `assets`)",
            );
        }
    }
}

pub(crate) fn collect_assets(
    root: &Path,
    budget: PackageBudget<'_>,
    report: &mut Report,
) -> BTreeSet<String> {
    check_root_case_collisions(root, report);

    let mut walker = AssetWalker {
        budget,
        reported_entry_limit: false,
        reported_expanded_limit: false,
        out: BTreeSet::new(),
        report,
    };
    let assets = root.join("assets");
    match std::fs::symlink_metadata(&assets) {
        Ok(meta) if meta.file_type().is_symlink() => walker.report.push_file(
            "assets",
            "asset_symlink",
            "assets/ must not be a symlink",
            "use a real directory",
        ),
        Ok(meta) if meta.is_dir() => {
            if !walker.record_entry("assets") {
                return walker.out;
            }
            if !walker.budget.seen_lower.insert("assets".to_owned()) {
                walker.report.push_file(
                    "assets",
                    "duplicate_asset_path",
                    "case-insensitive duplicate package entry `assets`",
                    "ensure only one `assets` directory exists",
                );
            }
            walker.walk(&assets, "assets", 1);
        }
        Ok(_) => walker.report.push_file(
            "assets",
            "asset_non_regular",
            "assets must be a directory",
            "replace `assets` with a directory or remove it",
        ),
        Err(_) => {}
    }
    walker.out
}
