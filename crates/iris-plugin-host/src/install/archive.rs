//! Decode in memory. No archive path is ever used as an installation path.
mod directory;

use super::InstallError;
use crate::manifest::{PackageEntry, SCRIPT_ENTRY, WASM_ENTRY, parse_manifest};
use iris_api::{
    DerivedWorkbenchScope, ENTRY_LIMIT, EXPANDED_LIMIT, LocaleCatalog, PACKAGE_LIMIT, WASM_LIMIT,
    WorkbenchRole, WorkbenchValidationContext, WorkbenchViewDoc,
    v2::{MESSAGE_LIMIT, Manifest},
};
use iris_base::bounded_json;
use iris_script::{CompiledModule, Limits as ScriptLimits};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
};
use zip::{CompressionMethod, ZipArchive};

type Files = BTreeMap<String, Vec<u8>>;

pub(super) struct Inspected {
    pub(super) manifest: Manifest,
    pub(super) raw_manifest: Vec<u8>,
    pub(super) workspace: Option<Box<WorkbenchViewDoc>>,
}

pub(super) fn inspect(bytes: &[u8]) -> Result<Inspected, InstallError> {
    inspect_files(unpack(bytes, ENTRY_LIMIT)?)
}

pub(super) fn unpack(bytes: &[u8], entry_limit: usize) -> Result<Files, InstallError> {
    use InstallError::{Archive, Limit, UnsafePath};
    if bytes.len() > PACKAGE_LIMIT {
        return Err(Limit);
    }
    let count = directory::entry_count(bytes, entry_limit.min(ENTRY_LIMIT)).ok_or(Archive)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| Archive)?;
    if archive.len() != count {
        return Err(Archive);
    }

    let mut remaining = EXPANDED_LIMIT;
    let mut paths = BTreeMap::new();
    let mut files = Files::new();
    for i in 0..count {
        let mut entry = archive.by_index(i).map_err(|_| Archive)?;
        let name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| UnsafePath)?
            .to_owned();
        iris_api::validate_package_path(&name).map_err(|_| UnsafePath)?;
        let directory = name.ends_with('/');
        let key = name.trim_end_matches('/').to_ascii_lowercase();
        if paths.insert(key, directory).is_some()
            || !(name.starts_with("assets/")
                || matches!(name.as_str(), "plugin.json" | WASM_ENTRY | SCRIPT_ENTRY))
        {
            return Err(UnsafePath);
        }
        if !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) || entry.unix_mode().is_some_and(|mode| {
            let kind = mode & 0o170000;
            kind != 0 && kind != if directory { 0o040000 } else { 0o100000 }
        }) {
            return Err(Archive);
        }
        let script_limit = ScriptLimits::default().max_source_bytes;
        let limit = match name.as_str() {
            _ if directory => 0,
            "plugin.json" => MESSAGE_LIMIT,
            WASM_ENTRY => WASM_LIMIT,
            SCRIPT_ENTRY => script_limit,
            _ => EXPANDED_LIMIT,
        };
        if entry.size() > limit.min(remaining) as u64 {
            return Err(Limit);
        }
        let mut data = vec![0; entry.size() as usize];
        entry.read_exact(&mut data).map_err(|_| Archive)?;
        // Force the CRC and EOF check without growing on a false size.
        if entry.read(&mut [0]).map_err(|_| Archive)? != 0 {
            return Err(Archive);
        }
        remaining -= data.len();
        if directory {
            continue;
        }
        if name == WASM_ENTRY && !data.starts_with(b"\0asm\x01\0\0\0") {
            return Err(Archive);
        }
        if name == SCRIPT_ENTRY {
            if data.starts_with(b"\0asm") {
                return Err(Archive);
            }
            if std::str::from_utf8(&data).is_err() {
                return Err(Archive);
            }
        }
        if name.starts_with("assets/") {
            check_asset(&name, &data)?;
        }
        files.insert(name, data);
    }
    for name in paths.keys() {
        for (i, _) in name.match_indices('/') {
            if paths.get(&name[..i]) == Some(&false) {
                return Err(UnsafePath);
            }
        }
    }
    Ok(files)
}

pub(super) fn inspect_files(mut files: Files) -> Result<Inspected, InstallError> {
    use InstallError::Archive;
    let raw = files.remove("plugin.json").ok_or(Archive)?;
    let manifest = parse_manifest(&raw).map_err(InstallError::Manifest)?;
    let entry = PackageEntry::from_manifest(&manifest).map_err(InstallError::Manifest)?;
    let has_wasm = files.contains_key(WASM_ENTRY);
    let has_script = files.contains_key(SCRIPT_ENTRY);
    match entry {
        PackageEntry::Declarative => {
            if has_wasm || has_script {
                return Err(Archive);
            }
        }
        PackageEntry::Wasm => {
            if !has_wasm || has_script {
                return Err(Archive);
            }
        }
        PackageEntry::Script => {
            if !has_script || has_wasm {
                return Err(Archive);
            }
            let script_bytes = files.get(SCRIPT_ENTRY).ok_or(Archive)?;
            let limits = ScriptLimits::default();
            if script_bytes.len() > limits.max_source_bytes {
                return Err(InstallError::Limit);
            }
            let source = std::str::from_utf8(script_bytes).map_err(|_| Archive)?;
            if source.trim().is_empty() {
                return Err(Archive);
            }
            // Static parse & sandbox validation ONLY — zero execution during install/load!
            let compiled = CompiledModule::compile(source, &limits).map_err(|_| Archive)?;
            if compiled.entry_exports().is_empty() {
                return Err(Archive);
            }
        }
    }
    let workspace = validate_assets(&manifest, &files)?;
    Ok(Inspected {
        manifest,
        raw_manifest: raw,
        workspace,
    })
}

fn check_asset(name: &str, bytes: &[u8]) -> Result<(), InstallError> {
    let lower = name.to_ascii_lowercase();
    if [".exe", ".dll", ".so", ".dylib"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
        || bytes.starts_with(b"MZ")
        || bytes.starts_with(b"\x7fELF")
        || matches!(
            bytes.get(..4),
            Some(
                b"\xcf\xfa\xed\xfe"
                    | b"\xfe\xed\xfa\xcf"
                    | b"\xce\xfa\xed\xfe"
                    | b"\xfe\xed\xfa\xce"
                    | b"\xca\xfe\xba\xbe"
            )
        )
    {
        return Err(InstallError::Archive);
    }
    if lower.ends_with(".svg") {
        iris_api::validate_safe_svg(bytes).map_err(|_| InstallError::Asset)?;
    }
    Ok(())
}

fn validate_assets(
    manifest: &Manifest,
    files: &Files,
) -> Result<Option<Box<WorkbenchViewDoc>>, InstallError> {
    use InstallError::Asset;
    let read = |path: &str| files.get(path).ok_or(Asset);
    let mut default_keys = BTreeSet::new();
    if let Some(locales) = &manifest.locales {
        for (tag, file) in &locales.files {
            let catalog: LocaleCatalog =
                bounded_json::decode_exact(read(file)?, MESSAGE_LIMIT).map_err(|_| Asset)?;
            catalog.validate().map_err(|_| Asset)?;
            if tag == &locales.default_locale {
                default_keys = catalog.key_set();
            }
        }
    }
    let mut ctx = WorkbenchValidationContext {
        source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
        role: WorkbenchRole::Main,
        auxiliary_ids: BTreeSet::new(),
        available_assets: Some(
            files
                .keys()
                .filter(|p| p.starts_with("assets/"))
                .cloned()
                .collect(),
        ),
        default_locale_keys: Some(default_keys),
    };
    let mut combined = DerivedWorkbenchScope::default();
    let mut workspace = None;
    let mut view = |path: &str,
                    context: &WorkbenchValidationContext|
     -> Result<WorkbenchViewDoc, InstallError> {
        let doc: WorkbenchViewDoc =
            bounded_json::decode_exact(read(path)?, MESSAGE_LIMIT).map_err(|_| Asset)?;
        let scope = doc
            .validate_for_api(path, context, manifest.api_version.as_deref())
            .map_err(|_| Asset)?;
        if (scope.has_content_panel && !manifest.has_content_api())
            || !combined.region_ids.is_disjoint(&scope.region_ids)
        {
            return Err(Asset);
        }
        combined
            .component
            .merge(&scope.component, path)
            .map_err(|_| Asset)?;
        combined.region_ids.extend(scope.region_ids);
        Ok(doc)
    };
    if let Some(workbench) = &manifest.workbench {
        ctx.auxiliary_ids = workbench.auxiliary_id_set();
        workspace = Some(Box::new(view(&workbench.view, &ctx)?));
        ctx.role = WorkbenchRole::Auxiliary;
        for auxiliary in &workbench.auxiliary {
            view(&auxiliary.view, &ctx)?;
        }
        for path in workbench.icons.values() {
            read(path)?;
        }
    }
    ctx.role = manifest.component_role();
    ctx.auxiliary_ids.clear();
    for slot in &manifest.component_slots {
        view(&slot.view, &ctx)?;
    }
    for path in manifest
        .workbench
        .iter()
        .flat_map(|w| w.fonts.values())
        .chain(manifest.theme.iter().flat_map(|t| t.fonts.values()))
    {
        iris_api::validate_sfnt_font(read(path)?).map_err(|_| Asset)?;
    }
    Ok(workspace)
}
