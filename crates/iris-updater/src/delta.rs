//! Signed incremental (delta) update reconstruction and verification.
//!
//! Each `.delta.zip` archive contains a canonical `delta-manifest.json`, small
//! replacement blobs under `blobs/<id>`, and 3-stream binary patches under
//! `patches/<id>.{ctrl,diff,extra}` (DEFLATE-compressed natively by ZIP).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use iris_base::rt::CancelToken;
pub(super) use iris_base::text::hex_encode;
use ring::digest::{Context as ShaContext, SHA256};
use serde::{Deserialize, Serialize};

use super::manifest::normalize_sha256_hex;
use super::{
    MAX_EXTRACTED_BYTES, MAX_ZIP_ENTRIES, StageError, create_new_regular_file, invalid_archive,
    is_protected_update_rel_path, is_safe_single_filename, open_regular_nofollow,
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
    Copy {
        path: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        mode: Option<u32>,
    },
    Patch {
        path: String,
        base_sha256: String,
        target_sha256: String,
        target_size: u64,
        #[serde(default)]
        mode: Option<u32>,
        patch_id: String,
    },
    Replace {
        path: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        mode: Option<u32>,
        blob_id: String,
    },
    Symlink {
        path: String,
        link_target: String,
    },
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

fn parse_sha256_hex_slice(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed).trim();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

fn fast_canonical_posix_path(raw: &str) -> Result<Cow<'_, str>> {
    if !raw.is_empty()
        && raw.is_ascii()
        && !raw.starts_with('/')
        && !raw.ends_with('/')
        && raw.split('/').all(super::is_safe_path_segment)
    {
        return Ok(Cow::Borrowed(raw));
    }
    normalize_manifest_rel_path(raw).map(Cow::Owned)
}

fn push_file_tree_row(batch: &mut Vec<u8>, rel: &str, mut size: u64, hex64: &str) {
    let (mut num_buf, mut pos) = ([0u8; 20], 20usize);
    loop {
        pos -= 1;
        num_buf[pos] = b'0' + (size % 10) as u8;
        size /= 10;
        if size == 0 {
            break;
        }
    }
    batch.extend_from_slice(b"F\t");
    batch.extend_from_slice(rel.as_bytes());
    batch.push(b'\t');
    batch.extend_from_slice(&num_buf[pos..]);
    batch.push(b'\t');
    let hex_start = batch.len();
    batch.extend_from_slice(hex64.as_bytes());
    batch[hex_start..].make_ascii_lowercase();
    batch.push(b'\n');
}

/// Computes the deterministic canonical SHA-256 digest of a [`DeltaManifestDoc`]'s target tree.
///
/// Format matches `scripts/release/build-delta.py::canonical_tree_sha256` byte-for-byte:
/// - Regular files: `F\t<path>\t<size>\t<sha256>\n`
/// - Symlinks:      `L\t<path>\t<link_target>\n`
pub fn compute_canonical_tree_sha256(doc: &DeltaManifestDoc) -> Result<String> {
    enum Row<'a> {
        File(u64, &'a str),
        Link(&'a str),
    }
    let mut rows = Vec::with_capacity(doc.entries.len());
    for entry in &doc.entries {
        let rel = fast_canonical_posix_path(entry.raw_path())?;
        let row = match entry {
            DeltaEntry::Copy { sha256, size, .. }
            | DeltaEntry::Replace { sha256, size, .. }
            | DeltaEntry::Patch {
                target_sha256: sha256,
                target_size: size,
                ..
            } => Row::File(
                *size,
                parse_sha256_hex_slice(sha256).ok_or_else(|| {
                    invalid_archive(format!("invalid SHA-256 in delta entry: {rel}"))
                })?,
            ),
            DeltaEntry::Symlink { link_target, .. } => {
                if link_target.is_empty()
                    || link_target.contains(['\0', '\n', '\r'])
                    || iris_base::text::has_control_or_bidi(link_target)
                {
                    return Err(invalid_archive(format!(
                        "invalid symlink target in delta entry: {rel}"
                    )));
                }
                Row::Link(link_target)
            }
        };
        rows.push((rel, row));
    }
    rows.sort_by(|a, b| a.0.as_ref().cmp(b.0.as_ref()));
    let mut ctx = ShaContext::new(&SHA256);
    let mut batch = Vec::with_capacity(64 * 1024);
    for (rel, row) in rows {
        match row {
            Row::File(size, hex64) => push_file_tree_row(&mut batch, &rel, size, hex64),
            Row::Link(target) => {
                batch.extend_from_slice(b"L\t");
                batch.extend_from_slice(rel.as_bytes());
                batch.push(b'\t');
                batch.extend_from_slice(target.as_bytes());
                batch.push(b'\n');
            }
        }
        if batch.len() >= 60 * 1024 {
            ctx.update(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        ctx.update(&batch);
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

#[inline]
fn decode_ctrl_record(c: &[u8; CTRL_RECORD_BYTES]) -> (usize, usize, i128) {
    (
        u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize,
        u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as usize,
        i64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]) as i128,
    )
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
    let (chunks, rem) = ctrl.as_chunks::<CTRL_RECORD_BYTES>();
    if !rem.is_empty() {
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
        }
        old_pos = old_pos
            .checked_add(seek_delta)
            .filter(|&p| p >= 0 && p <= old_cap)
            .ok_or_else(|| invalid_archive("delta patch base cursor out of bounds"))?;
        if add_len > 0 {
            old_pos = old_pos
                .checked_add(add_len as i128)
                .filter(|&p| p <= old_cap)
                .ok_or_else(|| invalid_archive("delta patch base slice out of bounds"))?;
            diff_pos = diff_pos
                .checked_add(add_len)
                .ok_or_else(|| invalid_archive("delta patch diff stream offset overflow"))?;
            if diff_len.is_some_and(|cap| diff_pos as u64 > cap) {
                return Err(invalid_archive("delta patch diff stream truncated"));
            }
            out_len = out_len.saturating_add(add_len);
        }
        if out_len > expected_size {
            return Err(invalid_archive(
                "delta patch output exceeds declared target size",
            ));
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

/// Carryless 8-lane `u8::wrapping_add` inside a single `u64` register (SWAR).
#[inline]
fn swar_add_u8x8(a: u64, b: u64) -> u64 {
    const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    ((a & LOW7) + (b & LOW7)) ^ ((a ^ b) & !LOW7)
}

#[inline]
fn add_bytes_into(dst: &mut [u8], a: &[u8], b: &[u8]) {
    let ((dc, dr), (ac, ar), (bc, br)) = (
        dst.as_chunks_mut::<8>(),
        a.as_chunks::<8>(),
        b.as_chunks::<8>(),
    );
    for ((d, &av), &bv) in dc.iter_mut().zip(ac).zip(bc) {
        let bw = u64::from_ne_bytes(bv);
        *d = if bw == 0 {
            av
        } else {
            swar_add_u8x8(u64::from_ne_bytes(av), bw).to_ne_bytes()
        };
    }
    for ((d, &ab), &bb) in dr.iter_mut().zip(ar).zip(br) {
        *d = ab.wrapping_add(bb);
    }
}

#[inline]
fn add_bytes_in_place(dst: &mut [u8], src: &[u8]) {
    let ((dc, dr), (sc, sr)) = (dst.as_chunks_mut::<8>(), src.as_chunks::<8>());
    for (d, &sv) in dc.iter_mut().zip(sc) {
        let dw = u64::from_ne_bytes(*d);
        *d = if dw == 0 {
            sv
        } else {
            swar_add_u8x8(dw, u64::from_ne_bytes(sv)).to_ne_bytes()
        };
    }
    for (d, &sb) in dr.iter_mut().zip(sr) {
        *d = d.wrapping_add(sb);
    }
}

/// Applies a verified 3-stream binary patch (`ctrl`, `diff`, `extra`) onto `old` bytes.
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
    let mut out = vec![0u8; expected_size];
    let (mut old_pos, mut diff_pos, mut extra_pos, mut out_pos) = (0i128, 0usize, 0usize, 0usize);
    for chunk in ctrl.as_chunks::<CTRL_RECORD_BYTES>().0 {
        let (extra_len, add_len, seek_delta) = decode_ctrl_record(chunk);
        if extra_len > 0 {
            out[out_pos..out_pos + extra_len]
                .copy_from_slice(&extra[extra_pos..extra_pos + extra_len]);
            extra_pos += extra_len;
            out_pos += extra_len;
        }
        old_pos += seek_delta;
        if add_len > 0 {
            let s = old_pos as usize;
            add_bytes_into(
                &mut out[out_pos..out_pos + add_len],
                &old[s..s + add_len],
                &diff[diff_pos..diff_pos + add_len],
            );
            old_pos += add_len as i128;
            diff_pos += add_len;
            out_pos += add_len;
        }
    }
    debug_assert_eq!(out_pos, expected_size);
    Ok(out)
}

pub(super) fn open_zip_archive(path: &Path, label: &str) -> Result<zip::ZipArchive<File>> {
    let file = open_regular_nofollow(path).with_context(|| format!("failed to open {label}"))?;
    zip::ZipArchive::new(file)
        .map_err(|e| StageError::InvalidArchive(format!("invalid {label}: {e}")).into())
}

fn req_sha256(raw: &str, what: &str, rel: &str) -> Result<String> {
    normalize_sha256_hex(raw)
        .ok_or_else(|| invalid_archive(format!("invalid {what} SHA-256: {rel}")))
}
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
    let mut zip = open_zip_archive(delta_zip_path, "delta ZIP archive")?;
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
    if (
        doc.from_version.as_str(),
        doc.to_version.as_str(),
        doc.platform.as_str(),
        doc.root_dir.as_str(),
    ) != (
        expected.from_version,
        expected.to_version,
        expected.platform,
        expected.root_dir,
    ) {
        return Err(invalid_archive("delta manifest identity mismatch"));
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

    let (mut deleted_clean, mut deleted_seen) = (
        Vec::with_capacity(doc.deleted.len()),
        HashSet::with_capacity(doc.deleted.len()),
    );
    for raw_del in &doc.deleted {
        if raw_del.chars().any(char::is_control) {
            return Err(invalid_archive(
                "delta manifest delete path contains control characters",
            ));
        }
        let clean = normalize_manifest_rel_path(raw_del)?;
        if is_protected_update_rel_path(&clean) {
            return Err(invalid_archive(format!(
                "delta manifest attempted to delete protected path: {clean}"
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
        if is_protected_update_rel_path(&rel_posix) {
            return Err(invalid_archive(format!(
                "delta manifest attempted to overwrite protected path: {rel_posix}"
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
            _ => {
                file_keys.insert(folded_key);
                planned_files.push((rel_posix, rel, entry));
            }
        }
    }
    check_no_file_or_symlink_ancestors(&all_paths, &symlink_map, &file_keys)?;
    validate_symlink_chains(&symlink_map)?;

    let target_root = out_root.join(expected.root_dir);
    fs::create_dir_all(&target_root).context("failed to create reconstructed target root")?;
    let (mut written_total, mut extra_zip) = (0u64, None::<zip::ZipArchive<File>>);
    let bump_written = |written: &mut u64, size: u64| -> Result<()> {
        *written = written.saturating_add(size);
        (*written <= MAX_EXTRACTED_BYTES)
            .then_some(())
            .ok_or_else(|| invalid_archive("reconstructed delta exceeds 512 MiB limit"))
    };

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
                let expected_sha = req_sha256(sha256, "copy", &rel_posix)?;
                bump_written(&mut written_total, *size)?;
                let mut input = open_regular_nofollow(&base_dir.join(&rel)).map_err(|_| {
                    invalid_archive(format!("installed base file missing: {rel_posix}"))
                })?;
                let actual_len = input.metadata()?.len();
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
                let expected_base = req_sha256(base_sha256, "base", &rel_posix)?;
                let expected_target = req_sha256(target_sha256, "target", &rel_posix)?;
                validate_safe_id(patch_id)?;
                if *target_size > MAX_PATCH_FILE_BYTES {
                    return Err(invalid_archive(format!(
                        "patched file exceeds 256 MiB limit: {rel_posix}"
                    )));
                }
                bump_written(&mut written_total, *target_size)?;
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
                    Some(ref mut a) => a,
                    None => {
                        extra_zip.insert(open_zip_archive(delta_zip_path, "delta ZIP archive")?)
                    }
                };
                stream_patch_to_verified_file(
                    (&mut zip, extra_archive),
                    (
                        &old_bytes,
                        &ctrl,
                        patch_id,
                        *target_size as usize,
                        &expected_target,
                        &dest,
                    ),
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
                let expected_sha = req_sha256(sha256, "replace", &rel_posix)?;
                validate_safe_id(blob_id)?;
                bump_written(&mut written_total, *size)?;
                let mut entry = open_zip_entry_capped(
                    &mut zip,
                    &format!("blobs/{blob_id}"),
                    MAX_PATCH_FILE_BYTES,
                )?;
                stream_verified_file(&mut entry, &dest, *size, &expected_sha, &mut io_buf, cancel)?;
                apply_unix_mode(&dest, *mode);
            }
            DeltaEntry::Symlink { .. } => unreachable!(),
        }
    }

    for (rel_posix, rel, target_rel) in planned_symlinks {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        create_validated_symlink(&target_root, &rel, &target_rel, &rel_posix)?;
    }
    Ok(deleted_clean)
}

pub(super) fn create_validated_symlink(
    root: &Path,
    rel: &Path,
    target_rel: &Path,
    label: &str,
) -> Result<()> {
    ensure_no_symlink_ancestors(root, rel)?;
    let dest = root.join(rel);
    if fs::symlink_metadata(&dest).is_ok() {
        return Err(invalid_archive(format!(
            "symlink destination already exists: {label}"
        )));
    }
    #[cfg(unix)]
    {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(target_rel, &dest)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = target_rel;
        Err(invalid_archive(format!(
            "symlink entry not supported on this platform: {label}"
        )))
    }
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
        parts.push(
            seg.to_str()
                .ok_or_else(|| invalid_archive(format!("non-UTF-8 path: {}", path.display())))?,
        );
    }
    Ok(parts.join("/"))
}

fn normalize_manifest_rel_path(raw: &str) -> Result<String> {
    path_to_posix(&validate_relative_zip_path(raw)?)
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

fn verify_sha_match(hasher: ShaContext, expected_sha256: &str) -> Result<()> {
    let actual = hex_encode(hasher.finish().as_ref());
    if actual != expected_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual,
        }
        .into());
    }
    Ok(())
}

fn stream_patch_to_verified_file(
    (diff_zip, extra_zip): (&mut zip::ZipArchive<File>, &mut zip::ZipArchive<File>),
    (old, ctrl, patch_id, expected_size, expected_sha256, dest): (
        &[u8],
        &[u8],
        &str,
        usize,
        &str,
        &Path,
    ),
    io_buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<()> {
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
        let (mut hasher, mut filled, mut old_pos) = (ShaContext::new(&SHA256), 0usize, 0i128);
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
            let mut pump = |reader: &mut BufReader<zip::read::ZipFile<'_, File>>,
                            mut rem: usize,
                            msg: &'static str,
                            mut base_off: Option<usize>|
             -> Result<()> {
                while rem > 0 {
                    if filled == io_buf.len() {
                        flush(io_buf, &mut filled, &mut hasher, &mut out)?;
                    }
                    let step = rem.min(io_buf.len() - filled);
                    let slot = &mut io_buf[filled..filled + step];
                    read_exact_cancellable(reader, slot, msg, cancel)?;
                    if let Some(ref mut cur) = base_off {
                        add_bytes_in_place(slot, &old[*cur..*cur + step]);
                        *cur += step;
                    }
                    filled += step;
                    rem -= step;
                }
                Ok(())
            };
            pump(
                &mut extra_reader,
                extra_len,
                "delta patch extra stream truncated",
                None,
            )?;
            old_pos += seek_delta;
            pump(
                &mut diff_reader,
                add_len,
                "delta patch diff stream truncated",
                Some(old_pos as usize),
            )?;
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
        verify_sha_match(hasher, expected_sha256)
    })();
    drop(out);
    if res.is_err() {
        let _ = fs::remove_file(dest);
    }
    res
}

fn validate_safe_id(id: &str) -> Result<()> {
    (!id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(())
    .ok_or_else(|| invalid_archive(format!("invalid delta asset id: {id}")))
}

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
        let (mut hasher, mut total) = (ShaContext::new(&SHA256), 0u64);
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
        verify_sha_match(hasher, expected_sha256)
    })();
    drop(output);
    if res.is_err() {
        let _ = fs::remove_file(dest);
    }
    res
}

fn read_bounded_bytes(
    reader: &mut impl Read,
    cap_hint: usize,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: &CancelToken,
    mut on_chunk: impl FnMut(&[u8]),
    over_limit: impl FnOnce() -> anyhow::Error,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(cap_hint);
    loop {
        let limit = ((max_bytes + 1) - out.len() as u64).min(buf.len() as u64) as usize;
        let n = read_chunk_cancellable(reader, &mut buf[..limit], cancel)?;
        if n == 0 {
            return Ok(out);
        }
        if (out.len() + n) as u64 > max_bytes {
            return Err(over_limit());
        }
        on_chunk(&buf[..n]);
        out.extend_from_slice(&buf[..n]);
    }
}

fn read_verified_regular_file(
    src: &Path,
    expected_sha256: &str,
    rel_label: &str,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let mut input = open_regular_nofollow(src)
        .map_err(|_| invalid_archive(format!("installed base file missing: {rel_label}")))?;
    let len = input.metadata()?.len();
    if len > MAX_PATCH_FILE_BYTES {
        return Err(invalid_archive(format!(
            "installed base file exceeds 256 MiB patch limit: {rel_label}"
        )));
    }
    let mut hasher = ShaContext::new(&SHA256);
    let bytes = read_bounded_bytes(
        &mut input,
        len as usize,
        MAX_PATCH_FILE_BYTES,
        buf,
        cancel,
        |chunk| hasher.update(chunk),
        || {
            invalid_archive(format!(
                "installed base file exceeds 256 MiB patch limit: {rel_label}"
            ))
        },
    )?;
    verify_sha_match(hasher, expected_sha256)?;
    Ok(bytes)
}

pub(crate) fn read_zip_entry_bounded(
    zip: &mut zip::ZipArchive<File>,
    name: &str,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    let mut entry = open_zip_entry_capped(zip, name, max_bytes)?;
    let hint = entry.size().min(1024 * 1024) as usize;
    read_bounded_bytes(
        &mut entry,
        hint,
        max_bytes,
        buf,
        cancel,
        |_| {},
        || {
            invalid_archive(format!(
                "delta ZIP entry exceeded size limit while reading: {name}"
            ))
        },
    )
}

pub(super) fn apply_unix_mode(path: &Path, mode: Option<u32>) {
    #[cfg(unix)]
    if let Some(perm) = mode.map(|m| m & 0o777).filter(|&p| p != 0) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(perm));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

pub(super) fn hash_regular_file_bounded(
    path: &Path,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: &CancelToken,
) -> Result<(u64, String)> {
    let mut file = open_regular_nofollow(path)?;
    let (mut hasher, mut total) = (ShaContext::new(&SHA256), 0u64);
    loop {
        let n = read_chunk_cancellable(&mut file, buf, cancel)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(StageError::ArchiveTooLarge.into());
        }
        hasher.update(&buf[..n]);
    }
    Ok((total, hex_encode(hasher.finish().as_ref())))
}

pub(super) fn sanitize_delete_rel_path(raw: &str) -> Option<PathBuf> {
    if raw.chars().any(char::is_control) || iris_base::text::has_control_or_bidi(raw) {
        return None;
    }
    let norm = normalize_manifest_rel_path(raw).ok()?;
    (!is_protected_update_rel_path(&norm))
        .then(|| validate_relative_zip_path(&norm).ok())
        .flatten()
}

pub(super) fn compute_dir_canonical_tree_sha256(root: &Path) -> Result<String> {
    compute_dir_canonical_tree_sha256_with_symlinks(root, false)
}

pub(super) fn compute_dir_canonical_tree_sha256_with_symlinks(
    root: &Path,
    allow_symlinks: bool,
) -> Result<String> {
    enum DirTreeRow {
        File(u64, String),
        Link(String),
    }

    struct WalkState<'a> {
        allow_symlinks: bool,
        rows: Vec<(String, DirTreeRow)>,
        symlink_map: HashMap<String, (PathBuf, PathBuf)>,
        total_bytes: u64,
        buf: Vec<u8>,
        cancel: &'a CancelToken,
    }

    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.file_type().is_dir() || iris_base::fs_util::is_symlink_or_reparse(&root_meta) {
        return Err(invalid_archive("staged root is not a real directory"));
    }
    let never = CancelToken::new();
    let mut state = WalkState {
        allow_symlinks,
        rows: Vec::new(),
        symlink_map: HashMap::new(),
        total_bytes: 0,
        buf: vec![0u8; 64 * 1024],
        cancel: &never,
    };

    fn walk(root: &Path, dir: &Path, state: &mut WalkState<'_>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                if !state.allow_symlinks {
                    return Err(invalid_archive(format!(
                        "unexpected symlink in staged directory: {}",
                        path.display()
                    )));
                }
                if state.rows.len() >= MAX_ZIP_ENTRIES {
                    return Err(invalid_archive(
                        "staged directory exceeds maximum file count",
                    ));
                }
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| invalid_archive("staged symlink escaped payload root"))?;
                let rel_posix = normalize_manifest_rel_path(&path_to_posix(rel)?)?;
                let link_target = fs::read_link(&path)?;
                let raw_target = link_target.to_str().ok_or_else(|| {
                    invalid_archive(format!(
                        "staged symlink target is not valid UTF-8: {rel_posix}"
                    ))
                })?;
                if raw_target.is_empty()
                    || raw_target.contains(['\0', '\n', '\r'])
                    || iris_base::text::has_control_or_bidi(raw_target)
                {
                    return Err(invalid_archive(format!(
                        "invalid symlink target in staged directory: {rel_posix}"
                    )));
                }
                let rel_path = PathBuf::from(&rel_posix);
                let target_rel = validate_relative_symlink_target(&rel_path, raw_target)?;
                state
                    .symlink_map
                    .insert(fold_rel_path_key(&rel_path), (rel_path, target_rel));
                state
                    .rows
                    .push((rel_posix, DirTreeRow::Link(raw_target.to_owned())));
                continue;
            }
            if iris_base::fs_util::is_symlink_or_reparse(&meta) {
                return Err(invalid_archive(format!(
                    "unexpected symlink in staged directory: {}",
                    path.display()
                )));
            }
            if meta.file_type().is_dir() {
                walk(root, &path, state)?;
            } else if meta.file_type().is_file() {
                if state.rows.len() >= MAX_ZIP_ENTRIES {
                    return Err(invalid_archive(
                        "staged directory exceeds maximum file count",
                    ));
                }
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| invalid_archive("staged file escaped payload root"))?;
                let rel_posix = normalize_manifest_rel_path(&path_to_posix(rel)?)?;
                let (file_size, file_sha) = hash_regular_file_bounded(
                    &path,
                    MAX_EXTRACTED_BYTES.saturating_sub(state.total_bytes),
                    &mut state.buf,
                    state.cancel,
                )
                .map_err(|err| match err.downcast_ref::<StageError>() {
                    Some(StageError::ArchiveTooLarge) => {
                        invalid_archive("staged directory exceeds 512 MiB limit")
                    }
                    _ => err,
                })?;
                state.total_bytes = state.total_bytes.saturating_add(file_size);
                state
                    .rows
                    .push((rel_posix, DirTreeRow::File(file_size, file_sha)));
            } else {
                return Err(invalid_archive(format!(
                    "unexpected non-regular entry in staged directory: {}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    walk(root, root, &mut state)?;
    if !state.symlink_map.is_empty() {
        validate_symlink_chains(&state.symlink_map)?;
    }
    state.rows.sort_by(|a, b| a.0.cmp(&b.0));
    let (mut ctx, mut batch) = (ShaContext::new(&SHA256), Vec::with_capacity(64 * 1024));
    for (rel, row) in state.rows {
        match row {
            DirTreeRow::File(size, sha) => push_file_tree_row(&mut batch, &rel, size, &sha),
            DirTreeRow::Link(target) => {
                batch.extend_from_slice(b"L\t");
                batch.extend_from_slice(rel.as_bytes());
                batch.push(b'\t');
                batch.extend_from_slice(target.as_bytes());
                batch.push(b'\n');
            }
        }
        if batch.len() >= 60 * 1024 {
            ctx.update(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        ctx.update(&batch);
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

fn fold_rel_path_into(path: &Path, out: &mut String) {
    out.clear();
    if let Some(s) = path.to_str()
        && s.is_ascii()
    {
        for seg in s.split(['/', '\\']).filter(|g| !g.is_empty() && *g != ".") {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(seg);
        }
        out.make_ascii_lowercase();
        return;
    }
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&seg.to_string_lossy().to_lowercase());
        }
    }
}

pub(super) fn fold_rel_path_key(path: &Path) -> String {
    let mut out = String::with_capacity(path.as_os_str().len());
    fold_rel_path_into(path, &mut out);
    out
}

pub(super) fn check_no_file_or_symlink_ancestors<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
    symlink_paths: &HashMap<String, (PathBuf, PathBuf)>,
    file_paths: &HashSet<String>,
) -> Result<()> {
    if symlink_paths.is_empty() && file_paths.is_empty() {
        return Ok(());
    }
    let sym_lens = symlink_paths
        .keys()
        .fold(0u128, |m, k| m | (1u128 << (k.len() & 127)));
    let file_lens = file_paths
        .iter()
        .fold(0u128, |m, k| m | (1u128 << (k.len() & 127)));
    let any_lens = sym_lens | file_lens;
    let mut key = String::with_capacity(128);
    for path in paths {
        fold_rel_path_into(path, &mut key);
        for (idx, b) in key.bytes().enumerate() {
            if b == b'/' {
                let bit = 1u128 << (idx & 127);
                if (any_lens & bit) == 0 {
                    continue;
                }
                let anc = &key[..idx];
                if (sym_lens & bit) != 0 && symlink_paths.contains_key(anc) {
                    return Err(invalid_archive(format!(
                        "archive entry traverses symlinked ancestor: {}",
                        path.display()
                    )));
                }
                if (file_lens & bit) != 0 && file_paths.contains(anc) {
                    return Err(invalid_archive(format!(
                        "archive entry traverses regular file ancestor: {}",
                        path.display()
                    )));
                }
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
                    if let Some((_, next)) = symlink_map.get(&fold_rel_path_key(&cur)) {
                        cur = resolve(
                            cur.parent().unwrap_or(Path::new("")),
                            next,
                            symlink_map,
                            depth + 1,
                        )?;
                    }
                }
                Component::CurDir => {}
                Component::ParentDir if !cur.pop() => {
                    return Err(invalid_archive("chained symlink escapes extraction root"));
                }
                Component::ParentDir => {}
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
        let (mut buf, mut src) = (vec![0u8; 64], &b"corrupt-bytes"[..]);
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
        assert!(!dest.exists());

        for bad_del in "a\nb.dll|portable_data/settings.conf|PORTABLE_DATA/notes/note.md".split('|')
        {
            assert!(sanitize_delete_rel_path(bad_del).is_none(), "{bad_del}");
        }
        let bad_paths = "a\t0\t0000000000000000000000000000000000000000000000000000000000000000\nF\tb|Iris/CON.dll|Iris/NUL|Iris/COM1.bin|Iris/COM¹.bin|Iris/lpt9.txt|Iris/bad\u{202e}name.dll";
        for bad_path in bad_paths.split('|') {
            assert!(
                validate_relative_zip_path(bad_path).is_err(),
                "{bad_path:?}"
            );
        }

        let (mut a_vec, mut b_vec) = (Vec::with_capacity(65539), Vec::with_capacity(65539));
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                a_vec.push(a);
                b_vec.push(b);
            }
        }
        a_vec.extend_from_slice(&[0x7F, 0x80, 0xFF]);
        b_vec.extend_from_slice(&[0x01, 0x80, 0x01]);
        let mut ctrl = [0u8; 16];
        ctrl[4..8].copy_from_slice(&(a_vec.len() as u32).to_le_bytes());
        let patched = apply_binary_patch(&a_vec, &ctrl, &b_vec, &[], a_vec.len()).unwrap();
        let expected: Vec<u8> = a_vec
            .iter()
            .zip(&b_vec)
            .map(|(&a, &b)| a.wrapping_add(b))
            .collect();
        assert_eq!(patched, expected);

        assert_eq!(
            fold_rel_path_key(Path::new(r"Iris\SubDir\.\Asset.DLL")),
            "iris/subdir/asset.dll"
        );
        let win_child = [PathBuf::from(r"Iris\SubDir\Asset.DLL")];
        let mut files = HashSet::new();
        files.insert("iris/subdir".to_owned());
        assert!(check_no_file_or_symlink_ancestors(&win_child, &HashMap::new(), &files).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (real, link) = (dir.path().join("real"), dir.path().join("link"));
            fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(compute_dir_canonical_tree_sha256(&link).is_err());

            let unreadable = real.join("secret.bin");
            fs::write(&unreadable, b"data").unwrap();
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
            let err = compute_dir_canonical_tree_sha256(&real);
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
            if let Err(err) = err {
                assert!(
                    !err.to_string().contains("exceeds 512 MiB limit"),
                    "masked I/O error: {err:#}"
                );
            }

            // Symlink-aware canonical tree hashing matches `compute_canonical_tree_sha256`
            // byte-for-byte while `allow_symlinks = false` keeps rejecting symlinks.
            let app = dir.path().join("Iris.app");
            fs::create_dir_all(app.join("Contents/Frameworks/Foo.framework/Versions/A")).unwrap();
            let bin_bytes = b"macho-stub";
            fs::write(
                app.join("Contents/Frameworks/Foo.framework/Versions/A/Foo"),
                bin_bytes,
            )
            .unwrap();
            std::os::unix::fs::symlink(
                "A",
                app.join("Contents/Frameworks/Foo.framework/Versions/Current"),
            )
            .unwrap();
            let doc = DeltaManifestDoc {
                schema: DELTA_MANIFEST_SCHEMA,
                from_version: "0.0.4".into(),
                to_version: "0.0.5".into(),
                platform: "macos-arm64".into(),
                root_dir: "Iris.app".into(),
                entries: vec![
                    DeltaEntry::Copy {
                        path: "Contents/Frameworks/Foo.framework/Versions/A/Foo".into(),
                        sha256: hex_encode(ring::digest::digest(&SHA256, bin_bytes).as_ref()),
                        size: bin_bytes.len() as u64,
                        mode: Some(0o755),
                    },
                    DeltaEntry::Symlink {
                        path: "Contents/Frameworks/Foo.framework/Versions/Current".into(),
                        link_target: "A".into(),
                    },
                ],
                deleted: Vec::new(),
            };
            assert!(compute_dir_canonical_tree_sha256(&app).is_err());
            assert_eq!(
                compute_dir_canonical_tree_sha256_with_symlinks(&app, true).unwrap(),
                compute_canonical_tree_sha256(&doc).unwrap()
            );

            // Escaping symlinks inside the bundle must still be rejected.
            std::os::unix::fs::symlink("../../../../etc/passwd", app.join("Contents/escape"))
                .unwrap();
            assert!(compute_dir_canonical_tree_sha256_with_symlinks(&app, true).is_err());
        }
    }

    #[test]
    #[ignore]
    fn bench_updater_hot_paths() {
        let dir = tempfile::tempdir().unwrap();
        let (base_dir, out_dir) = (dir.path().join("base"), dir.path().join("out"));
        fs::create_dir_all(base_dir.join("assets")).unwrap();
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
        let make_doc = |entries| DeltaManifestDoc {
            schema: DELTA_MANIFEST_SCHEMA,
            from_version: "0.0.66".into(),
            to_version: "0.0.67".into(),
            platform: "macos-arm64".into(),
            root_dir: "Iris.app".into(),
            entries,
            deleted: Vec::new(),
        };
        let doc = make_doc(entries);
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

        let key = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
        let (sig, pubkey) = (
            crate::tests::sign_manifest(&key, &manifest_bytes),
            [crate::tests::public_key(&key)],
        );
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

        let sha64 = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90".to_owned();
        let (mut big_entries, mut big_paths, mut big_files, big_symlinks) = (
            Vec::with_capacity(4000),
            Vec::with_capacity(4000),
            HashSet::with_capacity(4000),
            HashMap::new(),
        );
        for i in 0..4000 {
            let p = format!(
                "Contents/Frameworks/Core.framework/Versions/A/Resources/lang_{:02}/asset_{i:04}.dat",
                i % 40
            );
            let pb = PathBuf::from(&p);
            big_files.insert(fold_rel_path_key(&pb));
            big_paths.push(pb);
            big_entries.push(DeltaEntry::Copy {
                path: p,
                sha256: sha64.clone(),
                size: 4096,
                mode: Some(0o644),
            });
        }
        let big_doc = make_doc(big_entries);
        let t = Instant::now();
        for _ in 0..20 {
            bb(compute_canonical_tree_sha256(&big_doc).unwrap());
        }
        println!("canonical_tree_4000_entries_x20: {:?}", t.elapsed());

        let t = Instant::now();
        for _ in 0..20 {
            let mut fk = HashSet::with_capacity(4000);
            for pb in &big_paths {
                fk.insert(fold_rel_path_key(pb));
            }
            check_no_file_or_symlink_ancestors(&big_paths, &big_symlinks, &fk).unwrap();
        }
        println!("preflight_ancestors_4000_entries_x20: {:?}", t.elapsed());

        let t = Instant::now();
        for _ in 0..200 {
            check_no_file_or_symlink_ancestors(&big_paths, &big_symlinks, &big_files).unwrap();
        }
        println!("check_ancestors_only_4000_x200: {:?}", t.elapsed());
    }
}
