//! Validate a complete package before allowing compilation or installation.
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT, Manifest};
use ring::digest::{Context, SHA256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
    path::Path,
};

pub(crate) const PACKAGE_LIMIT: usize = 32 << 20;
pub(crate) const EXPANDED_LIMIT: usize = 64 << 20;
pub(crate) const WASM_LIMIT: usize = 16 << 20;
pub(crate) const ENTRY_LIMIT: usize = 1024;

pub(crate) struct Package {
    pub manifest: Manifest,
    pub digest: [u8; 32],
    pub skipped_keys: Vec<String>,
    files: BTreeMap<String, Vec<u8>>,
    _reservation: Option<super::ledger::Reservation>,
}

#[derive(Clone, Copy)]
pub(crate) enum Provenance<'a> {
    User,
    /// Constructed from the bundled index, never from package contents.
    Bundled(&'a BTreeMap<String, [u8; 32]>),
}

pub(crate) fn validate_path(name: &str) -> Result<(), ErrorCode> {
    if name.is_empty() || name.len() > 240 || !name.is_ascii() {
        return Err(ErrorCode::InvalidArgument);
    }
    for part in name.trim_end_matches('/').split('/') {
        let stem = part.split('.').next().unwrap_or("");
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !crate::package::valid_stem(stem)
        {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(())
}

fn valid_stem(stem: &str) -> bool {
    let bytes = stem.as_bytes();
    if bytes.len() == 3 {
        return !(bytes.eq_ignore_ascii_case(b"CON")
            || bytes.eq_ignore_ascii_case(b"PRN")
            || bytes.eq_ignore_ascii_case(b"AUX")
            || bytes.eq_ignore_ascii_case(b"NUL"));
    }
    if bytes.len() == 4 && bytes[3].is_ascii_digit() {
        return !(bytes[..3].eq_ignore_ascii_case(b"COM")
            || bytes[..3].eq_ignore_ascii_case(b"LPT"));
    }
    true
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
            .map(|(name, bytes)| name.capacity() + bytes.capacity() + 512)
            .sum::<usize>()
            + MESSAGE_LIMIT * 32;
        self._reservation =
            Some(ledger.reserve(owner, &[(super::ledger::Resource::HostBytes, bytes as u64)])?);
        Ok(self)
    }

    fn extract_zip_files(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, ErrorCode> {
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
            // Probe EOF/CRC without growing an already full output buffer.
            let mut data = vec![0; file.size() as usize];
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
            files.insert(name, data);
        }
        Ok(files)
    }

    fn content_digest(files: &BTreeMap<String, Vec<u8>>) -> Result<[u8; 32], ErrorCode> {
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

    pub(crate) fn from_zip(bytes: &[u8], provenance: Provenance<'_>) -> Result<Self, ErrorCode> {
        let files = Self::extract_zip_files(bytes)?;
        Self::from_files(files, provenance)
    }

    /// Strictly read-only metadata reader for an already-installed archive pinned by
    /// `expected_digest`. Falls back to stripping retired top-level `"presets"` ONLY when
    /// the archive matches `expected_digest` and lacks a compatible `api_version`, so
    /// previously installed `<= v0.0.26` plugins remain visible in Settings, surface API
    /// incompatibility diagnostics, and remain eligible for in-place GitHub updates.
    pub(crate) fn read_prior_manifest_from_zip(
        bytes: &[u8],
        expected_digest: [u8; 32],
        expected_plugin_id: &str,
        provenance: Provenance<'_>,
    ) -> Option<Manifest> {
        if let Ok(package) = Self::from_zip(bytes, provenance) {
            return (package.digest == expected_digest).then_some(package.manifest);
        }
        let files = Self::extract_zip_files(bytes).ok()?;
        if Self::content_digest(&files).ok()? != expected_digest {
            return None;
        }
        let raw = files.get("plugin.json")?;
        let mut obj = iris_core::bounded_json::decode::<serde_json::Value>(raw, MESSAGE_LIMIT)
            .ok()?
            .as_object()?
            .clone();
        if !obj.contains_key("presets") {
            return None;
        }
        let api_ver = obj.get("api_version").and_then(serde_json::Value::as_str);
        if iris_api::check_api_compatibility(api_ver, iris_api::PLUGIN_API_VERSION).is_compatible()
        {
            return None;
        }
        obj.remove("presets");
        let manifest: Manifest = serde_json::from_value(serde_json::Value::Object(obj)).ok()?;
        if manifest.id != expected_plugin_id
            || manifest
                .check_api_compatibility(iris_api::PLUGIN_API_VERSION)
                .is_compatible()
        {
            return None;
        }
        Some(manifest)
    }

    /// Best-effort diagnostic explaining why an archive that failed strict manifest
    /// decoding is an unmigrated pre-`0.0.1` plugin (for example using retired top-level
    /// `"presets"` or `"chrome"` keys). Returns `None` for malformed ZIPs (preserving
    /// preflight rejection) or unrelated schema errors.
    pub(crate) fn diagnose_legacy_incompatibility(
        bytes: &[u8],
        locale: iris_core::locale::UiLocale,
    ) -> Option<String> {
        let files = Self::extract_zip_files(bytes).ok()?;
        let raw = files.get("plugin.json")?;
        let obj = iris_core::bounded_json::decode::<serde_json::Value>(raw, MESSAGE_LIMIT)
            .ok()?
            .as_object()?
            .clone();
        if obj.get("protocol").and_then(serde_json::Value::as_u64) != Some(2)
            || obj.get("id").and_then(serde_json::Value::as_str).is_none()
        {
            return None;
        }
        if obj.contains_key("presets") {
            return Some(match locale {
                iris_core::locale::UiLocale::ZhHans => format!(
                    "该插件使用了已废弃的 presets 字段且未适配当前插件接口版本 {}（需迁移至单数 preset 并声明 api_version），请等待插件更新",
                    iris_api::PLUGIN_API_VERSION
                ),
                iris_core::locale::UiLocale::En => format!(
                    "plugin manifest uses retired `presets` field and is not updated for host plugin API {} (requires singular `preset` and `api_version`); please wait for the plugin to update",
                    iris_api::PLUGIN_API_VERSION
                ),
            });
        }
        let api_ver = obj.get("api_version").and_then(serde_json::Value::as_str);
        let compat = iris_api::check_api_compatibility(api_ver, iris_api::PLUGIN_API_VERSION);
        if obj.contains_key("chrome") || !compat.is_compatible() {
            return crate::format_api_incompatibility(&compat, locale);
        }
        None
    }

    pub(crate) fn read_zip(path: &Path, provenance: Provenance<'_>) -> Result<Self, ErrorCode> {
        let file = std::fs::File::open(path).map_err(|_| ErrorCode::IoError)?;
        let bytes = read_bounded(file, PACKAGE_LIMIT)?;
        Self::from_zip(&bytes, provenance)
    }

    pub(crate) fn from_files(
        files: BTreeMap<String, Vec<u8>>,
        provenance: Provenance<'_>,
    ) -> Result<Self, ErrorCode> {
        // Reject file/directory prefix collisions even on case-insensitive hosts.
        let folded: BTreeSet<_> = files.keys().map(|s| s.to_ascii_lowercase()).collect();
        for name in files.keys() {
            let mut path = name.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                if folded.contains(&parent.to_ascii_lowercase()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                path = parent;
            }
            if name != "plugin.json" && name != "plugin.wasm" && !name.starts_with("assets/") {
                return Err(ErrorCode::Unsupported);
            }
        }
        let (manifest, skipped_keys): (Manifest, Vec<String>) =
            iris_core::bounded_json::decode_exact_with_open_keys(
                files.get("plugin.json").ok_or(ErrorCode::InvalidArgument)?,
                MESSAGE_LIMIT,
                &["theme", "preset"],
            )
            .map_err(super::json_error)?;
        manifest
            .validate()
            .map_err(|_| ErrorCode::InvalidArgument)?;
        super::validation::manifest(&manifest)?;
        if manifest.entry.is_some() != files.contains_key("plugin.wasm") {
            return Err(ErrorCode::InvalidArgument);
        }
        let digest = Self::content_digest(&files)?;
        if manifest.id.to_ascii_lowercase().starts_with("iris.") {
            match provenance {
                Provenance::Bundled(index) if index.get(&manifest.id) == Some(&digest) => {}
                _ => return Err(ErrorCode::Denied),
            }
        }
        Ok(Self {
            manifest,
            digest,
            skipped_keys,
            files,
            _reservation: None,
        })
    }

    pub(crate) fn wasm(&self) -> Option<&[u8]> {
        (self.manifest.entry.as_deref() == Some("plugin.wasm"))
            .then(|| self.files.get("plugin.wasm").map(Vec::as_slice))
            .flatten()
    }

    pub(crate) fn from_dev_dir(dir: &Path) -> Result<Self, ErrorCode> {
        let meta = std::fs::symlink_metadata(dir).map_err(|_| ErrorCode::IoError)?;
        if is_symlink_or_reparse(&meta) {
            return Err(ErrorCode::Unsupported);
        }
        if !meta.is_dir() {
            return Err(ErrorCode::InvalidArgument);
        }
        let mut files = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut entries = 0usize;
        let mut total = 0usize;
        collect_dev_dir(dir, "", 0, &mut entries, &mut total, &mut names, &mut files)?;
        Self::from_files(files, Provenance::User)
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

pub(crate) fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

pub(crate) fn open_regular_nofollow(path: &Path) -> Result<std::fs::File, ErrorCode> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|err| {
                if err.raw_os_error() == Some(libc::ELOOP) {
                    ErrorCode::Unsupported
                } else {
                    ErrorCode::IoError
                }
            })?
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|_| ErrorCode::IoError)?;
        let meta = file.metadata().map_err(|_| ErrorCode::IoError)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorCode::Unsupported);
        }
        file
    };
    #[cfg(not(any(unix, windows)))]
    let file = {
        let meta = std::fs::symlink_metadata(path).map_err(|_| ErrorCode::IoError)?;
        if meta.file_type().is_symlink() {
            return Err(ErrorCode::Unsupported);
        }
        std::fs::File::open(path).map_err(|_| ErrorCode::IoError)?
    };
    let meta = file.metadata().map_err(|_| ErrorCode::IoError)?;
    if !meta.is_file() {
        return Err(ErrorCode::Unsupported);
    }
    Ok(file)
}

fn collect_dev_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    entries: &mut usize,
    total: &mut usize,
    names: &mut BTreeSet<String>,
    files: &mut BTreeMap<String, Vec<u8>>,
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
            files.insert(rel, data);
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

#[cfg(test)]
mod tests;
