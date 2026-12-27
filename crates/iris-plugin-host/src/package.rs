//! Validate a complete package before allowing compilation or installation.
mod assets;
mod bundle;
pub(crate) use assets::{AssetStore, PackageAssetMap};
pub use bundle::ValidatedWorkbenchBundle;
use iris_api::{
    DerivedWorkbenchScope, WorkbenchDiagnostic,
    v2::{ErrorCode, MESSAGE_LIMIT, Manifest},
};
use ring::digest::{Context, SHA256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
    path::Path,
    sync::Arc,
};

pub(crate) use iris_api::{ENTRY_LIMIT, EXPANDED_LIMIT, PACKAGE_LIMIT, WASM_LIMIT};

pub(super) fn wb_diag(
    file: impl Into<String>,
    path: impl Into<String>,
    code: &'static str,
    message: impl Into<String>,
) -> WorkbenchDiagnostic {
    WorkbenchDiagnostic {
        file: file.into(),
        path: path.into(),
        code,
        message: message.into(),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PackageError {
    pub code: ErrorCode,
    pub diagnostics: Vec<WorkbenchDiagnostic>,
}

impl PackageError {
    fn code_only(code: ErrorCode) -> Self {
        Self {
            code,
            diagnostics: Vec::new(),
        }
    }

    fn single(
        code: ErrorCode,
        file: impl Into<String>,
        path: impl Into<String>,
        diag_code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            diagnostics: vec![wb_diag(file, path, diag_code, message)],
        }
    }

    pub(crate) fn format_summary(&self) -> Option<String> {
        (!self.diagnostics.is_empty()).then(|| {
            self.diagnostics
                .iter()
                .take(8)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        })
    }
}

/// Structured offline validation report returned by [`check_archive_bytes`] and
/// [`check_archive_path_with_options`] (used by `iris --check-plugin-archive`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveCheckReport {
    pub valid: bool,
    pub plugin_id: Option<String>,
    pub version: Option<String>,
    pub content_digest: Option<[u8; 32]>,
    pub derived_scope: Option<DerivedWorkbenchScope>,
    pub diagnostics: Vec<WorkbenchDiagnostic>,
    pub error_code: Option<ErrorCode>,
}

impl ArchiveCheckReport {
    fn failed(code: ErrorCode, diagnostics: Vec<WorkbenchDiagnostic>) -> Self {
        Self {
            valid: false,
            plugin_id: None,
            version: None,
            content_digest: None,
            derived_scope: None,
            diagnostics,
            error_code: Some(code),
        }
    }
}

pub(crate) struct Package {
    pub manifest: Manifest,
    pub digest: [u8; 32],
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    assets: PackageAssetMap,
    files: BTreeMap<String, Arc<[u8]>>,
    _reservation: Option<super::ledger::Reservation>,
}

#[derive(Clone)]
pub(crate) struct OfficialPin {
    pub(crate) version: String,
    pub(crate) archive: [u8; 32],
    pub(crate) content: [u8; 32],
}

pub(crate) type OfficialPins = BTreeMap<String, OfficialPin>;

#[derive(Clone, Copy)]
pub(crate) enum Provenance<'a> {
    User,
    /// Constructed from the bundled index, never from package contents.
    Bundled(&'a OfficialPins),
    /// Content-addressed read-only asset lookup pinned to an exact verified digest.
    AssetLookup([u8; 32]),
    /// Offline CLI archive check only (`check_archive_bytes`); never grants execution.
    ArchiveCheck,
}

pub(crate) fn validate_path(name: &str) -> Result<(), ErrorCode> {
    iris_api::validate_package_path(name).map_err(|_| ErrorCode::InvalidArgument)
}

impl Package {
    pub(crate) fn account(
        mut self,
        ledger: &super::ledger::Ledger,
        owner: &str,
    ) -> Result<Self, ErrorCode> {
        let bytes = self
            .files
            .iter()
            .map(|(name, bytes)| name.capacity() + bytes.len() + 512)
            .sum::<usize>()
            + self
                .assets
                .keys()
                .map(|name| name.capacity() + 64)
                .sum::<usize>()
            + MESSAGE_LIMIT * 32;
        self._reservation =
            Some(ledger.reserve(owner, &[(super::ledger::Resource::HostBytes, bytes as u64)])?);
        Ok(self)
    }

    fn extract_zip_files_inner(
        bytes: &[u8],
        mut budget: Option<(&mut super::ledger::Reservation, usize)>,
    ) -> Result<BTreeMap<String, Arc<[u8]>>, ErrorCode> {
        if bytes.len() > PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        preflight_zip(bytes)?;
        let mut archive =
            zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| ErrorCode::InvalidArgument)?;
        if archive.len() > ENTRY_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut files = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut total = 0usize;
        for index in 0..archive.len() {
            let mut file = archive
                .by_index(index)
                .map_err(|_| ErrorCode::InvalidArgument)?;
            let name = std::str::from_utf8(file.name_raw())
                .map_err(|_| ErrorCode::InvalidArgument)?
                .to_owned();
            validate_path(&name)?;
            let normalized = name.trim_end_matches('/').to_ascii_lowercase();
            if !names.insert(normalized) {
                return Err(ErrorCode::InvalidArgument);
            }
            if !matches!(
                file.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            ) || file
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000 | 0o040000))
            {
                return Err(ErrorCode::Unsupported);
            }
            if name.ends_with('/') {
                if file.size() != 0 {
                    return Err(ErrorCode::InvalidArgument);
                }
                continue;
            }
            if file.unix_mode().is_some_and(|m| m & 0o170000 == 0o040000) {
                return Err(ErrorCode::InvalidArgument);
            }
            let limit = file_limit(&name).min(EXPANDED_LIMIT - total);
            if file.size() > limit as u64 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let entry_len = file.size() as usize;
            if let Some((ref mut reservation, archive_bytes)) = budget {
                let needed = archive_bytes
                    .saturating_add(total)
                    .saturating_add(entry_len)
                    .saturating_add(65_536);
                reservation.replace(&[(super::ledger::Resource::HostBytes, needed as u64)])?;
            }
            // Probe EOF/CRC without growing an already full output buffer.
            let mut data = vec![0; entry_len];
            file.read_exact(&mut data)
                .map_err(|_| ErrorCode::InvalidArgument)?;
            let mut extra = [0];
            if file
                .read(&mut extra)
                .map_err(|_| ErrorCode::InvalidArgument)?
                != 0
            {
                return Err(ErrorCode::InvalidArgument);
            }
            total += data.len();
            files.insert(name, Arc::<[u8]>::from(data));
        }
        Ok(files)
    }

    fn content_digest(files: &BTreeMap<String, Arc<[u8]>>) -> Result<[u8; 32], ErrorCode> {
        let mut hash = Context::new(&SHA256);
        for (path, bytes) in files {
            hash.update(&(path.len() as u64).to_le_bytes());
            hash.update(path.as_bytes());
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        hash.finish()
            .as_ref()
            .try_into()
            .map_err(|_| ErrorCode::Internal)
    }

    fn validate_file_paths(files: &BTreeMap<String, Arc<[u8]>>) -> Result<(), PackageError> {
        // Reject file/directory prefix collisions even on case-insensitive hosts.
        let folded: BTreeSet<_> = files.keys().map(|s| s.to_ascii_lowercase()).collect();
        for name in files.keys() {
            let mut path = name.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                if folded.contains(&parent.to_ascii_lowercase()) {
                    return Err(PackageError::single(
                        ErrorCode::InvalidArgument,
                        name.clone(),
                        "$",
                        "path_prefix_collision",
                        format!("path `{name}` collides with parent `{parent}`"),
                    ));
                }
                path = parent;
            }
            if name != "plugin.json" && name != "plugin.wasm" && !name.starts_with("assets/") {
                return Err(PackageError::single(
                    ErrorCode::Unsupported,
                    name.clone(),
                    "$",
                    "unsupported_package_entry",
                    format!(
                        "unexpected entry `{name}` (only plugin.json, plugin.wasm, and assets/* are allowed)"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Reads an already-installed content-addressed `.irisplugin` archive, verifies its
    /// single-pass canonical `content_digest == expected_digest`, and returns its immutable
    /// `assets/*` table without double-hashing or re-validating SFNT/SVG/JSON payloads.
    /// Charges right-sized transient decode memory directly against `owner`.
    pub(crate) fn extract_verified_assets(
        path: &Path,
        expected_digest: [u8; 32],
        owner: &str,
        ledger: &super::ledger::Ledger,
    ) -> Result<PackageAssetMap, ErrorCode> {
        let file = open_regular_nofollow(path)?;
        let file_len = file.metadata().map_err(|_| ErrorCode::IoError)?.len();
        if file_len > PACKAGE_LIMIT as u64 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let initial_reserve = (file_len as usize)
            .saturating_add(65_536)
            .min(PACKAGE_LIMIT + 65_536);
        let mut scratch = ledger.reserve(
            owner,
            &[(super::ledger::Resource::HostBytes, initial_reserve as u64)],
        )?;
        let bytes = read_bounded(file, PACKAGE_LIMIT)?;
        let files = Self::extract_zip_files_inner(&bytes, Some((&mut scratch, bytes.len())))?;
        Self::validate_file_paths(&files).map_err(|err| err.code)?;
        let computed = Self::content_digest(&files)?;
        if computed != expected_digest {
            return Err(ErrorCode::Denied);
        }
        let assets: BTreeMap<String, Arc<[u8]>> = files
            .into_iter()
            .filter(|(name, _)| name.starts_with("assets/"))
            .collect();
        Ok(Arc::new(assets))
    }

    pub(crate) fn from_zip(bytes: &[u8], provenance: Provenance<'_>) -> Result<Self, ErrorCode> {
        Self::from_zip_detailed(bytes, provenance).map_err(|err| err.code)
    }

    pub(crate) fn from_zip_detailed(
        bytes: &[u8],
        provenance: Provenance<'_>,
    ) -> Result<Self, PackageError> {
        // Pin the raw archive before extraction. The same entry must also
        // match the decoded identity, version and canonical content digest.
        let archive = if let Provenance::Bundled(pins) = provenance {
            let hash = ring::digest::digest(&SHA256, bytes);
            if !pins.values().any(|pin| pin.archive == hash.as_ref()) {
                return Err(PackageError::code_only(ErrorCode::Denied));
            }
            Some(hash)
        } else {
            None
        };
        let files = Self::extract_zip_files_inner(bytes, None).map_err(PackageError::code_only)?;
        Self::from_files_detailed(files, provenance, archive)
    }

    pub(crate) fn read_zip(path: &Path, provenance: Provenance<'_>) -> Result<Self, ErrorCode> {
        let file = open_regular_nofollow(path)?;
        let bytes = read_bounded(file, PACKAGE_LIMIT)?;
        Self::from_zip(&bytes, provenance)
    }

    fn from_files_detailed(
        files: BTreeMap<String, Arc<[u8]>>,
        provenance: Provenance<'_>,
        archive: Option<ring::digest::Digest>,
    ) -> Result<Self, PackageError> {
        Self::validate_file_paths(&files)?;
        let manifest_bytes = files.get("plugin.json").ok_or_else(|| {
            PackageError::single(
                ErrorCode::InvalidArgument,
                "plugin.json",
                "$",
                "missing_manifest",
                "package is missing required `plugin.json`",
            )
        })?;
        let manifest: Manifest =
            iris_core::bounded_json::decode_exact(manifest_bytes, MESSAGE_LIMIT).map_err(|e| {
                PackageError::single(
                    super::json_error(e),
                    "plugin.json",
                    "$",
                    "invalid_manifest_json",
                    "failed to parse strict `plugin.json` manifest",
                )
            })?;
        if let Err(reason) = manifest.validate() {
            return Err(PackageError::single(
                ErrorCode::InvalidArgument,
                "plugin.json",
                "$",
                "invalid_manifest",
                reason,
            ));
        }
        super::validation::manifest(&manifest).map_err(|code| {
            PackageError::single(
                code,
                "plugin.json",
                "$",
                "manifest_validation_failed",
                format!("manifest failed host validation ({code:?})"),
            )
        })?;
        if manifest.entry.is_some() != files.contains_key("plugin.wasm") {
            return Err(PackageError::single(
                ErrorCode::InvalidArgument,
                "plugin.json",
                "entry",
                "entry_wasm_mismatch",
                "`entry` declaration does not match presence of `plugin.wasm`",
            ));
        }
        let digest = Self::content_digest(&files).map_err(PackageError::code_only)?;
        match provenance {
            Provenance::ArchiveCheck => {}
            Provenance::AssetLookup(expected) if expected == digest => {}
            Provenance::AssetLookup(_) => return Err(PackageError::code_only(ErrorCode::Denied)),
            Provenance::User => {
                if iris_api::is_reserved_official_id(&manifest.id) {
                    return Err(PackageError::code_only(ErrorCode::Denied));
                }
            }
            Provenance::Bundled(index) => {
                if !index.get(&manifest.id).is_some_and(|pin| {
                    pin.content == digest
                        && pin.version == manifest.version
                        && archive.is_some_and(|hash| hash.as_ref() == pin.archive)
                }) {
                    return Err(PackageError::code_only(ErrorCode::Denied));
                }
            }
        }
        bundle::validate_theme_font_assets(&manifest, &files).map_err(|diagnostics| {
            PackageError {
                code: ErrorCode::InvalidArgument,
                diagnostics,
            }
        })?;
        let workbench =
            bundle::validate_and_build_bundle(&manifest, &files).map_err(|diagnostics| {
                PackageError {
                    code: ErrorCode::InvalidArgument,
                    diagnostics,
                }
            })?;
        let assets: BTreeMap<String, Arc<[u8]>> = files
            .iter()
            .filter(|(name, _)| name.starts_with("assets/"))
            .map(|(name, data)| (name.clone(), Arc::clone(data)))
            .collect();
        Ok(Self {
            manifest,
            digest,
            workbench,
            assets: Arc::new(assets),
            files,
            _reservation: None,
        })
    }

    pub(crate) fn assets(&self) -> PackageAssetMap {
        self.assets.clone()
    }

    pub(crate) fn wasm(&self) -> Option<&[u8]> {
        (self.manifest.entry.as_deref() == Some("plugin.wasm"))
            .then(|| self.files.get("plugin.wasm").map(Arc::as_ref))
            .flatten()
    }

    #[cfg(test)]
    pub(crate) fn from_dev_dir(dir: &Path) -> Result<Self, ErrorCode> {
        Self::from_dev_dir_detailed(dir).map_err(|err| err.code)
    }

    pub(crate) fn from_dev_dir_detailed(dir: &Path) -> Result<Self, PackageError> {
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|_| PackageError::code_only(ErrorCode::IoError))?;
        if is_symlink_or_reparse(&meta) {
            return Err(PackageError::code_only(ErrorCode::Unsupported));
        }
        if !meta.is_dir() {
            return Err(PackageError::code_only(ErrorCode::InvalidArgument));
        }
        let mut files = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut entries = 0usize;
        let mut total = 0usize;
        collect_dev_dir(dir, "", 0, &mut entries, &mut total, &mut names, &mut files)
            .map_err(PackageError::code_only)?;
        Self::from_files_detailed(files, Provenance::User, None)
    }

    pub(crate) fn to_stored_zip(&self) -> Result<Vec<u8>, ErrorCode> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o100644);
        for (name, data) in &self.files {
            archive
                .start_file(name, opts)
                .map_err(|_| ErrorCode::Internal)?;
            std::io::Write::write_all(&mut archive, data).map_err(|_| ErrorCode::Internal)?;
        }
        let bytes = archive
            .finish()
            .map_err(|_| ErrorCode::Internal)?
            .into_inner();
        if bytes.len() > PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        Ok(bytes)
    }
}

const MAX_DEV_DIR_DEPTH: usize = 16;

pub(crate) use iris_core::fs_util::is_symlink_or_reparse;

pub(crate) fn open_regular_nofollow(path: &Path) -> Result<std::fs::File, ErrorCode> {
    match iris_core::fs_util::open_regular_file(path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(ErrorCode::IoError),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::IsADirectory
            ) =>
        {
            Err(ErrorCode::Unsupported)
        }
        Err(_) => Err(ErrorCode::IoError),
    }
}

fn collect_dev_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    entries: &mut usize,
    total: &mut usize,
    names: &mut BTreeSet<String>,
    files: &mut BTreeMap<String, Arc<[u8]>>,
) -> Result<(), ErrorCode> {
    if depth > MAX_DEV_DIR_DEPTH {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut children = Vec::new();
    for item in std::fs::read_dir(dir).map_err(|_| ErrorCode::IoError)? {
        let entry = item.map_err(|_| ErrorCode::IoError)?;
        *entries = entries.saturating_add(1);
        if *entries > ENTRY_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        children.push((entry.file_name(), entry.path()));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    for (raw_name, path) in children {
        let name = raw_name.to_str().ok_or(ErrorCode::InvalidArgument)?;
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        validate_path(&rel)?;
        let normalized = rel.to_ascii_lowercase();
        if !names.insert(normalized) {
            return Err(ErrorCode::InvalidArgument);
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|_| ErrorCode::IoError)?;
        let ft = meta.file_type();
        if is_symlink_or_reparse(&meta) {
            return Err(ErrorCode::Unsupported);
        }
        if ft.is_dir() {
            if rel != "assets" && !rel.starts_with("assets/") {
                return Err(ErrorCode::Unsupported);
            }
            collect_dev_dir(&path, &rel, depth + 1, entries, total, names, files)?;
        } else if ft.is_file() {
            if rel != "plugin.json" && rel != "plugin.wasm" && !rel.starts_with("assets/") {
                return Err(ErrorCode::Unsupported);
            }
            let limit = file_limit(&rel).min(EXPANDED_LIMIT.saturating_sub(*total));
            if meta.len() > limit as u64 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let file = open_regular_nofollow(&path)?;
            let data = read_bounded(file, limit)?;
            *total += data.len();
            files.insert(rel, Arc::<[u8]>::from(data));
        } else {
            return Err(ErrorCode::Unsupported);
        }
    }
    Ok(())
}

pub(crate) fn file_limit(name: &str) -> usize {
    match name {
        "plugin.json" => MESSAGE_LIMIT,
        "plugin.wasm" => WASM_LIMIT,
        _ => EXPANDED_LIMIT,
    }
}

pub(crate) fn read_bounded(mut reader: impl Read, limit: usize) -> Result<Vec<u8>, ErrorCode> {
    let mut bytes = Vec::new();
    let mut block = [0u8; 65_536];
    loop {
        let len = reader.read(&mut block).map_err(|_| ErrorCode::IoError)?;
        if len == 0 {
            break;
        }
        let needed = bytes
            .len()
            .checked_add(len)
            .ok_or(ErrorCode::QuotaExceeded)?;
        if needed > limit {
            return Err(ErrorCode::QuotaExceeded);
        }
        if needed > bytes.capacity() {
            let capacity = bytes.capacity().saturating_mul(2).max(needed).min(limit);
            bytes
                .try_reserve_exact(capacity - bytes.len())
                .map_err(|_| ErrorCode::QuotaExceeded)?;
        }
        bytes.extend_from_slice(&block[..len]);
    }
    if bytes.capacity().saturating_sub(bytes.len()) > 4096 {
        Ok(bytes.into_boxed_slice().into_vec())
    } else {
        Ok(bytes)
    }
}

fn preflight_zip(bytes: &[u8]) -> Result<(), ErrorCode> {
    // ZIP64/multi-disk are unnecessary within these limits. Check the central
    // directory count before the ZIP decoder allocates entry metadata.
    let lower = bytes.len().saturating_sub(65535 + 22);
    for pos in (lower..bytes.len().saturating_sub(21)).rev() {
        if bytes.get(pos..pos + 4) != Some(b"PK\x05\x06") {
            continue;
        }
        let u16_at = |off| u16::from_le_bytes([bytes[pos + off], bytes[pos + off + 1]]);
        if pos + 22 + usize::from(u16_at(20)) != bytes.len() {
            continue;
        }
        if pos >= 20 && bytes.get(pos - 20..pos - 16) == Some(b"PK\x06\x07") {
            return Err(ErrorCode::Unsupported);
        }
        if u16_at(4) != 0 || u16_at(6) != 0 || u16_at(8) != u16_at(10) {
            return Err(ErrorCode::Unsupported);
        }
        if usize::from(u16_at(10)) > ENTRY_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let u32_at =
            |off| u32::from_le_bytes(bytes[pos + off..pos + off + 4].try_into().unwrap()) as usize;
        let size = u32_at(12);
        let start = u32_at(16);
        if size > 4 << 20 {
            return Err(ErrorCode::QuotaExceeded);
        }
        if start.checked_add(size) != Some(pos) {
            return Err(ErrorCode::InvalidArgument);
        }
        let mut cursor = start;
        for _ in 0..u16_at(10) {
            let header = bytes
                .get(cursor..cursor.saturating_add(46))
                .ok_or(ErrorCode::InvalidArgument)?;
            if header.get(..4) != Some(b"PK\x01\x02") {
                return Err(ErrorCode::InvalidArgument);
            }
            let len = |off| usize::from(u16::from_le_bytes([header[off], header[off + 1]]));
            cursor = cursor
                .checked_add(46 + len(28) + len(30) + len(32))
                .filter(|end| *end <= pos)
                .ok_or(ErrorCode::InvalidArgument)?;
        }
        if cursor != pos {
            return Err(ErrorCode::InvalidArgument);
        }
        return Ok(());
    }
    Err(ErrorCode::InvalidArgument)
}

/// Validates a `.irisplugin` archive in memory without instantiating Wasm,
/// returning structured [`WorkbenchDiagnostic`] items and the derived workbench scope.
/// Rejects reserved `iris.*` IDs unless `allow_official` is `true`.
pub fn check_archive_bytes_with_options(bytes: &[u8], allow_official: bool) -> ArchiveCheckReport {
    let package = match Package::from_zip_detailed(bytes, Provenance::ArchiveCheck) {
        Ok(pkg) => pkg,
        Err(err) => {
            let diagnostics = if err.diagnostics.is_empty() {
                vec![wb_diag(
                    "<archive>",
                    "$",
                    "invalid_archive",
                    format!("plugin archive validation failed ({:?})", err.code),
                )]
            } else {
                err.diagnostics
            };
            return ArchiveCheckReport::failed(err.code, diagnostics);
        }
    };
    let mut diagnostics = Vec::new();
    let mut error_code = None;
    if !allow_official && iris_api::is_reserved_official_id(&package.manifest.id) {
        diagnostics.push(wb_diag(
            "plugin.json",
            "id",
            "reserved_official_id",
            format!(
                "plugin id `{}` uses the reserved `iris.*` namespace",
                package.manifest.id
            ),
        ));
        error_code = Some(ErrorCode::Denied);
    }
    if let Some(wasm) = package.wasm()
        && !wasm.starts_with(b"\0asm\x01\0\0\0")
    {
        diagnostics.push(wb_diag(
            "plugin.wasm",
            "$",
            "invalid_wasm_magic",
            "plugin.wasm does not start with valid WebAssembly v1 magic header",
        ));
        error_code.get_or_insert(ErrorCode::InvalidArgument);
    }
    let compat = package
        .manifest
        .check_api_compatibility(iris_api::PLUGIN_API_VERSION);
    if !compat.is_compatible() {
        diagnostics.push(wb_diag(
            "plugin.json",
            "api_version",
            "incompatible_api_version",
            format!(
                "manifest api_version {:?} is incompatible with host plugin API {}",
                package.manifest.api_version,
                iris_api::PLUGIN_API_VERSION
            ),
        ));
        error_code.get_or_insert(ErrorCode::Unsupported);
    }
    let derived_scope = package
        .workbench
        .as_ref()
        .map(|bundle| bundle.derived_scope.clone());
    ArchiveCheckReport {
        valid: diagnostics.is_empty(),
        plugin_id: Some(package.manifest.id),
        version: Some(package.manifest.version),
        content_digest: Some(package.digest),
        derived_scope,
        diagnostics,
        error_code,
    }
}

/// Validates a `.irisplugin` archive in memory without instantiating Wasm (rejecting reserved `iris.*`).
pub fn check_archive_bytes(bytes: &[u8]) -> ArchiveCheckReport {
    check_archive_bytes_with_options(bytes, false)
}

/// Validates a `.irisplugin` archive file on disk without instantiating Wasm.
pub fn check_archive_path_with_options(path: &Path, allow_official: bool) -> ArchiveCheckReport {
    let file = match open_regular_nofollow(path) {
        Ok(file) => file,
        Err(code) => {
            return ArchiveCheckReport::failed(
                code,
                vec![wb_diag(
                    path.display().to_string(),
                    "$",
                    "archive_open_failed",
                    format!("failed to open archive file ({code:?})"),
                )],
            );
        }
    };
    let bytes = match read_bounded(file, PACKAGE_LIMIT) {
        Ok(bytes) => bytes,
        Err(code) => {
            return ArchiveCheckReport::failed(
                code,
                vec![wb_diag(
                    path.display().to_string(),
                    "$",
                    "archive_read_failed",
                    format!("failed to read archive file ({code:?})"),
                )],
            );
        }
    };
    check_archive_bytes_with_options(&bytes, allow_official)
}

#[cfg(test)]
mod tests;
