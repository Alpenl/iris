//! Local V2 author builds and archives. Pin optional independent approvals to
//! the bytes inspected in memory. Supports declarative, Wasm, and script
//! (`plugin.js` / single-file JS / offline Deno-transpiled TS/JSX/TSX) packages
//! with ZERO script execution during `check`, `build` and `pack`.
mod envelope;
mod review;

pub(super) use review::check;

use crate::{
    Diagnostic, MANIFEST, PLUGIN_API_VERSION,
    author::Source,
    deno::{Deno, Failure},
    input::{self, InputError, PinnedFile, Template},
    package::{self, Display, Files, SCRIPT_ENTRY, WASM_ENTRY},
    starter,
};
use iris_api::{
    ApiVersion, ENTRY_LIMIT, EXPANDED_LIMIT, PACKAGE_LIMIT, WASM_LIMIT, v2::MESSAGE_LIMIT,
    validate_package_path, validate_safe_svg,
};
use iris_script::Limits as ScriptLimits;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn reject(field: &str, reason: &'static str) -> Diagnostic {
    let hint = match field {
        "sha256" => {
            "Compare the selected bytes to an independently reviewed SHA-256 before retrying."
        }
        "wasm_sha256" => "Check the module digest from the selected build, not the ZIP digest.",
        "wasm" => "Use either the project's plugin.wasm or a separately built local module.",
        "output" => {
            "Choose a new directory outside packaged assets with a writable existing parent."
        }
        "version" => "Use a strict version triplet. New packages use 0.0.x.",
        _ => {
            "Use a V2 project or script starter with regular local assets and an optional plugin.wasm or plugin.js."
        }
    };
    Diagnostic::new("archive", field, "IRIS-PLUGIN-004", reason, hint)
}

fn invalid() -> Diagnostic {
    reject(
        "zip",
        "expected a bounded single-disk Stored ZIP with consistent headers",
    )
}

fn limit(name: &str) -> usize {
    match name {
        MANIFEST => MESSAGE_LIMIT,
        WASM_ENTRY => WASM_LIMIT,
        SCRIPT_ENTRY => ScriptLimits::default().max_source_bytes,
        _ => EXPANDED_LIMIT,
    }
}

fn check_asset(name: &str, data: &[u8]) -> Result<(), Diagnostic> {
    let lower = name.to_ascii_lowercase();
    if [".exe", ".dll", ".so", ".dylib"]
        .iter()
        .any(|ext| lower.ends_with(ext))
        || data.starts_with(b"MZ")
        || data.starts_with(b"\x7fELF")
        || matches!(
            data.get(..4),
            Some(
                b"\xcf\xfa\xed\xfe"
                    | b"\xfe\xed\xfa\xcf"
                    | b"\xce\xfa\xed\xfe"
                    | b"\xfe\xed\xfa\xce"
                    | b"\xca\xfe\xba\xbe"
            )
        )
    {
        return Err(reject("assets", "native program in packaged assets"));
    }
    if lower.ends_with(".svg") {
        validate_safe_svg(data).map_err(|_| reject("assets", "invalid packaged SVG"))?;
    }
    Ok(())
}

/// Count files and directories, including unnamed-by-manifest assets. Check
/// every prefix to reject file/child conflicts and case aliases on any OS.
#[derive(Default)]
struct Inventory {
    paths: BTreeMap<String, bool>,
    files: Files,
    bytes: usize,
}

impl Inventory {
    /// The author chooses the build artifact. Never discover it from Cargo
    /// settings or overwrite a module already present in the source tree.
    fn add_wasm(&mut self, module: &PinnedFile) -> Result<(), Diagnostic> {
        let entry = WASM_ENTRY;
        if self.files.contains_key(entry) {
            return Err(reject("wasm", "the project already contains plugin.wasm"));
        }
        if self.files.contains_key(SCRIPT_ENTRY) {
            return Err(reject(
                "wasm",
                "cannot combine plugin.wasm with a plugin.js package",
            ));
        }
        self.path(entry, false)?;
        let bytes = input::read(&module.path, self.remaining(entry)).map_err(|error| {
            let mut issue = Diagnostic::input("archive", "wasm", error);
            issue.hint = "Select a local regular Wasm file within the package and module limits.";
            issue
        })?;
        if sha256(&bytes) != module.sha256 {
            return Err(reject(
                "wasm_sha256",
                "selected Wasm module digest mismatch",
            ));
        }
        self.insert(entry.to_owned(), bytes)
    }

    fn path(&mut self, name: &str, dir: bool) -> Result<(), Diagnostic> {
        let selected = match name {
            MANIFEST | WASM_ENTRY | SCRIPT_ENTRY => !dir,
            "assets" => dir,
            _ => name.starts_with("assets/"),
        };
        if !selected
            || name.ends_with('/')
            || validate_package_path(name).is_err()
            || self.paths.len() >= ENTRY_LIMIT
            || self.paths.insert(name.to_ascii_lowercase(), dir).is_some()
        {
            return Err(reject(
                "path",
                "invalid, duplicate or excessive archive paths",
            ));
        }
        // SDK validate-manifest counts assets/ as directory one. Stored
        // archives need not have separate records for these directories.
        if name.matches('/').count() + usize::from(dir) > 16 {
            return Err(reject(
                "assets",
                "asset paths may contain at most 16 directories including assets",
            ));
        }
        Ok(())
    }

    fn remaining(&self, name: &str) -> usize {
        limit(name)
            .min(EXPANDED_LIMIT - self.bytes)
            .min(PACKAGE_LIMIT - self.bytes)
    }

    fn insert(&mut self, name: String, data: Vec<u8>) -> Result<(), Diagnostic> {
        if name.starts_with("assets/") {
            check_asset(&name, &data)?;
        }
        self.bytes += data.len();
        self.files.insert(name, data);
        Ok(())
    }

    fn finish(self) -> Result<Files, Diagnostic> {
        if self.files.contains_key(WASM_ENTRY) && self.files.contains_key(SCRIPT_ENTRY) {
            return Err(reject(
                "entry",
                "package cannot contain both plugin.wasm and plugin.js",
            ));
        }
        // Account for implicit parents once, even if a ZIP records a
        // directory after its children or many files share a directory.
        let mut implicit = BTreeSet::new();
        for path in self.paths.keys() {
            for (index, _) in path.match_indices('/') {
                let parent = &path[..index];
                match self.paths.get(parent) {
                    Some(false) => {
                        return Err(reject("path", "a file cannot contain a child entry"));
                    }
                    Some(true) => (),
                    None => {
                        implicit.insert(parent);
                        if self.paths.len() + implicit.len() > ENTRY_LIMIT {
                            return Err(reject("path", "too many archive files and directories"));
                        }
                    }
                }
            }
        }
        Ok(self.files)
    }

    fn collect(&mut self, root: &Path, folder: &str) -> Result<(), Diagnostic> {
        let error = || reject("path", "unreadable source or linked project entry");
        for item in fs::read_dir(root.join(folder)).map_err(|_| error())? {
            let item = item.map_err(|_| error())?;
            let leaf = item.file_name();
            if folder.is_empty()
                && ![MANIFEST, WASM_ENTRY, SCRIPT_ENTRY, "assets"]
                    .iter()
                    .any(|key| leaf.eq_ignore_ascii_case(key))
            {
                continue;
            }
            let leaf = leaf.to_str().ok_or_else(error)?;
            let name = if folder.is_empty() {
                leaf.to_owned()
            } else {
                format!("{folder}/{leaf}")
            };
            let file = input::reference(root, &name).map_err(|_| error())?;
            let is_dir = input::metadata(&file).map_err(|_| error())?.is_dir();
            self.path(&name, is_dir)?;
            if is_dir {
                self.collect(root, &name)?;
            } else {
                let data = input::read(&file, self.remaining(&name))
                    .map_err(|e| Diagnostic::input("archive", "source", e))?;
                self.insert(name, data)?;
            }
        }
        Ok(())
    }
}

fn encode(files: &Files) -> Result<Vec<u8>, Diagnostic> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let epoch = DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).map_err(|_| invalid())?;
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(epoch)
        .unix_permissions(0o644);
    for (name, data) in files {
        zip.start_file(name, options).map_err(|_| invalid())?;
        zip.write_all(data).map_err(|_| invalid())?;
    }
    let data = zip.finish().map_err(|_| invalid())?.into_inner();
    if data.len() > PACKAGE_LIMIT {
        return Err(Diagnostic::input("archive", "size", InputError::TooLarge));
    }
    Ok(data)
}

fn decode(data: &[u8]) -> Result<Files, Diagnostic> {
    let count = envelope::count(data, ENTRY_LIMIT).ok_or_else(invalid)?;
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|_| invalid())?;
    if zip.len() != count || zip.offset() != 0 || zip.validate_header_consistency().is_err() {
        return Err(invalid());
    }
    let mut inventory = Inventory::default();
    for index in 0..count {
        let mut file = zip.by_index(index).map_err(|_| invalid())?;
        let raw = std::str::from_utf8(file.name_raw()).map_err(|_| invalid())?;
        let directory = raw.ends_with('/');
        let name = raw.strip_suffix('/').unwrap_or(raw).to_owned();
        inventory.path(&name, directory)?;
        if file.encrypted()
            || file.compression() != CompressionMethod::Stored
            || file.compressed_size() != file.size()
            || file.unix_mode().is_some_and(|v| {
                let kind = v & 0o170000;
                kind != 0 && kind != if directory { 0o040000 } else { 0o100000 }
            })
        {
            return Err(invalid());
        }
        if file.size() > inventory.remaining(&name) as u64 || (directory && file.size() != 0) {
            return Err(Diagnostic::input("archive", "size", InputError::TooLarge));
        }
        let mut bytes = vec![0; file.size() as usize];
        file.read_exact(&mut bytes).map_err(|_| invalid())?;
        // Trigger ZIP's CRC check, including on empty files.
        if file.read(&mut [0]).map_err(|_| invalid())? != 0 {
            return Err(invalid());
        }
        if !directory {
            inventory.insert(name, bytes)?;
        }
    }
    inventory.finish()
}

pub(crate) fn sha256(data: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest(&SHA256, data).as_ref() {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub(super) struct Checked {
    pub wire: Value,
    pub report: Value,
    pub script_source: Option<String>,
}

fn verify(
    data: &[u8],
    expected: Option<&str>,
    display: Option<&mut Display>,
) -> Result<Checked, Diagnostic> {
    let hash = sha256(data);
    if expected.is_some_and(|approved| approved != hash) {
        return Err(reject(
            "sha256",
            "archive differs from the independently selected digest",
        ));
    }
    let files = decode(data)?;
    let wire = package::inspect_archive(&files, display)?;
    let wasm_check = if files.contains_key(WASM_ENTRY) {
        "sections_imports_exports"
    } else {
        "no_entry"
    };
    let script_source = files
        .get(SCRIPT_ENTRY)
        .map(|bytes| std::str::from_utf8(bytes).map(str::to_owned))
        .transpose()
        .map_err(|_| reject("entry", "plugin.js must be valid UTF-8"))?;
    let mut report = json!({
        "ok":true, "scope":"local_v2_archive", "api_version":PLUGIN_API_VERSION,
        "id":wire["id"], "version":wire["version"], "minimum_api":wire["api_version"],
        "wasm_check":wasm_check,
        "contributions":review::contributions(&wire).into_keys().collect::<Vec<_>>(),
        "preview_blocker":crate::screen::preview_permissions(&wire).err(),
        "permissions":wire.get("permissions").cloned().unwrap_or_else(||json!([])),
        "sha256":hash, "digest_matched":expected.is_some(), "size":data.len(), "entries":files.len(),
        "verification":"UNVERIFIED", "publishable":false, "signed":false,
        "runtime_executed":false, "grants":[], "diagnostics":[]
    });
    if script_source.is_some() {
        report["script_check"] = json!("compiled_ast_sandbox");
        report["entry"] = json!(SCRIPT_ENTRY);
    }
    package::mark_viewer(&mut report, &wire);
    Ok(Checked {
        wire,
        report,
        script_source,
    })
}

pub(super) fn open(
    path: &Path,
    expected: Option<&str>,
    display: Option<&mut Display>,
) -> Result<Checked, Diagnostic> {
    let data =
        input::read(path, PACKAGE_LIMIT).map_err(|e| Diagnostic::input("archive", "path", e))?;
    verify(&data, expected, display)
}

fn canonical_manifest_bytes(
    mut manifest: Value,
) -> Result<(String, ApiVersion, Vec<u8>), Diagnostic> {
    let version = manifest["version"].as_str().and_then(ApiVersion::parse);
    let Some(
        version @ ApiVersion {
            major: 0, minor: 0, ..
        },
    ) = version
    else {
        return Err(reject(
            "version",
            "new author packages require a strict 0.0.x version",
        ));
    };
    let id = manifest["id"].as_str().ok_or_else(invalid)?.to_owned();
    manifest.sort_all_objects();
    let mut canonical = serde_json::to_vec(&manifest).map_err(|_| invalid())?;
    canonical.push(b'\n');
    if canonical.len() > MESSAGE_LIMIT {
        return Err(Diagnostic::input(MANIFEST, "size", InputError::TooLarge));
    }
    Ok((id, version, canonical))
}

fn prepare_files(
    source: &Source,
    wasm: Option<&PinnedFile>,
    deno: Option<&Path>,
) -> Result<(Files, Value, String, ApiVersion), Diagnostic> {
    if source.kind == Template::Config {
        let mut inventory = Inventory::default();
        inventory.collect(&source.root, "")?;
        if let Some(module) = wasm {
            inventory.add_wasm(module)?;
        }
        let mut files = inventory.finish()?;
        let manifest = package::inspect_archive(&files, None)?;
        let (id, version, canonical) = canonical_manifest_bytes(manifest.clone())?;
        files.insert(MANIFEST.to_owned(), canonical);
        return Ok((files, manifest, id, version));
    }

    if wasm.is_some() {
        return Err(reject(
            "wasm",
            "--wasm can only be supplied for a V2 plugin.json declaring plugin.wasm",
        ));
    }

    let data = input::read(&source.path, MESSAGE_LIMIT)
        .map_err(|err| Diagnostic::input(source.name(), "$", err))?;
    let tool = if source.kind.requires_pins() || deno.is_some() {
        Some(Deno::open(
            deno.ok_or(Failure::Untrusted)?,
            &source.root,
            source.kind,
        )?)
    } else {
        None
    };
    let prepared = source.prepare_script(&data, tool.as_ref())?;
    let (id, version, canonical) = canonical_manifest_bytes(prepared.manifest.clone())?;
    let mut inventory = Inventory::default();
    inventory.path(MANIFEST, false)?;
    inventory.insert(MANIFEST.to_owned(), canonical)?;
    inventory.path(SCRIPT_ENTRY, false)?;
    inventory.insert(SCRIPT_ENTRY.to_owned(), prepared.js_source.into_bytes())?;
    let files = inventory.finish()?;
    let manifest = package::inspect_archive(&files, None)?;
    Ok((files, manifest, id, version))
}

fn resolve_fresh_output(root: &Path, out: &Path) -> Result<std::path::PathBuf, Diagnostic> {
    let denied = || {
        reject(
            "output",
            "cannot create a fresh output directory or write the candidate",
        )
    };
    let parent = starter::parent(out);
    if !input::metadata(parent).is_ok_and(|m| m.is_dir()) {
        return Err(denied());
    }
    let dir = parent
        .canonicalize()
        .map_err(|_| denied())?
        .join(out.file_name().ok_or_else(denied)?);
    if let Ok(rel) = dir.strip_prefix(root.canonicalize().map_err(|_| denied())?)
        && let Some(first) = rel.iter().next()
        && [MANIFEST, WASM_ENTRY, SCRIPT_ENTRY, "assets"]
            .iter()
            .any(|key| first.eq_ignore_ascii_case(key))
    {
        return Err(reject("output", "output would modify packaged input"));
    }
    Ok(dir)
}

fn write_candidate(root: &Path, out: &Path, filename: &str, data: &[u8]) -> Result<(), Diagnostic> {
    let denied = || {
        reject(
            "output",
            "cannot create a fresh output directory or write the candidate",
        )
    };
    let dir = resolve_fresh_output(root, out)?;
    let archive = dir.join(filename);
    let sums = dir.join("SHA256SUMS");
    let line = format!("{}  {filename}\n", sha256(data));
    fs::create_dir(&dir).map_err(|_| denied())?;
    let result = (|| {
        starter::write_new(&archive, data).map_err(|_| denied())?;
        if input::read(&archive, data.len()).as_deref() != Ok(data) {
            return Err(reject("sha256", "written archive failed readback"));
        }
        starter::write_new(&sums, line.as_bytes()).map_err(|_| denied())
    })();
    if result.is_err() {
        if input::read(&archive, data.len()).as_deref() == Ok(data) {
            let _ = fs::remove_file(&archive);
        }
        let _ = fs::remove_dir(&dir);
    }
    result
}

/// Build an unpacked V2 package directory (`plugin.json` + compiled `plugin.js` / `plugin.wasm` +
/// optional `assets/` + `SHA256SUMS`) with ZERO script execution.
pub(super) fn build(path: &Path, out: &Path, deno: Option<&Path>) -> Result<Value, Diagnostic> {
    let source = Source::resolve(path)?;
    let (files, manifest, id, version) = prepare_files(&source, None, deno)?;
    let dir = resolve_fresh_output(&source.root, out)?;
    let denied = || {
        reject(
            "output",
            "cannot create a fresh output directory or write the build output",
        )
    };
    fs::create_dir(&dir).map_err(|_| denied())?;
    let mut written = Vec::new();
    let mut sums = String::new();
    let write_result = (|| -> Result<(), Diagnostic> {
        for (name, data) in &files {
            let target = dir.join(name);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|_| denied())?;
            }
            starter::write_new(&target, data).map_err(|_| denied())?;
            written.push(target);
            use std::fmt::Write;
            let _ = writeln!(sums, "{}  {name}", sha256(data));
        }
        let sums_path = dir.join("SHA256SUMS");
        starter::write_new(&sums_path, sums.as_bytes()).map_err(|_| denied())?;
        written.push(sums_path);
        Ok(())
    })();
    if let Err(err) = write_result {
        for file in written.into_iter().rev() {
            let _ = fs::remove_file(file);
        }
        let _ = fs::remove_dir_all(&dir);
        return Err(err);
    }
    let mut report = json!({
        "ok": true,
        "scope": "local_v2_build",
        "api_version": PLUGIN_API_VERSION,
        "id": id,
        "version": version.to_string(),
        "minimum_api": manifest["api_version"],
        "entry": manifest["entry"],
        "permissions": manifest.get("permissions").cloned().unwrap_or_else(|| json!([])),
        "files": files.keys().collect::<Vec<_>>(),
        "entries": files.len(),
        "verification": "UNVERIFIED",
        "publishable": false,
        "signed": false,
        "runtime_executed": false,
        "grants": [],
        "diagnostics": [],
    });
    if let Some(js) = files.get(SCRIPT_ENTRY) {
        report["script_check"] = json!("compiled_ast_sandbox");
        report["script_sha256"] = json!(sha256(js));
    }
    package::mark_viewer(&mut report, &manifest);
    Ok(report)
}

pub(super) fn pack(
    path: &Path,
    out: &Path,
    wasm: Option<&PinnedFile>,
    deno: Option<&Path>,
) -> Result<Value, Diagnostic> {
    let source = Source::resolve(path)?;
    let (files, _manifest, id, version) = prepare_files(&source, wasm, deno)?;
    let filename = format!("{id}-v{version}.irisplugin");
    let data = encode(&files)?;
    drop(files);
    // Validate the exact ZIP being offered, without consulting the project.
    let mut result = verify(&data, None, None)?.report;
    write_candidate(&source.root, out, &filename, &data)?;
    result["scope"] = json!("local_v2_pack");
    result["archive"] = json!(filename);
    if let Some(module) = wasm {
        result["wasm_sha256"] = json!(module.sha256);
        result["wasm_digest_matched"] = json!(true);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_digest_cannot_authorize_a_malformed_viewer_manifest() {
        // Build the container directly, bypassing pack's source checks.
        let valid = json!({
            "id":"demo.reader","name":"Reader","version":"0.0.1",
            "protocol":2,"abi":2,"api_version":"0.0.10","entry":"plugin.wasm",
            "permissions":["read_selected_resource"],"viewer":{"experiment":1,"extensions":["txt"]}
        });
        for (field, value) in [
            ("api_version", json!("0.0.9")),
            ("permissions", json!([])),
            ("viewer", json!({"experiment":1,"extensions":[".txt"]})),
            (
                "viewer",
                json!({"experiment":1,"extensions":["txt"],"unknown":[]}),
            ),
            ("viewer", Value::Null),
        ] {
            let mut wire = valid.clone();
            wire[field] = value;
            let bytes = encode(&Files::from([
                (MANIFEST.to_owned(), serde_json::to_vec(&wire).unwrap()),
                (WASM_ENTRY.to_owned(), crate::wasm::minimal_v2_module()),
            ]))
            .unwrap();
            let Err(issue) = verify(&bytes, Some(&sha256(&bytes)), None) else {
                panic!("invalid viewer accepted for {field}");
            };
            assert_eq!(issue.field, field);
        }
    }

    #[test]
    fn archive_rejects_mixed_wasm_and_script_entries() {
        let manifest = json!({
            "id":"demo.mixed","name":"Mixed","version":"0.0.1",
            "protocol":2,"abi":2,"api_version":"0.0.10","entry":"plugin.js",
            "permissions":["notifications"]
        });
        let bytes = encode(&Files::from([
            (MANIFEST.to_owned(), serde_json::to_vec(&manifest).unwrap()),
            (WASM_ENTRY.to_owned(), crate::wasm::minimal_v2_module()),
            (
                SCRIPT_ENTRY.to_owned(),
                b"export function run(iris) { iris.ui.toast('hi'); }".to_vec(),
            ),
        ]))
        .unwrap();
        let err = verify(&bytes, None, None)
            .err()
            .expect("mixed entries must fail");
        assert_eq!(err.field, "entry");
    }
}
