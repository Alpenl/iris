//! Signed incremental (delta) update reconstruction and verification.
//!
//! Each `.delta.zip` archive contains a canonical `delta-manifest.json`, small
//! replacement blobs under `blobs/<id>`, and 3-stream binary patches under
//! `patches/<id>.{ctrl,diff,extra}` (DEFLATE-compressed natively by ZIP).
//!
//! Reconstruction is strictly fail-closed:
//! - Every path is validated relative with zero traversal or reserved uninstaller overwrite.
//! - The canonical target-tree digest in `delta-manifest.json` must match the
//!   Ed25519-signed `target_tree_sha256` from `latest.json`.
//! - Every local base file used for `copy` or `patch` is verified by SHA-256
//!   (and symlinks are never followed out of the install directory).
//! - Every reconstructed file is verified by exact size and SHA-256 before
//!   platform-level checks (Mach-O + `codesign --verify --deep --strict` on macOS,
//!   PE `MZ` header on Windows).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use iris_base::rt::CancelToken;
use ring::digest::{Context as ShaContext, SHA256};
use serde::{Deserialize, Serialize};

use super::manifest::normalize_sha256_hex;
use super::{
    MAX_EXTRACTED_BYTES, MAX_ZIP_ENTRIES, StageError, create_new_regular_file,
    is_protected_inno_uninstaller_name, open_regular_nofollow, validate_relative_symlink_target,
    validate_relative_zip_path,
};

pub const DELTA_MANIFEST_SCHEMA: u32 = 1;
const DELTA_MANIFEST_MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATCH_FILE_BYTES: u64 = 256 * 1024 * 1024;
const CTRL_RECORD_BYTES: usize = 16;

/// JSON manifest embedded at the root of every `*.delta.zip` archive (`delta-manifest.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaManifestDoc {
    pub schema: u32,
    pub from_version: String,
    pub to_version: String,
    pub platform: String,
    pub root_dir: String,
    pub entries: Vec<DeltaEntry>,
    #[serde(default)]
    pub deleted: Vec<String>,
}

/// Single file reconstruction instruction inside [`DeltaManifestDoc`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DeltaEntry {
    /// Reuse an identical file directly from the currently installed app directory.
    Copy {
        path: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        mode: Option<u32>,
    },
    /// Patch a modified base file from the installed app using 3-stream binary diff.
    Patch {
        path: String,
        base_sha256: String,
        target_sha256: String,
        target_size: u64,
        #[serde(default)]
        mode: Option<u32>,
        patch_id: String,
    },
    /// Extract a new or replaced file directly from `blobs/<blob_id>` in the delta ZIP.
    Replace {
        path: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        mode: Option<u32>,
        blob_id: String,
    },
    /// Recreate a relative symbolic link (macOS `.app` frameworks/bundles).
    Symlink { path: String, link_target: String },
}

impl DeltaEntry {
    fn raw_path(&self) -> &str {
        match self {
            Self::Copy { path, .. }
            | Self::Patch { path, .. }
            | Self::Replace { path, .. }
            | Self::Symlink { path, .. } => path,
        }
    }
}

/// Computes the deterministic canonical SHA-256 digest of a [`DeltaManifestDoc`]'s target tree.
///
/// Format matches `scripts/release/build-delta.py::canonical_tree_sha256` byte-for-byte:
/// entries sorted by normalized POSIX relative path, each hashed as:
/// - Regular files: `F\t<path>\t<size>\t<sha256>\n`
/// - Symlinks:      `L\t<path>\t<link_target>\n`
pub fn compute_canonical_tree_sha256(doc: &DeltaManifestDoc) -> Result<String> {
    let mut rows: Vec<(String, String)> = Vec::with_capacity(doc.entries.len());
    for entry in &doc.entries {
        let rel = normalize_manifest_rel_path(entry.raw_path())?;
        let row = match entry {
            DeltaEntry::Copy { sha256, size, .. } | DeltaEntry::Replace { sha256, size, .. } => {
                let hex = normalize_sha256_hex(sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!("invalid SHA-256 in delta entry: {rel}"))
                })?;
                format!("F\t{rel}\t{size}\t{hex}\n")
            }
            DeltaEntry::Patch {
                target_sha256,
                target_size,
                ..
            } => {
                let hex = normalize_sha256_hex(target_sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!(
                        "invalid target SHA-256 in delta entry: {rel}"
                    ))
                })?;
                format!("F\t{rel}\t{target_size}\t{hex}\n")
            }
            DeltaEntry::Symlink { link_target, .. } => {
                if link_target.is_empty()
                    || link_target.contains('\0')
                    || link_target.contains('\n')
                    || link_target.contains('\r')
                {
                    return Err(StageError::InvalidArchive(format!(
                        "invalid symlink target in delta entry: {rel}"
                    ))
                    .into());
                }
                format!("L\t{rel}\t{link_target}\n")
            }
        };
        rows.push((rel, row));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut ctx = ShaContext::new(&SHA256);
    for (_, row) in rows {
        ctx.update(row.as_bytes());
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

fn validate_patch_ctrl(
    old_len: usize,
    ctrl: &[u8],
    diff_len: Option<u64>,
    extra_len_total: Option<u64>,
    expected_size: usize,
) -> Result<()> {
    if expected_size as u64 > MAX_PATCH_FILE_BYTES {
        return Err(StageError::InvalidArchive(
            "delta patch target exceeds 256 MiB safety limit".into(),
        )
        .into());
    }
    let (chunks, remainder) = ctrl.as_chunks::<CTRL_RECORD_BYTES>();
    if !remainder.is_empty() {
        return Err(StageError::InvalidArchive(
            "delta patch control stream has invalid record alignment".into(),
        )
        .into());
    }

    let old_cap = old_len as i128;
    let mut old_pos: i128 = 0;
    let mut diff_pos: usize = 0;
    let mut extra_pos: usize = 0;
    let mut out_len: usize = 0;

    for chunk in chunks {
        let extra_len = u32::from_le_bytes(chunk[0..4].try_into().expect("4 bytes")) as usize;
        let add_len = u32::from_le_bytes(chunk[4..8].try_into().expect("4 bytes")) as usize;
        let seek_delta = i64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes")) as i128;

        if extra_len > 0 {
            let next_extra = extra_pos.checked_add(extra_len).ok_or_else(|| {
                StageError::InvalidArchive("delta patch extra stream offset overflow".into())
            })?;
            if extra_len_total.is_some_and(|cap| next_extra as u64 > cap) {
                return Err(StageError::InvalidArchive(
                    "delta patch extra stream truncated".into(),
                )
                .into());
            }
            out_len = out_len.saturating_add(extra_len);
            if out_len > expected_size {
                return Err(StageError::InvalidArchive(
                    "delta patch output exceeds declared target size".into(),
                )
                .into());
            }
            extra_pos = next_extra;
        }

        old_pos = old_pos
            .checked_add(seek_delta)
            .ok_or_else(|| StageError::InvalidArchive("delta patch base cursor overflow".into()))?;
        if old_pos < 0 || old_pos > old_cap {
            return Err(
                StageError::InvalidArchive("delta patch base cursor out of bounds".into()).into(),
            );
        }

        if add_len > 0 {
            let next_old = old_pos.checked_add(add_len as i128).ok_or_else(|| {
                StageError::InvalidArchive("delta patch base slice overflow".into())
            })?;
            if next_old > old_cap {
                return Err(StageError::InvalidArchive(
                    "delta patch base slice out of bounds".into(),
                )
                .into());
            }
            let next_diff = diff_pos.checked_add(add_len).ok_or_else(|| {
                StageError::InvalidArchive("delta patch diff stream offset overflow".into())
            })?;
            if diff_len.is_some_and(|cap| next_diff as u64 > cap) {
                return Err(
                    StageError::InvalidArchive("delta patch diff stream truncated".into()).into(),
                );
            }
            out_len = out_len.saturating_add(add_len);
            if out_len > expected_size {
                return Err(StageError::InvalidArchive(
                    "delta patch output exceeds declared target size".into(),
                )
                .into());
            }
            old_pos = next_old;
            diff_pos = next_diff;
        }
    }

    if extra_len_total.is_some_and(|cap| extra_pos as u64 != cap)
        || diff_len.is_some_and(|cap| diff_pos as u64 != cap)
        || out_len != expected_size
    {
        return Err(StageError::InvalidArchive(format!(
            "delta patch size mismatch after reconstruction (expected {expected_size} B, got {out_len} B)"
        ))
        .into());
    }
    Ok(())
}

/// Applies a verified 3-stream binary patch (`ctrl`, `diff`, `extra`) onto `old` bytes,
/// returning the exact reconstructed byte vector of length `expected_size`.
///
/// Each 16-byte little-endian `ctrl` record encodes `(extra_len: u32, add_len: u32, seek_delta: i64)`:
/// 1. Copy `extra_len` literal bytes from `extra`.
/// 2. Seek the `old` cursor by `seek_delta` (signed).
/// 3. Emit `add_len` bytes where `out[k] = old[old_pos + k].wrapping_add(diff[diff_pos + k])`.
pub fn apply_binary_patch(
    old: &[u8],
    ctrl: &[u8],
    diff: &[u8],
    extra: &[u8],
    expected_size: usize,
) -> Result<Vec<u8>> {
    validate_patch_ctrl(
        old.len(),
        ctrl,
        Some(diff.len() as u64),
        Some(extra.len() as u64),
        expected_size,
    )?;
    let mut out = Vec::with_capacity(expected_size);
    let mut old_pos: i128 = 0;
    let mut diff_pos: usize = 0;
    let mut extra_pos: usize = 0;

    for chunk in ctrl.as_chunks::<CTRL_RECORD_BYTES>().0 {
        let extra_len = u32::from_le_bytes(chunk[0..4].try_into().expect("4 bytes")) as usize;
        let add_len = u32::from_le_bytes(chunk[4..8].try_into().expect("4 bytes")) as usize;
        let seek_delta = i64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes")) as i128;

        if extra_len > 0 {
            out.extend_from_slice(&extra[extra_pos..extra_pos + extra_len]);
            extra_pos += extra_len;
        }
        old_pos += seek_delta;
        if add_len > 0 {
            let old_start = old_pos as usize;
            let old_slice = &old[old_start..old_start + add_len];
            let diff_slice = &diff[diff_pos..diff_pos + add_len];
            out.extend(
                old_slice
                    .iter()
                    .zip(diff_slice)
                    .map(|(&o, &d)| o.wrapping_add(d)),
            );
            old_pos += add_len as i128;
            diff_pos += add_len;
        }
    }
    debug_assert_eq!(out.len(), expected_size);
    Ok(out)
}

/// Expected metadata binding a `.delta.zip` reconstruction to the signed `latest.json` entry.
pub(super) struct DeltaReconstructExpectation<'a> {
    pub(super) from_version: &'a str,
    pub(super) to_version: &'a str,
    pub(super) platform: &'a str,
    pub(super) root_dir: &'a str,
    pub(super) target_tree_sha256: &'a str,
}

/// Reconstructs the complete target application directory (`out_root/<root_dir>`) by combining
/// verified unchanged/base files from `base_dir` with verified patches and blobs in `delta_zip_path`.
///
/// Returns the validated list of obsolete relative POSIX paths to delete during Windows in-place
/// directory replacement.
#[cfg(test)]
pub(super) fn reconstruct_from_delta_zip(
    delta_zip_path: &Path,
    base_dir: &Path,
    out_root: &Path,
    expected: &DeltaReconstructExpectation<'_>,
) -> Result<Vec<String>> {
    reconstruct_from_delta_zip_with_cancel(
        delta_zip_path,
        base_dir,
        out_root,
        expected,
        &CancelToken::new(),
    )
}

pub(super) fn reconstruct_from_delta_zip_with_cancel(
    delta_zip_path: &Path,
    base_dir: &Path,
    out_root: &Path,
    expected: &DeltaReconstructExpectation<'_>,
    cancel: &CancelToken,
) -> Result<Vec<String>> {
    if cancel.is_cancelled() {
        return Err(StageError::Cancelled.into());
    }
    let file =
        open_regular_nofollow(delta_zip_path).context("failed to open delta update archive")?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| StageError::InvalidArchive(format!("invalid delta ZIP archive: {e}")))?;
    if zip.is_empty() || zip.len() > MAX_ZIP_ENTRIES {
        return Err(StageError::InvalidArchive(format!(
            "unexpected delta ZIP entry count ({})",
            zip.len()
        ))
        .into());
    }

    let manifest_bytes = read_zip_entry_bounded(
        &mut zip,
        "delta-manifest.json",
        DELTA_MANIFEST_MAX_BYTES as u64,
        cancel,
    )?;
    let doc: DeltaManifestDoc =
        iris_base::bounded_json::decode(&manifest_bytes, DELTA_MANIFEST_MAX_BYTES).map_err(
            |_| StageError::InvalidArchive("failed to parse delta-manifest.json".into()),
        )?;

    if doc.schema != DELTA_MANIFEST_SCHEMA {
        return Err(StageError::InvalidArchive(format!(
            "unsupported delta-manifest.json schema: {}",
            doc.schema
        ))
        .into());
    }
    if doc.from_version != expected.from_version
        || doc.to_version != expected.to_version
        || doc.platform != expected.platform
        || doc.root_dir != expected.root_dir
    {
        return Err(StageError::InvalidArchive(format!(
            "delta manifest identity mismatch (got {}->{} {} {}, expected {}->{} {} {})",
            doc.from_version,
            doc.to_version,
            doc.platform,
            doc.root_dir,
            expected.from_version,
            expected.to_version,
            expected.platform,
            expected.root_dir,
        ))
        .into());
    }
    if doc.entries.is_empty() || doc.entries.len() > MAX_ZIP_ENTRIES {
        return Err(StageError::InvalidArchive(format!(
            "unexpected delta manifest entry count ({})",
            doc.entries.len()
        ))
        .into());
    }

    let actual_tree_sha = compute_canonical_tree_sha256(&doc)?;
    if actual_tree_sha != expected.target_tree_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected.target_tree_sha256.to_owned(),
            actual: actual_tree_sha,
        }
        .into());
    }

    // Validate all deleted paths up front and guard Inno Setup uninstallers.
    let mut deleted_clean = Vec::with_capacity(doc.deleted.len());
    for raw_del in &doc.deleted {
        let clean = normalize_manifest_rel_path(raw_del)?;
        if is_protected_inno_uninstaller_name(&clean) {
            return Err(StageError::InvalidArchive(format!(
                "delta manifest attempted to delete reserved uninstaller file: {clean}"
            ))
            .into());
        }
        deleted_clean.push(clean);
    }

    let mut seen_keys: HashSet<String> = HashSet::with_capacity(doc.entries.len());
    let mut file_keys: HashSet<String> = HashSet::with_capacity(doc.entries.len());
    let mut all_paths: Vec<PathBuf> = Vec::with_capacity(doc.entries.len());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut symlink_map: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
    let mut planned_files = Vec::with_capacity(doc.entries.len());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut planned_symlinks: Vec<(String, PathBuf, PathBuf)> = Vec::new();

    // Pre-scan all entries before touching disk: reject case-insensitive duplicates/collisions,
    // reserved uninstaller overwrites, escaping/chained symlinks, and any entry traversing a file
    // or symlink ancestor.
    for entry in &doc.entries {
        let rel_posix = normalize_manifest_rel_path(entry.raw_path())?;
        if is_protected_inno_uninstaller_name(&rel_posix) {
            return Err(StageError::InvalidArchive(format!(
                "delta manifest attempted to overwrite reserved uninstaller file: {rel_posix}"
            ))
            .into());
        }
        let rel = validate_relative_zip_path(&rel_posix)?;
        let folded_key = fold_rel_path_key(&rel);
        if !seen_keys.insert(folded_key.clone()) {
            return Err(StageError::InvalidArchive(format!(
                "duplicate or case-colliding entry path in delta manifest: {rel_posix}"
            ))
            .into());
        }
        all_paths.push(rel.clone());
        match entry {
            DeltaEntry::Symlink { link_target, .. } => {
                let target_rel = validate_relative_symlink_target(&rel, link_target)?;
                #[cfg(not(unix))]
                {
                    let _ = target_rel;
                    return Err(StageError::InvalidArchive(format!(
                        "symlink entry not supported on this platform: {rel_posix}"
                    ))
                    .into());
                }
                #[cfg(unix)]
                {
                    symlink_map.insert(folded_key, (rel.clone(), target_rel.clone()));
                    planned_symlinks.push((rel_posix, rel, target_rel));
                }
            }
            DeltaEntry::Copy { .. } | DeltaEntry::Patch { .. } | DeltaEntry::Replace { .. } => {
                file_keys.insert(folded_key);
                planned_files.push((rel_posix, rel, entry));
            }
        }
    }
    check_no_file_or_symlink_ancestors(&all_paths, &symlink_map, &file_keys)?;
    validate_symlink_chains(&symlink_map)?;

    let target_root = out_root.join(expected.root_dir);
    fs::create_dir_all(&target_root).context("failed to create reconstructed target root")?;

    let mut written_total: u64 = 0;
    let mut io_buf = vec![0u8; 256 * 1024];
    let mut extra_zip: Option<zip::ZipArchive<File>> = None;

    // Pass 1: reconstruct all regular files before creating any symlinks.
    for (rel_posix, rel, entry) in planned_files {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        ensure_no_symlink_ancestors(&target_root, &rel)?;
        let dest = target_root.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        match entry {
            DeltaEntry::Copy {
                sha256, size, mode, ..
            } => {
                let expected_sha = normalize_sha256_hex(sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!("invalid copy SHA-256: {rel_posix}"))
                })?;
                written_total = written_total.saturating_add(*size);
                if written_total > MAX_EXTRACTED_BYTES {
                    return Err(StageError::InvalidArchive(
                        "reconstructed delta exceeds 512 MiB limit".into(),
                    )
                    .into());
                }
                let src = base_dir.join(&rel);
                copy_verified_regular_file(
                    &src,
                    &dest,
                    *size,
                    &expected_sha,
                    &rel_posix,
                    &mut io_buf,
                    cancel,
                )?;
                apply_unix_mode(&dest, *mode);
            }
            DeltaEntry::Patch {
                base_sha256,
                target_sha256,
                target_size,
                mode,
                patch_id,
                ..
            } => {
                let expected_base = normalize_sha256_hex(base_sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!("invalid base SHA-256: {rel_posix}"))
                })?;
                let expected_target = normalize_sha256_hex(target_sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!("invalid target SHA-256: {rel_posix}"))
                })?;
                validate_safe_id(patch_id)?;
                if *target_size > MAX_PATCH_FILE_BYTES {
                    return Err(StageError::InvalidArchive(format!(
                        "patched file exceeds 256 MiB limit: {rel_posix}"
                    ))
                    .into());
                }
                written_total = written_total.saturating_add(*target_size);
                if written_total > MAX_EXTRACTED_BYTES {
                    return Err(StageError::InvalidArchive(
                        "reconstructed delta exceeds 512 MiB limit".into(),
                    )
                    .into());
                }
                let src = base_dir.join(&rel);
                let old_bytes = read_verified_regular_file(
                    &src,
                    &expected_base,
                    &rel_posix,
                    &mut io_buf,
                    cancel,
                )?;
                let ctrl = read_zip_entry_bounded(
                    &mut zip,
                    &format!("patches/{patch_id}.ctrl"),
                    MAX_PATCH_FILE_BYTES,
                    cancel,
                )?;
                let extra_archive = match extra_zip {
                    Some(ref mut archive) => archive,
                    None => {
                        let extra_file = open_regular_nofollow(delta_zip_path)
                            .context("failed to open delta archive stream")?;
                        let archive = zip::ZipArchive::new(extra_file).map_err(|e| {
                            StageError::InvalidArchive(format!("invalid delta ZIP archive: {e}"))
                        })?;
                        extra_zip.insert(archive)
                    }
                };
                stream_patch_to_verified_file(
                    &mut zip,
                    extra_archive,
                    StreamPatchSpec {
                        old: &old_bytes,
                        ctrl: &ctrl,
                        patch_id,
                        expected_size: *target_size as usize,
                        expected_sha256: &expected_target,
                        dest: &dest,
                    },
                    &mut io_buf,
                    cancel,
                )?;
                apply_unix_mode(&dest, *mode);
            }
            DeltaEntry::Replace {
                sha256,
                size,
                mode,
                blob_id,
                ..
            } => {
                let expected_sha = normalize_sha256_hex(sha256).ok_or_else(|| {
                    StageError::InvalidArchive(format!("invalid replace SHA-256: {rel_posix}"))
                })?;
                validate_safe_id(blob_id)?;
                written_total = written_total.saturating_add(*size);
                if written_total > MAX_EXTRACTED_BYTES {
                    return Err(StageError::InvalidArchive(
                        "reconstructed delta exceeds 512 MiB limit".into(),
                    )
                    .into());
                }
                extract_verified_zip_blob(
                    &mut zip,
                    ExtractZipBlobSpec {
                        zip_name: &format!("blobs/{blob_id}"),
                        dest: &dest,
                        expected_size: *size,
                        expected_sha256: &expected_sha,
                        rel_label: &rel_posix,
                    },
                    &mut io_buf,
                    cancel,
                )?;
                apply_unix_mode(&dest, *mode);
            }
            DeltaEntry::Symlink { .. } => unreachable!("symlinks handled in pass 2"),
        }
    }

    // Pass 2: create validated symlinks after all regular files are in place.
    for (rel_posix, rel, target_rel) in planned_symlinks {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        ensure_no_symlink_ancestors(&target_root, &rel)?;
        let dest = target_root.join(&rel);
        if fs::symlink_metadata(&dest).is_ok() {
            return Err(StageError::InvalidArchive(format!(
                "symlink destination already exists: {rel_posix}"
            ))
            .into());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target_rel, &dest)?;
        #[cfg(not(unix))]
        let _ = target_rel;
    }

    Ok(deleted_clean)
}

fn normalize_manifest_rel_path(raw: &str) -> Result<String> {
    let clean = validate_relative_zip_path(raw)?;
    let mut parts = Vec::new();
    for comp in clean.components() {
        let seg = comp.as_os_str().to_str().ok_or_else(|| {
            StageError::InvalidArchive(format!("non-UTF-8 delta entry path: {raw}"))
        })?;
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn read_exact_cancellable(
    reader: &mut impl Read,
    mut dst: &mut [u8],
    truncated_msg: &'static str,
    cancel: &CancelToken,
) -> Result<()> {
    while !dst.is_empty() {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        match reader.read(dst) {
            Ok(0) => return Err(StageError::InvalidArchive(truncated_msg.into()).into()),
            Ok(n) => dst = &mut dst[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

struct StreamPatchSpec<'a> {
    old: &'a [u8],
    ctrl: &'a [u8],
    patch_id: &'a str,
    expected_size: usize,
    expected_sha256: &'a str,
    dest: &'a Path,
}

fn stream_patch_to_verified_file(
    diff_zip: &mut zip::ZipArchive<File>,
    extra_zip: &mut zip::ZipArchive<File>,
    spec: StreamPatchSpec<'_>,
    io_buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<()> {
    let StreamPatchSpec {
        old,
        ctrl,
        patch_id,
        expected_size,
        expected_sha256,
        dest,
    } = spec;
    validate_patch_ctrl(old.len(), ctrl, None, None, expected_size)?;
    let diff_name = format!("patches/{patch_id}.diff");
    let extra_name = format!("patches/{patch_id}.extra");
    let mut diff_entry = diff_zip.by_name(&diff_name).map_err(|_| {
        StageError::InvalidArchive(format!("missing required entry in delta ZIP: {diff_name}"))
    })?;
    if diff_entry.size() > MAX_PATCH_FILE_BYTES {
        return Err(StageError::InvalidArchive(format!(
            "delta ZIP entry exceeds size limit: {diff_name}"
        ))
        .into());
    }
    let mut extra_entry = extra_zip.by_name(&extra_name).map_err(|_| {
        StageError::InvalidArchive(format!("missing required entry in delta ZIP: {extra_name}"))
    })?;
    if extra_entry.size() > MAX_PATCH_FILE_BYTES {
        return Err(StageError::InvalidArchive(format!(
            "delta ZIP entry exceeds size limit: {extra_name}"
        ))
        .into());
    }

    let mut out = create_new_regular_file(dest)?;
    let res: Result<()> = (|| {
        let mut hasher = ShaContext::new(&SHA256);
        let (in_buf, out_buf) = io_buf.split_at_mut(io_buf.len() / 2);
        let mut old_pos: i128 = 0;

        for chunk in ctrl.as_chunks::<CTRL_RECORD_BYTES>().0 {
            let extra_len = u32::from_le_bytes(chunk[0..4].try_into().expect("4 bytes")) as usize;
            let add_len = u32::from_le_bytes(chunk[4..8].try_into().expect("4 bytes")) as usize;
            let seek_delta = i64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes")) as i128;

            let mut rem = extra_len;
            while rem > 0 {
                let step = rem.min(in_buf.len());
                read_exact_cancellable(
                    &mut extra_entry,
                    &mut in_buf[..step],
                    "delta patch extra stream truncated",
                    cancel,
                )?;
                hasher.update(&in_buf[..step]);
                out.write_all(&in_buf[..step])?;
                rem -= step;
            }

            old_pos += seek_delta;
            let mut old_cur = old_pos as usize;
            let mut rem = add_len;
            while rem > 0 {
                let step = rem.min(in_buf.len());
                read_exact_cancellable(
                    &mut diff_entry,
                    &mut in_buf[..step],
                    "delta patch diff stream truncated",
                    cancel,
                )?;
                let old_slice = &old[old_cur..old_cur + step];
                for ((dst_b, &o), &d) in out_buf[..step]
                    .iter_mut()
                    .zip(old_slice)
                    .zip(&in_buf[..step])
                {
                    *dst_b = o.wrapping_add(d);
                }
                hasher.update(&out_buf[..step]);
                out.write_all(&out_buf[..step])?;
                old_cur += step;
                rem -= step;
            }
            old_pos += add_len as i128;
        }

        let mut trailing = [0u8; 1];
        if extra_entry.read(&mut trailing)? != 0 || diff_entry.read(&mut trailing)? != 0 {
            return Err(StageError::InvalidArchive(format!(
                "delta patch size mismatch after reconstruction (expected {expected_size} B)"
            ))
            .into());
        }
        let actual_target = hex_encode(hasher.finish().as_ref());
        if actual_target != expected_sha256 {
            return Err(StageError::Sha256Mismatch {
                expected: expected_sha256.to_owned(),
                actual: actual_target,
            }
            .into());
        }
        Ok(())
    })();
    drop(out);
    if res.is_err() {
        let _ = fs::remove_file(dest);
    }
    res
}

fn validate_safe_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(StageError::InvalidArchive(format!("invalid delta asset id: {id}")).into());
    }
    Ok(())
}

fn copy_verified_regular_file(
    src: &Path,
    dest: &Path,
    expected_size: u64,
    expected_sha256: &str,
    rel_label: &str,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<()> {
    let meta = fs::symlink_metadata(src).map_err(|_| {
        StageError::InvalidArchive(format!(
            "installed base file missing for delta: {rel_label}"
        ))
    })?;
    if !meta.file_type().is_file() || iris_base::fs_util::is_symlink_or_reparse(&meta) {
        return Err(StageError::InvalidArchive(format!(
            "installed base path is not a regular file: {rel_label}"
        ))
        .into());
    }
    if meta.len() != expected_size {
        return Err(StageError::SizeMismatch {
            expected: expected_size,
            actual: meta.len(),
        }
        .into());
    }
    let mut input = open_regular_nofollow(src)?;
    let mut output = create_new_regular_file(dest)?;
    let mut hasher = ShaContext::new(&SHA256);
    let mut total = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        let n = input.read(buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_size {
            return Err(StageError::SizeMismatch {
                expected: expected_size,
                actual: total,
            }
            .into());
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    if total != expected_size {
        return Err(StageError::SizeMismatch {
            expected: expected_size,
            actual: total,
        }
        .into());
    }
    let actual_sha = hex_encode(hasher.finish().as_ref());
    if actual_sha != expected_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_sha,
        }
        .into());
    }
    Ok(())
}

fn read_verified_regular_file(
    src: &Path,
    expected_sha256: &str,
    rel_label: &str,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(src).map_err(|_| {
        StageError::InvalidArchive(format!(
            "installed base file missing for binary patch: {rel_label}"
        ))
    })?;
    if !meta.file_type().is_file() || iris_base::fs_util::is_symlink_or_reparse(&meta) {
        return Err(StageError::InvalidArchive(format!(
            "installed base path for patch is not a regular file: {rel_label}"
        ))
        .into());
    }
    if meta.len() > MAX_PATCH_FILE_BYTES {
        return Err(StageError::InvalidArchive(format!(
            "installed base file exceeds 256 MiB patch limit: {rel_label}"
        ))
        .into());
    }
    let mut input = open_regular_nofollow(src)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let mut hasher = ShaContext::new(&SHA256);
    loop {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        let n = input.read(buf)?;
        if n == 0 {
            break;
        }
        if (bytes.len() + n) as u64 > MAX_PATCH_FILE_BYTES {
            return Err(StageError::InvalidArchive(format!(
                "installed base file exceeds 256 MiB patch limit: {rel_label}"
            ))
            .into());
        }
        hasher.update(&buf[..n]);
        bytes.extend_from_slice(&buf[..n]);
    }
    let actual_sha = hex_encode(hasher.finish().as_ref());
    if actual_sha != expected_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_sha,
        }
        .into());
    }
    Ok(bytes)
}

fn read_zip_entry_bounded(
    zip: &mut zip::ZipArchive<File>,
    name: &str,
    max_bytes: u64,
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let mut entry = zip.by_name(name).map_err(|_| {
        StageError::InvalidArchive(format!("missing required entry in delta ZIP: {name}"))
    })?;
    if entry.size() > max_bytes {
        return Err(StageError::InvalidArchive(format!(
            "delta ZIP entry exceeds size limit: {name}"
        ))
        .into());
    }
    let mut out = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    let mut buf = [0u8; 256 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        let n = entry.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() as u64 > max_bytes {
            return Err(StageError::InvalidArchive(format!(
                "delta ZIP entry exceeded size limit while reading: {name}"
            ))
            .into());
        }
    }
    if out.len() as u64 > max_bytes {
        return Err(StageError::InvalidArchive(format!(
            "delta ZIP entry exceeded size limit while reading: {name}"
        ))
        .into());
    }
    Ok(out)
}

struct ExtractZipBlobSpec<'a> {
    zip_name: &'a str,
    dest: &'a Path,
    expected_size: u64,
    expected_sha256: &'a str,
    rel_label: &'a str,
}

fn extract_verified_zip_blob(
    zip: &mut zip::ZipArchive<File>,
    spec: ExtractZipBlobSpec<'_>,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<()> {
    let ExtractZipBlobSpec {
        zip_name,
        dest,
        expected_size,
        expected_sha256,
        rel_label,
    } = spec;
    let mut entry = zip.by_name(zip_name).map_err(|_| {
        StageError::InvalidArchive(format!(
            "missing replacement blob {zip_name} for {rel_label}"
        ))
    })?;
    if entry.size() > MAX_PATCH_FILE_BYTES {
        return Err(StageError::InvalidArchive(format!(
            "replacement blob exceeds 256 MiB limit: {rel_label}"
        ))
        .into());
    }
    let mut output = create_new_regular_file(dest)?;
    let mut hasher = ShaContext::new(&SHA256);
    let mut total = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        let n = entry.read(buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_size {
            return Err(StageError::SizeMismatch {
                expected: expected_size,
                actual: total,
            }
            .into());
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    if total != expected_size {
        return Err(StageError::SizeMismatch {
            expected: expected_size,
            actual: total,
        }
        .into());
    }
    let actual_sha = hex_encode(hasher.finish().as_ref());
    if actual_sha != expected_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_sha,
        }
        .into());
    }
    Ok(())
}

fn apply_unix_mode(path: &Path, mode: Option<u32>) {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        let perm = mode & 0o777;
        if perm != 0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(perm));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0f) as usize]);
    }
    String::from_utf8(out).expect("ASCII hex")
}

/// Validates a path inside a `StagedUpdate` delete list before passing it to the OS swap helper.
pub(super) fn sanitize_delete_rel_path(raw: &str) -> Option<PathBuf> {
    // The Windows swap helper consumes one UTF-8 relative path per line.
    if raw.chars().any(char::is_control) {
        return None;
    }
    let norm = normalize_manifest_rel_path(raw).ok()?;
    if is_protected_inno_uninstaller_name(&norm) {
        return None;
    }
    validate_relative_zip_path(&norm).ok()
}

/// Computes the canonical tree SHA-256 of an extracted regular-file directory on disk,
/// matching [`compute_canonical_tree_sha256`]. Rejects symlinks, unexpected file types,
/// unsafe paths, entry count overflows, and byte-size overflows.
pub(super) fn compute_dir_canonical_tree_sha256(root: &Path) -> Result<String> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];

    fn walk(
        root: &Path,
        dir: &Path,
        rows: &mut Vec<(String, String)>,
        total_bytes: &mut u64,
        buf: &mut [u8],
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if iris_base::fs_util::is_symlink_or_reparse(&meta) {
                return Err(StageError::InvalidArchive(format!(
                    "unexpected symlink in staged directory: {}",
                    path.display()
                ))
                .into());
            }
            if meta.file_type().is_dir() {
                walk(root, &path, rows, total_bytes, buf)?;
            } else if meta.file_type().is_file() {
                if rows.len() >= MAX_ZIP_ENTRIES {
                    return Err(StageError::InvalidArchive(
                        "staged directory exceeds maximum file count".into(),
                    )
                    .into());
                }
                let rel = path.strip_prefix(root).map_err(|_| {
                    StageError::InvalidArchive("staged file escaped payload root".into())
                })?;
                let mut parts = Vec::new();
                for comp in rel.components() {
                    let Component::Normal(seg) = comp else {
                        return Err(StageError::InvalidArchive(format!(
                            "unexpected path component in staged directory: {}",
                            rel.display()
                        ))
                        .into());
                    };
                    let seg_str = seg.to_str().ok_or_else(|| {
                        StageError::InvalidArchive("non-UTF-8 staged filename".into())
                    })?;
                    parts.push(seg_str);
                }
                let rel_posix = normalize_manifest_rel_path(&parts.join("/"))?;
                let mut file = open_regular_nofollow(&path)?;
                let mut hasher = ShaContext::new(&SHA256);
                let mut file_size = 0u64;
                loop {
                    let n = file.read(buf)?;
                    if n == 0 {
                        break;
                    }
                    file_size = file_size.saturating_add(n as u64);
                    *total_bytes = total_bytes.saturating_add(n as u64);
                    if *total_bytes > MAX_EXTRACTED_BYTES {
                        return Err(StageError::InvalidArchive(
                            "staged directory exceeds 512 MiB limit".into(),
                        )
                        .into());
                    }
                    hasher.update(&buf[..n]);
                }
                let file_sha = hex_encode(hasher.finish().as_ref());
                rows.push((
                    rel_posix.clone(),
                    format!("F\t{rel_posix}\t{file_size}\t{file_sha}\n"),
                ));
            } else {
                return Err(StageError::InvalidArchive(format!(
                    "unexpected non-regular entry in staged directory: {}",
                    path.display()
                ))
                .into());
            }
        }
        Ok(())
    }

    walk(root, root, &mut rows, &mut total_bytes, &mut buf)?;
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut ctx = ShaContext::new(&SHA256);
    for (_, row) in rows {
        ctx.update(row.as_bytes());
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

pub(super) fn fold_rel_path_key(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().to_lowercase());
        }
    }
    parts.join("/")
}

pub(super) fn check_no_file_or_symlink_ancestors<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
    symlink_paths: &HashMap<String, (PathBuf, PathBuf)>,
    file_paths: &HashSet<String>,
) -> Result<()> {
    for path in paths {
        for anc in path.ancestors().skip(1) {
            if anc.as_os_str().is_empty() {
                break;
            }
            let anc_key = fold_rel_path_key(anc);
            if symlink_paths.contains_key(&anc_key) {
                return Err(StageError::InvalidArchive(format!(
                    "archive entry traverses symlinked ancestor: {}",
                    path.display()
                ))
                .into());
            }
            if file_paths.contains(&anc_key) {
                return Err(StageError::InvalidArchive(format!(
                    "archive entry traverses regular file ancestor: {}",
                    path.display()
                ))
                .into());
            }
        }
    }
    Ok(())
}

pub(super) fn validate_symlink_chains(
    symlink_map: &HashMap<String, (PathBuf, PathBuf)>,
) -> Result<()> {
    fn resolve(
        base_dir: &Path,
        target: &Path,
        symlink_map: &HashMap<String, (PathBuf, PathBuf)>,
        depth: usize,
    ) -> Result<PathBuf> {
        const MAX_SYMLINK_DEPTH: usize = 16;
        if depth > MAX_SYMLINK_DEPTH {
            return Err(StageError::InvalidArchive(
                "symlink chain exceeds maximum resolution depth".into(),
            )
            .into());
        }
        let mut cur = base_dir.to_path_buf();
        for comp in target.components() {
            match comp {
                Component::Normal(seg) => {
                    cur.push(seg);
                    let cur_key = fold_rel_path_key(&cur);
                    if let Some((_, next_target)) = symlink_map.get(&cur_key) {
                        let parent = cur.parent().unwrap_or(Path::new(""));
                        cur = resolve(parent, next_target, symlink_map, depth + 1)?;
                    }
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if !cur.pop() {
                        return Err(StageError::InvalidArchive(
                            "chained symlink escapes extraction root".into(),
                        )
                        .into());
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(StageError::InvalidArchive(
                        "invalid symlink target component".into(),
                    )
                    .into());
                }
            }
        }
        Ok(cur)
    }

    for (entry_rel, target) in symlink_map.values() {
        let base_dir = entry_rel.parent().unwrap_or(Path::new(""));
        resolve(base_dir, target, symlink_map, 0)?;
    }
    Ok(())
}

pub(super) fn ensure_no_symlink_ancestors(root: &Path, rel: &Path) -> Result<()> {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if iris_base::fs_util::is_symlink_or_reparse(&meta) => {
                return Err(StageError::InvalidArchive(format!(
                    "path traverses symlinked component: {}",
                    rel.display()
                ))
                .into());
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}
