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
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use iris_base::rt::CancelToken;
use ring::digest::{Context as ShaContext, SHA256};
use serde::{Deserialize, Serialize};

use super::manifest::normalize_sha256_hex;
use super::{
    MAX_EXTRACTED_BYTES, MAX_ZIP_ENTRIES, StageError, create_new_regular_file, invalid_archive,
    is_protected_inno_uninstaller_name, is_safe_single_filename, open_regular_nofollow,
    validate_relative_symlink_target, validate_relative_zip_path,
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

fn hash_canonical_rows(mut rows: Vec<(String, String)>) -> String {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut ctx = ShaContext::new(&SHA256);
    for (_, row) in rows {
        ctx.update(row.as_bytes());
    }
    hex_encode(ctx.finish().as_ref())
}

/// Computes the deterministic canonical SHA-256 digest of a [`DeltaManifestDoc`]'s target tree.
///
/// Format matches `scripts/release/build-delta.py::canonical_tree_sha256` byte-for-byte:
/// entries sorted by normalized POSIX relative path, each hashed as:
/// - Regular files: `F\t<path>\t<size>\t<sha256>\n`
/// - Symlinks:      `L\t<path>\t<link_target>\n`
pub fn compute_canonical_tree_sha256(doc: &DeltaManifestDoc) -> Result<String> {
    let mut rows = Vec::with_capacity(doc.entries.len());
    for entry in &doc.entries {
        let rel = normalize_manifest_rel_path(entry.raw_path())?;
        let row = match entry {
            DeltaEntry::Copy { sha256, size, .. } | DeltaEntry::Replace { sha256, size, .. } => {
                let hex = normalize_sha256_hex(sha256).ok_or_else(|| {
                    invalid_archive(format!("invalid SHA-256 in delta entry: {rel}"))
                })?;
                format!("F\t{rel}\t{size}\t{hex}\n")
            }
            DeltaEntry::Patch {
                target_sha256,
                target_size,
                ..
            } => {
                let hex = normalize_sha256_hex(target_sha256).ok_or_else(|| {
                    invalid_archive(format!("invalid target SHA-256 in delta entry: {rel}"))
                })?;
                format!("F\t{rel}\t{target_size}\t{hex}\n")
            }
            DeltaEntry::Symlink { link_target, .. } => {
                if link_target.is_empty() || link_target.contains(['\0', '\n', '\r']) {
                    return Err(invalid_archive(format!(
                        "invalid symlink target in delta entry: {rel}"
                    )));
                }
                format!("L\t{rel}\t{link_target}\n")
            }
        };
        rows.push((rel, row));
    }
    Ok(hash_canonical_rows(rows))
}

#[inline]
fn decode_ctrl_record(chunk: &[u8; CTRL_RECORD_BYTES]) -> (usize, usize, i128) {
    let extra_len = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
    let add_len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
    let seek_delta = i64::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
    ]) as i128;
    (extra_len, add_len, seek_delta)
}

fn validate_patch_ctrl(
    old_len: usize,
    ctrl: &[u8],
    diff_len: Option<u64>,
    extra_len_total: Option<u64>,
    expected_size: usize,
) -> Result<()> {
    if expected_size as u64 > MAX_PATCH_FILE_BYTES {
        return Err(invalid_archive(
            "delta patch target exceeds 256 MiB safety limit",
        ));
    }
    let (chunks, remainder) = ctrl.as_chunks::<CTRL_RECORD_BYTES>();
    if !remainder.is_empty() {
        return Err(invalid_archive(
            "delta patch control stream has invalid record alignment",
        ));
    }

    let old_cap = old_len as i128;
    let (mut old_pos, mut diff_pos, mut extra_pos, mut out_len) = (0i128, 0usize, 0usize, 0usize);
    for chunk in chunks {
        let (extra_len, add_len, seek_delta) = decode_ctrl_record(chunk);
        if extra_len > 0 {
            extra_pos = extra_pos
                .checked_add(extra_len)
                .ok_or_else(|| invalid_archive("delta patch extra stream offset overflow"))?;
            if extra_len_total.is_some_and(|cap| extra_pos as u64 > cap) {
                return Err(invalid_archive("delta patch extra stream truncated"));
            }
            out_len = out_len.saturating_add(extra_len);
            if out_len > expected_size {
                return Err(invalid_archive(
                    "delta patch output exceeds declared target size",
                ));
            }
        }
        old_pos = old_pos
            .checked_add(seek_delta)
            .ok_or_else(|| invalid_archive("delta patch base cursor overflow"))?;
        if old_pos < 0 || old_pos > old_cap {
            return Err(invalid_archive("delta patch base cursor out of bounds"));
        }
        if add_len > 0 {
            let next_old = old_pos
                .checked_add(add_len as i128)
                .ok_or_else(|| invalid_archive("delta patch base slice overflow"))?;
            if next_old > old_cap {
                return Err(invalid_archive("delta patch base slice out of bounds"));
            }
            diff_pos = diff_pos
                .checked_add(add_len)
                .ok_or_else(|| invalid_archive("delta patch diff stream offset overflow"))?;
            if diff_len.is_some_and(|cap| diff_pos as u64 > cap) {
                return Err(invalid_archive("delta patch diff stream truncated"));
            }
            out_len = out_len.saturating_add(add_len);
            if out_len > expected_size {
                return Err(invalid_archive(
                    "delta patch output exceeds declared target size",
                ));
            }
            old_pos = next_old;
        }
    }

    if extra_len_total.is_some_and(|cap| extra_pos as u64 != cap)
        || diff_len.is_some_and(|cap| diff_pos as u64 != cap)
        || out_len != expected_size
    {
        return Err(invalid_archive(format!(
            "delta patch size mismatch after reconstruction (expected {expected_size} B, got {out_len} B)"
        )));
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
    let (mut old_pos, mut diff_pos, mut extra_pos) = (0i128, 0usize, 0usize);

    for chunk in ctrl.as_chunks::<CTRL_RECORD_BYTES>().0 {
        let (extra_len, add_len, seek_delta) = decode_ctrl_record(chunk);
        if extra_len > 0 {
            out.extend_from_slice(&extra[extra_pos..extra_pos + extra_len]);
            extra_pos += extra_len;
        }
        old_pos += seek_delta;
        if add_len > 0 {
            let old_start = old_pos as usize;
            let dst_start = out.len();
            out.extend_from_slice(&old[old_start..old_start + add_len]);
            for (dst, &d) in out[dst_start..]
                .iter_mut()
                .zip(&diff[diff_pos..diff_pos + add_len])
            {
                *dst = dst.wrapping_add(d);
            }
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

/// Reconstructs the complete target application directory (`out_root/<root_dir>`) by combining
/// verified unchanged/base files from `base_dir` with verified patches and blobs in `delta_zip_path`.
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
    if !is_safe_single_filename(expected.root_dir) {
        return Err(invalid_archive("invalid delta target root directory"));
    }
    let file =
        open_regular_nofollow(delta_zip_path).context("failed to open delta update archive")?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| StageError::InvalidArchive(format!("invalid delta ZIP archive: {e}")))?;
    if zip.is_empty() || zip.len() > MAX_ZIP_ENTRIES {
        return Err(invalid_archive(format!(
            "unexpected delta ZIP entry count ({})",
            zip.len()
        )));
    }

    let mut io_buf = vec![0u8; 256 * 1024];
    let manifest_bytes = read_zip_entry_bounded(
        &mut zip,
        "delta-manifest.json",
        DELTA_MANIFEST_MAX_BYTES as u64,
        &mut io_buf,
        cancel,
    )?;
    let doc: DeltaManifestDoc =
        iris_base::bounded_json::decode(&manifest_bytes, DELTA_MANIFEST_MAX_BYTES).map_err(
            |_| StageError::InvalidArchive("failed to parse delta-manifest.json".into()),
        )?;

    if doc.schema != DELTA_MANIFEST_SCHEMA {
        return Err(invalid_archive(format!(
            "unsupported delta-manifest.json schema: {}",
            doc.schema
        )));
    }
    if doc.from_version != expected.from_version
        || doc.to_version != expected.to_version
        || doc.platform != expected.platform
        || doc.root_dir != expected.root_dir
    {
        return Err(invalid_archive(format!(
            "delta manifest identity mismatch (got {}->{} {} {}, expected {}->{} {} {})",
            doc.from_version,
            doc.to_version,
            doc.platform,
            doc.root_dir,
            expected.from_version,
            expected.to_version,
            expected.platform,
            expected.root_dir,
        )));
    }
    if doc.entries.is_empty() || doc.entries.len() > MAX_ZIP_ENTRIES {
        return Err(invalid_archive(format!(
            "unexpected delta manifest entry count ({})",
            doc.entries.len()
        )));
    }

    let actual_tree_sha = compute_canonical_tree_sha256(&doc)?;
    if actual_tree_sha != expected.target_tree_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected.target_tree_sha256.to_owned(),
            actual: actual_tree_sha,
        }
        .into());
    }

    // Validate all deleted paths up front: reject traversal, control chars, duplicates,
    // and reserved Inno Setup uninstallers.
    let mut deleted_clean = Vec::with_capacity(doc.deleted.len());
    let mut deleted_seen = HashSet::with_capacity(doc.deleted.len());
    for raw_del in &doc.deleted {
        if raw_del.chars().any(char::is_control) {
            return Err(invalid_archive(
                "delta manifest delete path contains control characters",
            ));
        }
        let clean = normalize_manifest_rel_path(raw_del)?;
        if is_protected_inno_uninstaller_name(&clean) {
            return Err(invalid_archive(format!(
                "delta manifest attempted to delete reserved uninstaller file: {clean}"
            )));
        }
        if deleted_seen.insert(clean.to_ascii_lowercase()) {
            deleted_clean.push(clean);
        }
    }

    let mut seen_keys = HashSet::with_capacity(doc.entries.len());
    let mut file_keys = HashSet::with_capacity(doc.entries.len());
    let mut all_paths = Vec::with_capacity(doc.entries.len());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut symlink_map: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
    let mut planned_files = Vec::with_capacity(doc.entries.len());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut planned_symlinks: Vec<(String, PathBuf, PathBuf)> = Vec::new();

    for entry in &doc.entries {
        let rel_posix = normalize_manifest_rel_path(entry.raw_path())?;
        if is_protected_inno_uninstaller_name(&rel_posix) {
            return Err(invalid_archive(format!(
                "delta manifest attempted to overwrite reserved uninstaller file: {rel_posix}"
            )));
        }
        let rel = validate_relative_zip_path(&rel_posix)?;
        let folded_key = fold_rel_path_key(&rel);
        if !seen_keys.insert(folded_key.clone()) {
            return Err(invalid_archive(format!(
                "duplicate or case-colliding entry path in delta manifest: {rel_posix}"
            )));
        }
        all_paths.push(rel.clone());
        match entry {
            DeltaEntry::Symlink { link_target, .. } => {
                let target_rel = validate_relative_symlink_target(&rel, link_target)?;
                #[cfg(not(unix))]
                {
                    let _ = target_rel;
                    return Err(invalid_archive(format!(
                        "symlink entry not supported on this platform: {rel_posix}"
                    )));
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
    let mut extra_zip: Option<zip::ZipArchive<File>> = None;
    let add_written = |written: &mut u64, size: u64| -> Result<()> {
        *written = written.saturating_add(size);
        if *written > MAX_EXTRACTED_BYTES {
            return Err(invalid_archive("reconstructed delta exceeds 512 MiB limit"));
        }
        Ok(())
    };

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
                let expected_sha = normalize_sha256_hex(sha256)
                    .ok_or_else(|| invalid_archive(format!("invalid copy SHA-256: {rel_posix}")))?;
                add_written(&mut written_total, *size)?;
                let (mut input, actual_len) = open_verified_base(&base_dir.join(&rel), &rel_posix)?;
                if actual_len != *size {
                    return Err(StageError::SizeMismatch {
                        expected: *size,
                        actual: actual_len,
                    }
                    .into());
                }
                stream_verified_file(&mut input, &dest, *size, &expected_sha, &mut io_buf, cancel)?;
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
                let expected_base = normalize_sha256_hex(base_sha256)
                    .ok_or_else(|| invalid_archive(format!("invalid base SHA-256: {rel_posix}")))?;
                let expected_target = normalize_sha256_hex(target_sha256).ok_or_else(|| {
                    invalid_archive(format!("invalid target SHA-256: {rel_posix}"))
                })?;
                validate_safe_id(patch_id)?;
                if *target_size > MAX_PATCH_FILE_BYTES {
                    return Err(invalid_archive(format!(
                        "patched file exceeds 256 MiB limit: {rel_posix}"
                    )));
                }
                add_written(&mut written_total, *target_size)?;
                let old_bytes = read_verified_regular_file(
                    &base_dir.join(&rel),
                    &expected_base,
                    &rel_posix,
                    &mut io_buf,
                    cancel,
                )?;
                let ctrl = read_zip_entry_bounded(
                    &mut zip,
                    &format!("patches/{patch_id}.ctrl"),
                    MAX_PATCH_FILE_BYTES,
                    &mut io_buf,
                    cancel,
                )?;
                let extra_archive = match extra_zip {
                    Some(ref mut archive) => archive,
                    None => {
                        let f = open_regular_nofollow(delta_zip_path)
                            .context("failed to open delta archive stream")?;
                        extra_zip.insert(zip::ZipArchive::new(f).map_err(|e| {
                            StageError::InvalidArchive(format!("invalid delta ZIP archive: {e}"))
                        })?)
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
                    invalid_archive(format!("invalid replace SHA-256: {rel_posix}"))
                })?;
                validate_safe_id(blob_id)?;
                add_written(&mut written_total, *size)?;
                let mut entry = open_zip_entry_capped(
                    &mut zip,
                    &format!("blobs/{blob_id}"),
                    MAX_PATCH_FILE_BYTES,
                )?;
                stream_verified_file(&mut entry, &dest, *size, &expected_sha, &mut io_buf, cancel)?;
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
            return Err(invalid_archive(format!(
                "symlink destination already exists: {rel_posix}"
            )));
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

fn path_to_posix(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        let Component::Normal(seg) = comp else {
            return Err(invalid_archive(format!(
                "unexpected path component: {}",
                path.display()
            )));
        };
        let seg = seg
            .to_str()
            .ok_or_else(|| invalid_archive(format!("non-UTF-8 path: {}", path.display())))?;
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn normalize_manifest_rel_path(raw: &str) -> Result<String> {
    path_to_posix(&validate_relative_zip_path(raw)?)
}

fn open_verified_base(src: &Path, rel_label: &str) -> Result<(File, u64)> {
    let meta = fs::symlink_metadata(src)
        .map_err(|_| invalid_archive(format!("installed base file missing: {rel_label}")))?;
    if !meta.file_type().is_file() || iris_base::fs_util::is_symlink_or_reparse(&meta) {
        return Err(invalid_archive(format!(
            "installed base path is not a regular file: {rel_label}"
        )));
    }
    Ok((open_regular_nofollow(src)?, meta.len()))
}

fn open_zip_entry_capped<'a>(
    zip: &'a mut zip::ZipArchive<File>,
    name: &str,
    max_bytes: u64,
) -> Result<zip::read::ZipFile<'a, File>> {
    let entry = zip
        .by_name(name)
        .map_err(|_| invalid_archive(format!("missing required entry in delta ZIP: {name}")))?;
    if entry.size() > max_bytes {
        return Err(invalid_archive(format!(
            "delta ZIP entry exceeds size limit: {name}"
        )));
    }
    Ok(entry)
}

pub(super) fn read_chunk_cancellable(
    reader: &mut impl Read,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<usize> {
    loop {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        match reader.read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
}

fn read_exact_cancellable(
    reader: &mut impl Read,
    mut dst: &mut [u8],
    truncated_msg: &'static str,
    cancel: &CancelToken,
) -> Result<()> {
    while !dst.is_empty() {
        let n = read_chunk_cancellable(reader, dst, cancel)?;
        if n == 0 {
            return Err(invalid_archive(truncated_msg));
        }
        dst = &mut dst[n..];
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
    let diff_entry = open_zip_entry_capped(
        diff_zip,
        &format!("patches/{patch_id}.diff"),
        MAX_PATCH_FILE_BYTES,
    )?;
    let extra_entry = open_zip_entry_capped(
        extra_zip,
        &format!("patches/{patch_id}.extra"),
        MAX_PATCH_FILE_BYTES,
    )?;
    validate_patch_ctrl(
        old.len(),
        ctrl,
        Some(diff_entry.size()),
        Some(extra_entry.size()),
        expected_size,
    )?;

    let mut diff_reader = BufReader::with_capacity(64 * 1024, diff_entry);
    let mut extra_reader = BufReader::with_capacity(64 * 1024, extra_entry);
    let mut out = create_new_regular_file(dest)?;
    let res: Result<()> = (|| {
        let mut hasher = ShaContext::new(&SHA256);
        let mut filled = 0usize;
        let mut old_pos: i128 = 0;

        let flush = |buf: &[u8],
                     filled: &mut usize,
                     hasher: &mut ShaContext,
                     out: &mut File|
         -> io::Result<()> {
            if *filled > 0 {
                hasher.update(&buf[..*filled]);
                out.write_all(&buf[..*filled])?;
                *filled = 0;
            }
            Ok(())
        };

        for chunk in ctrl.as_chunks::<CTRL_RECORD_BYTES>().0 {
            let (extra_len, add_len, seek_delta) = decode_ctrl_record(chunk);

            let mut rem = extra_len;
            while rem > 0 {
                if filled == io_buf.len() {
                    flush(io_buf, &mut filled, &mut hasher, &mut out)?;
                }
                let step = rem.min(io_buf.len() - filled);
                read_exact_cancellable(
                    &mut extra_reader,
                    &mut io_buf[filled..filled + step],
                    "delta patch extra stream truncated",
                    cancel,
                )?;
                filled += step;
                rem -= step;
            }

            old_pos += seek_delta;
            let (mut old_cur, mut rem) = (old_pos as usize, add_len);
            while rem > 0 {
                if filled == io_buf.len() {
                    flush(io_buf, &mut filled, &mut hasher, &mut out)?;
                }
                let step = rem.min(io_buf.len() - filled);
                let slot = &mut io_buf[filled..filled + step];
                read_exact_cancellable(
                    &mut diff_reader,
                    slot,
                    "delta patch diff stream truncated",
                    cancel,
                )?;
                for (dst_b, &o) in slot.iter_mut().zip(&old[old_cur..old_cur + step]) {
                    *dst_b = dst_b.wrapping_add(o);
                }
                filled += step;
                old_cur += step;
                rem -= step;
            }
            old_pos += add_len as i128;
        }
        flush(io_buf, &mut filled, &mut hasher, &mut out)?;

        let mut trailing = [0u8; 1];
        if read_chunk_cancellable(&mut extra_reader, &mut trailing, cancel)? != 0
            || read_chunk_cancellable(&mut diff_reader, &mut trailing, cancel)? != 0
        {
            return Err(invalid_archive(format!(
                "delta patch size mismatch after reconstruction (expected {expected_size} B)"
            )));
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
        return Err(invalid_archive(format!("invalid delta asset id: {id}")));
    }
    Ok(())
}

/// Streams `reader` into a newly created regular file `dest`, verifying exact byte size and
/// SHA-256 on the fly and removing `dest` if any check, write, or cancellation fails.
fn stream_verified_file(
    reader: &mut impl Read,
    dest: &Path,
    expected_size: u64,
    expected_sha256: &str,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<()> {
    let mut output = create_new_regular_file(dest)?;
    let res: Result<()> = (|| {
        let mut hasher = ShaContext::new(&SHA256);
        let mut total = 0u64;
        loop {
            let n = read_chunk_cancellable(reader, buf, cancel)?;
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
    })();
    drop(output);
    if res.is_err() {
        let _ = fs::remove_file(dest);
    }
    res
}

fn read_verified_regular_file(
    src: &Path,
    expected_sha256: &str,
    rel_label: &str,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let (mut input, len) = open_verified_base(src, rel_label)?;
    if len > MAX_PATCH_FILE_BYTES {
        return Err(invalid_archive(format!(
            "installed base file exceeds 256 MiB patch limit: {rel_label}"
        )));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    let mut hasher = ShaContext::new(&SHA256);
    loop {
        let n = read_chunk_cancellable(&mut input, buf, cancel)?;
        if n == 0 {
            break;
        }
        if (bytes.len() + n) as u64 > MAX_PATCH_FILE_BYTES {
            return Err(invalid_archive(format!(
                "installed base file exceeds 256 MiB patch limit: {rel_label}"
            )));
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
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let mut entry = open_zip_entry_capped(zip, name, max_bytes)?;
    let mut out = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    loop {
        let limit = ((max_bytes + 1) - out.len() as u64).min(buf.len() as u64) as usize;
        let n = read_chunk_cancellable(&mut entry, &mut buf[..limit], cancel)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() as u64 > max_bytes {
            return Err(invalid_archive(format!(
                "delta ZIP entry exceeded size limit while reading: {name}"
            )));
        }
    }
    Ok(out)
}

pub(super) fn apply_unix_mode(path: &Path, mode: Option<u32>) {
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

pub(super) use iris_base::text::hex_encode;

/// Validates a path inside a `StagedUpdate` delete list before passing it to the OS swap helper.
pub(super) fn sanitize_delete_rel_path(raw: &str) -> Option<PathBuf> {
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
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.file_type().is_dir() || iris_base::fs_util::is_symlink_or_reparse(&root_meta) {
        return Err(invalid_archive("staged root is not a real directory"));
    }
    let mut rows = Vec::new();
    let mut total_bytes = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let never = CancelToken::new();

    fn walk(
        root: &Path,
        dir: &Path,
        rows: &mut Vec<(String, String)>,
        total_bytes: &mut u64,
        buf: &mut [u8],
        cancel: &CancelToken,
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if iris_base::fs_util::is_symlink_or_reparse(&meta) {
                return Err(invalid_archive(format!(
                    "unexpected symlink in staged directory: {}",
                    path.display()
                )));
            }
            if meta.file_type().is_dir() {
                walk(root, &path, rows, total_bytes, buf, cancel)?;
            } else if meta.file_type().is_file() {
                if rows.len() >= MAX_ZIP_ENTRIES {
                    return Err(invalid_archive(
                        "staged directory exceeds maximum file count",
                    ));
                }
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| invalid_archive("staged file escaped payload root"))?;
                let rel_posix = normalize_manifest_rel_path(&path_to_posix(rel)?)?;
                let mut file = open_regular_nofollow(&path)?;
                let mut hasher = ShaContext::new(&SHA256);
                let mut file_size = 0u64;
                loop {
                    let n = read_chunk_cancellable(&mut file, buf, cancel)?;
                    if n == 0 {
                        break;
                    }
                    file_size = file_size.saturating_add(n as u64);
                    *total_bytes = total_bytes.saturating_add(n as u64);
                    if *total_bytes > MAX_EXTRACTED_BYTES {
                        return Err(invalid_archive("staged directory exceeds 512 MiB limit"));
                    }
                    hasher.update(&buf[..n]);
                }
                let file_sha = hex_encode(hasher.finish().as_ref());
                rows.push((
                    rel_posix.clone(),
                    format!("F\t{rel_posix}\t{file_size}\t{file_sha}\n"),
                ));
            } else {
                return Err(invalid_archive(format!(
                    "unexpected non-regular entry in staged directory: {}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    walk(root, root, &mut rows, &mut total_bytes, &mut buf, &never)?;
    Ok(hash_canonical_rows(rows))
}

pub(super) fn fold_rel_path_key(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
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
                return Err(invalid_archive(format!(
                    "archive entry traverses symlinked ancestor: {}",
                    path.display()
                )));
            }
            if file_paths.contains(&anc_key) {
                return Err(invalid_archive(format!(
                    "archive entry traverses regular file ancestor: {}",
                    path.display()
                )));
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
        if depth > 16 {
            return Err(invalid_archive(
                "symlink chain exceeds maximum resolution depth",
            ));
        }
        let mut cur = base_dir.to_path_buf();
        for comp in target.components() {
            match comp {
                Component::Normal(seg) => {
                    cur.push(seg);
                    if let Some((_, next_target)) = symlink_map.get(&fold_rel_path_key(&cur)) {
                        let parent = cur.parent().unwrap_or(Path::new(""));
                        cur = resolve(parent, next_target, symlink_map, depth + 1)?;
                    }
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if !cur.pop() {
                        return Err(invalid_archive("chained symlink escapes extraction root"));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(invalid_archive("invalid symlink target component"));
                }
            }
        }
        Ok(cur)
    }

    for (entry_rel, target) in symlink_map.values() {
        resolve(
            entry_rel.parent().unwrap_or(Path::new("")),
            target,
            symlink_map,
            0,
        )?;
    }
    Ok(())
}

pub(super) fn ensure_no_symlink_ancestors(root: &Path, rel: &Path) -> Result<()> {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if iris_base::fs_util::is_symlink_or_reparse(&meta) => {
                return Err(invalid_archive(format!(
                    "path traverses symlinked component: {}",
                    rel.display()
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use std::{hint::black_box as bb, time::Instant};

    #[test]
    fn stream_verified_file_cleans_up_partial_dest_and_rejects_bad_delete_and_symlink_root() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("partial.bin");
        let mut buf = vec![0u8; 64];
        let mut src: &[u8] = b"corrupt-bytes";
        let err = stream_verified_file(
            &mut src,
            &dest,
            13,
            &"0".repeat(64),
            &mut buf,
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<StageError>(),
            Some(StageError::Sha256Mismatch { .. })
        ));
        assert!(
            !dest.exists(),
            "failed verified stream must remove partial dest"
        );

        assert!(sanitize_delete_rel_path("a\nb.dll").is_none());
        #[cfg(unix)]
        {
            let real = dir.path().join("real");
            let link = dir.path().join("link");
            fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(compute_dir_canonical_tree_sha256(&link).is_err());
        }
    }

    #[test]
    #[ignore]
    fn bench_updater_hot_paths() {
        let dir = tempfile::tempdir().unwrap();
        let (base_dir, out_dir) = (dir.path().join("base"), dir.path().join("out"));
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        const SIZE: usize = 16 * 1024 * 1024;
        const RECORDS: usize = 16_384;
        const STEP: usize = SIZE / RECORDS;
        let old: Vec<u8> = (0..SIZE)
            .map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8)
            .collect();
        let mut target = old.clone();
        let (mut ctrl, mut diff, mut extra) = (
            Vec::with_capacity(RECORDS * 16),
            Vec::with_capacity(SIZE),
            Vec::with_capacity(RECORDS * 16),
        );
        for r in 0..RECORDS {
            let off = r * STEP;
            target[off..off + 16]
                .iter_mut()
                .for_each(|b| *b = b.wrapping_add(7));
            target[off + 16..off + STEP]
                .iter_mut()
                .for_each(|b| *b = b.wrapping_add(1));
            extra.extend_from_slice(&target[off..off + 16]);
            diff.extend((16..STEP).map(|k| target[off + k].wrapping_sub(old[off + k])));
            ctrl.extend_from_slice(&16u32.to_le_bytes());
            ctrl.extend_from_slice(&((STEP - 16) as u32).to_le_bytes());
            ctrl.extend_from_slice(&16i64.to_le_bytes());
        }

        let t = Instant::now();
        assert_eq!(
            apply_binary_patch(&old, &ctrl, &diff, &extra, SIZE).unwrap(),
            target
        );
        println!("apply_binary_patch_16mb_16k_rec: {:?}", t.elapsed());

        fs::write(base_dir.join("iris.bin"), &old).unwrap();
        let sha_of = |b: &[u8]| hex_encode(ring::digest::digest(&SHA256, b).as_ref());
        let (copy_buf, blob_buf) = (vec![0x5Au8; 64 * 1024], vec![0xA5u8; 32 * 1024]);
        let (copy_sha, blob_sha) = (sha_of(&copy_buf), sha_of(&blob_buf));
        let mut entries = vec![DeltaEntry::Patch {
            path: "iris.bin".into(),
            base_sha256: sha_of(&old),
            target_sha256: sha_of(&target),
            target_size: SIZE as u64,
            mode: Some(0o755),
            patch_id: "p0".into(),
        }];
        fs::create_dir_all(base_dir.join("assets")).unwrap();
        for i in 0..100 {
            let name = format!("assets/f{i:03}.dat");
            fs::write(base_dir.join(&name), &copy_buf).unwrap();
            entries.push(DeltaEntry::Copy {
                path: name,
                sha256: copy_sha.clone(),
                size: copy_buf.len() as u64,
                mode: Some(0o644),
            });
        }
        for i in 0..20 {
            entries.push(DeltaEntry::Replace {
                path: format!("blobs/b{i:02}.dat"),
                sha256: blob_sha.clone(),
                size: blob_buf.len() as u64,
                mode: Some(0o644),
                blob_id: format!("b{i}"),
            });
        }
        let doc = DeltaManifestDoc {
            schema: DELTA_MANIFEST_SCHEMA,
            from_version: "0.0.66".into(),
            to_version: "0.0.67".into(),
            platform: "macos-arm64".into(),
            root_dir: "Iris.app".into(),
            entries,
            deleted: Vec::new(),
        };
        let tree_sha = compute_canonical_tree_sha256(&doc).unwrap();
        let manifest_bytes = serde_json::to_vec(&doc).unwrap();
        let delta_zip = dir.path().join("update.delta.zip");
        let mut z = zip::ZipWriter::new(File::create(&delta_zip).unwrap());
        let opt = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in [
            ("delta-manifest.json", manifest_bytes.as_slice()),
            ("patches/p0.ctrl", &ctrl),
            ("patches/p0.diff", &diff),
            ("patches/p0.extra", &extra),
        ] {
            z.start_file(name, opt).unwrap();
            z.write_all(bytes).unwrap();
        }
        for i in 0..20 {
            z.start_file(format!("blobs/b{i}"), opt).unwrap();
            z.write_all(&blob_buf).unwrap();
        }
        z.finish().unwrap();

        let expect = DeltaReconstructExpectation {
            from_version: "0.0.66",
            to_version: "0.0.67",
            platform: "macos-arm64",
            root_dir: "Iris.app",
            target_tree_sha256: &tree_sha,
        };
        let t = Instant::now();
        reconstruct_from_delta_zip(&delta_zip, &base_dir, &out_dir, &expect).unwrap();
        println!("reconstruct_delta_zip_23mb_16k_rec: {:?}", t.elapsed());

        let t = Instant::now();
        assert_eq!(
            compute_dir_canonical_tree_sha256(&out_dir.join("Iris.app")).unwrap(),
            tree_sha
        );
        println!("compute_dir_tree_sha256_23mb: {:?}", t.elapsed());

        let key = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
        let sig = crate::tests::sign_manifest(&key, &manifest_bytes);
        let pubkey = [crate::tests::public_key(&key)];
        let t = Instant::now();
        for _ in 0..500 {
            assert!(bb(crate::verify_manifest_signature(
                &pubkey,
                &manifest_bytes,
                &sig
            )
            .is_ok()));
        }
        println!("verify_manifest_sig_x500: {:?}", t.elapsed());
    }
}
