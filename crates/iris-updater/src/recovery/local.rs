//! Filesystem-backed staged swapper and paired recovery launcher (`M5-1c`, `M5-1j`).
//!
//! Owns isolated on-disk program slots (`programs/slot-<seq>/`), profile
//! generations (`profiles/p<profile>/g<gen>/`), and RAII-cleaned staging trees
//! (`staging/`). Reconstructs `IRIS-DELTA v1` updates via `crate::delta`, falls
//! back to the manifest's signed full archive ONLY on `ChangedBase` or
//! `DamagedPackage` (never on `Trust` or `ProgramRevoked`), refuses post-commit
//! downgrades when `retained = true`, and supports forward-only `stage_repair`.

use super::engine::{
    Authorization, Data, Digest, Failure, Health, Launcher, Package, Pair, Program, Result,
};
use super::journal::checked_root;
use super::packages::Artifacts;
use crate::delta::{
    DELTA_MANIFEST_SCHEMA, DeltaManifestDoc, DeltaReconstructExpectation,
    compute_dir_canonical_tree_sha256, hex_encode, reconstruct_from_delta_zip_with_cancel,
};
use crate::{
    MAX_EXTRACTED_BYTES, MAX_ZIP_ENTRIES, StageError, create_new_regular_file,
    validate_relative_zip_path,
};
use iris_base::{bounded_json, fs_util, rt::CancelToken};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

const DELTA_MANIFEST_LIMIT: usize = 4 * 1024 * 1024;
const PROFILE_FORMAT_LIMIT: usize = 64;
const PACKAGE_ROOT_DIR: &str = "app";

/// Directories excluded when creating a fresh profile generation copy.
const EXCLUDED_PROFILE_DIRS: [&str; 4] = ["cache", "models", "media", "grants"];

struct StagingGuard {
    dir: PathBuf,
}

impl StagingGuard {
    fn create(staging_root: &Path, label: &str) -> Result<Self> {
        let dir = staging_root.join(label);
        if dir.exists() {
            return Err(Failure::Replay);
        }
        fs::create_dir(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn parse_hex_digest(hex: &str) -> Result<Digest> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(Failure::DamagedPackage);
    }
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[2 * idx..2 * idx + 2], 16)
            .map_err(|_| Failure::DamagedPackage)?;
    }
    Ok(out)
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn copy_regular_tree(src_root: &Path, dst_root: &Path) -> Result<()> {
    fn walk(base: &Path, current: &Path, dst_root: &Path) -> Result<()> {
        let mut entries: Vec<_> = fs::read_dir(current)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if fs_util::is_symlink_or_reparse(&meta) {
                return Err(Failure::BadProfile);
            }
            let rel = path.strip_prefix(base).map_err(|_| Failure::BadProfile)?;
            let target = dst_root.join(rel);
            if meta.is_dir() {
                fs::create_dir_all(&target)?;
                walk(base, &path, dst_root)?;
            } else if meta.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut reader = fs_util::open_regular_file(&path)?.ok_or(Failure::BadProfile)?;
                let mut writer = create_new_regular_file(&target)?;
                io::copy(&mut reader, &mut writer)?;
                writer.sync_all()?;
            } else {
                return Err(Failure::BadProfile);
            }
        }
        Ok(())
    }

    fs::create_dir_all(dst_root)?;
    walk(src_root, src_root, dst_root)?;
    sync_dir(dst_root)
}

fn extract_full_zip_app(input: &mut File, destination_root: &Path) -> Result<PathBuf> {
    input.rewind()?;
    let mut archive = zip::ZipArchive::new(input).map_err(|_| Failure::DamagedPackage)?;
    if archive.is_empty() || archive.len() > MAX_ZIP_ENTRIES {
        return Err(Failure::DamagedPackage);
    }
    let mut seen_folded = BTreeSet::new();
    let mut written_total: u64 = 0;
    let mut has_app_files = false;
    let app_root = destination_root.join(PACKAGE_ROOT_DIR);
    fs::create_dir_all(&app_root)?;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|_| Failure::DamagedPackage)?;
        if entry.is_symlink() {
            return Err(Failure::DamagedPackage);
        }
        let raw_name = entry
            .name()
            .map_err(|_| Failure::DamagedPackage)?
            .into_owned();
        if entry.is_dir() {
            let trimmed = raw_name.trim_end_matches('/');
            if !trimmed.is_empty() {
                let rel =
                    validate_relative_zip_path(trimmed).map_err(|_| Failure::DamagedPackage)?;
                let mut comps = rel.components();
                if comps.next().and_then(|c| c.as_os_str().to_str()) != Some(PACKAGE_ROOT_DIR) {
                    return Err(Failure::DamagedPackage);
                }
            }
            continue;
        }
        let rel = validate_relative_zip_path(&raw_name).map_err(|_| Failure::DamagedPackage)?;
        let mut comps = rel.components();
        if comps.next().and_then(|c| c.as_os_str().to_str()) != Some(PACKAGE_ROOT_DIR) {
            return Err(Failure::DamagedPackage);
        }
        let sub_rel = comps.as_path();
        if sub_rel.as_os_str().is_empty() {
            return Err(Failure::DamagedPackage);
        }
        let folded = raw_name.to_ascii_lowercase();
        if !seen_folded.insert(folded) {
            return Err(Failure::DamagedPackage);
        }
        let dest = app_root.join(sub_rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = create_new_regular_file(&dest)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written_total = written_total.saturating_add(n as u64);
            if written_total > MAX_EXTRACTED_BYTES {
                return Err(Failure::DamagedPackage);
            }
            out.write_all(&buf[..n])?;
        }
        out.sync_all()?;
        has_app_files = true;
    }
    if !has_app_files {
        return Err(Failure::DamagedPackage);
    }
    Ok(app_root)
}

/// Concrete filesystem-backed Next launcher, artifact store, and live authority
/// boundary over isolated program slots and profile generations.
pub struct LocalLauncher {
    root: PathBuf,
    control: PathBuf,
    programs: PathBuf,
    staging: PathBuf,
    profiles: PathBuf,
    packages: BTreeMap<String, PathBuf>,
    revoked_programs: BTreeSet<Digest>,
    approved_repair_sources: Vec<Pair>,
    trust_denied: bool,
    platform_failure: Option<Failure>,
    probe_failure: Option<Failure>,
    fail_extension_once: bool,
    extension_disabled: bool,
    requests: Vec<String>,
    work_seq: u64,
}

impl LocalLauncher {
    pub fn new(root: &Path) -> Result<Self> {
        checked_root(root)?;
        let control = root.join("control");
        let programs = root.join("programs");
        let staging = root.join("staging");
        let profiles = root.join("profiles");
        for dir in [&control, &programs, &staging, &profiles] {
            if dir.exists() {
                checked_root(dir)?;
            } else {
                fs::create_dir(dir)?;
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            control,
            programs,
            staging,
            profiles,
            packages: BTreeMap::new(),
            revoked_programs: BTreeSet::new(),
            approved_repair_sources: Vec::new(),
            trust_denied: false,
            platform_failure: None,
            probe_failure: None,
            fail_extension_once: false,
            extension_disabled: false,
            requests: Vec::new(),
            work_seq: 0,
        })
    }

    pub fn control_dir(&self) -> PathBuf {
        self.control.clone()
    }

    pub fn staging_dir(&self) -> &Path {
        &self.staging
    }

    pub fn program_slot(&self, sequence: u64) -> PathBuf {
        self.programs.join(format!("slot-{sequence}"))
    }

    pub fn profile_generation(&self, profile: u64, generation: u64) -> PathBuf {
        self.profiles
            .join(format!("p{profile}"))
            .join(format!("g{generation}"))
    }

    /// Measure the recursive regular-file canonical SHA-256 of a program directory.
    pub fn measure_program_tree(dir: &Path) -> Result<Digest> {
        checked_root(dir)?;
        let hex = compute_dir_canonical_tree_sha256(dir).map_err(|_| Failure::DamagedPackage)?;
        parse_hex_digest(&hex)
    }

    /// Populate a clean immutable program slot on disk and return its measured `Program`.
    pub fn seed_program(&self, sequence: u64, files: &[(&str, &[u8])]) -> Result<Program> {
        if sequence == 0 || files.is_empty() {
            return Err(Failure::DamagedPackage);
        }
        let slot = self.program_slot(sequence);
        if slot.exists() {
            return Err(Failure::Replay);
        }
        let guard = StagingGuard::create(&self.staging, &format!("seed-prog-{sequence}"))?;
        let staged = guard.path().join(PACKAGE_ROOT_DIR);
        fs::create_dir(&staged)?;
        for (raw_rel, body) in files {
            let rel = validate_relative_zip_path(raw_rel).map_err(|_| Failure::DamagedPackage)?;
            let dest = staged.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = create_new_regular_file(&dest)?;
            file.write_all(body)?;
            file.sync_all()?;
        }
        let tree = Self::measure_program_tree(&staged)?;
        fs::rename(&staged, &slot)?;
        sync_dir(&self.programs)?;
        Ok(Program { sequence, tree })
    }

    /// Populate a clean profile generation directory (`format.txt` + `work/...`).
    pub fn seed_profile(
        &self,
        profile: u64,
        generation: u64,
        format: u32,
        work_files: &[(&str, &[u8])],
    ) -> Result<Data> {
        if profile == 0 || generation == 0 || format == 0 {
            return Err(Failure::BadProfile);
        }
        let profile_root = self.profiles.join(format!("p{profile}"));
        fs::create_dir_all(&profile_root)?;
        let gen_dir = self.profile_generation(profile, generation);
        if gen_dir.exists() {
            return Err(Failure::Replay);
        }
        fs::create_dir(&gen_dir)?;
        let work_dir = gen_dir.join("work");
        fs::create_dir(&work_dir)?;
        for (raw_rel, body) in work_files {
            let rel = validate_relative_zip_path(raw_rel).map_err(|_| Failure::BadProfile)?;
            let dest = work_dir.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = create_new_regular_file(&dest)?;
            file.write_all(body)?;
            file.sync_all()?;
        }
        let mut fmt_file = create_new_regular_file(&gen_dir.join("format.txt"))?;
        fmt_file.write_all(format.to_string().as_bytes())?;
        fmt_file.sync_all()?;
        sync_dir(&gen_dir)?;
        Ok(Data {
            profile,
            generation,
            format,
        })
    }

    /// Create a regular ZIP archive rooted at `app/` for full-package staging.
    pub fn build_full_zip(dest: &Path, files: &[(&str, &[u8])]) -> Result<()> {
        let file = create_new_regular_file(dest)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (raw_rel, body) in files {
            let rel = validate_relative_zip_path(raw_rel).map_err(|_| Failure::DamagedPackage)?;
            let mut parts = vec![PACKAGE_ROOT_DIR.to_owned()];
            for comp in rel.components() {
                parts.push(
                    comp.as_os_str()
                        .to_str()
                        .ok_or(Failure::DamagedPackage)?
                        .to_owned(),
                );
            }
            zip.start_file(parts.join("/"), options)
                .map_err(|_| Failure::DamagedPackage)?;
            zip.write_all(body)?;
        }
        let finished = zip.finish().map_err(|_| Failure::DamagedPackage)?;
        finished.sync_all()?;
        Ok(())
    }

    /// Measure a regular package file on disk and construct its verified `Package` descriptor.
    pub fn file_package(url: impl Into<String>, path: &Path) -> Result<Package> {
        if let Some(parent) = path.parent() {
            checked_root(parent)?;
        }
        let mut file = fs_util::open_regular_file(path)?.ok_or(Failure::DamagedPackage)?;
        let size = file.metadata()?.len();
        let (_, digest) = super::packages::hash_file(&mut file, size, || Ok(()))?;
        Ok(Package {
            url: url.into(),
            size,
            sha256: digest,
        })
    }

    /// Bind an approved package URL to a local regular file (never derives paths from URLs).
    pub fn register_package(&mut self, url: impl Into<String>, path: PathBuf) {
        self.packages.insert(url.into(), path);
    }

    pub fn revoke_program(&mut self, tree: Digest) {
        self.revoked_programs.insert(tree);
    }

    pub fn set_trust_denied(&mut self, denied: bool) {
        self.trust_denied = denied;
    }

    pub fn approve_repair_source(&mut self, protected: Pair) {
        if !self.approved_repair_sources.contains(&protected) {
            self.approved_repair_sources.push(protected);
        }
    }

    pub fn set_platform_failure(&mut self, failure: Option<Failure>) {
        self.platform_failure = failure;
    }

    pub fn set_probe_failure(&mut self, failure: Option<Failure>) {
        self.probe_failure = failure;
    }

    pub fn fail_optional_extension_once(&mut self) {
        self.fail_extension_once = true;
    }

    pub fn extension_disabled(&self) -> bool {
        self.extension_disabled
    }

    pub fn requests(&self) -> &[String] {
        &self.requests
    }

    pub fn clear_requests(&mut self) {
        self.requests.clear();
    }

    fn next_work_label(&mut self, prefix: &str, id: u64) -> String {
        self.work_seq += 1;
        format!("{prefix}-{id}-{}", self.work_seq)
    }

    fn validate_profile(&self, data: Data) -> Result<()> {
        let gen_dir = self.profile_generation(data.profile, data.generation);
        checked_root(&gen_dir)?;
        let work_dir = gen_dir.join("work");
        checked_root(&work_dir)?;
        let (fmt_bytes, _) =
            fs_util::read_stamped_file_bounded(&gen_dir.join("format.txt"), PROFILE_FORMAT_LIMIT)?
                .ok_or(Failure::BadProfile)?;
        let parsed = std::str::from_utf8(&fmt_bytes)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .ok_or(Failure::BadProfile)?;
        if parsed != data.format {
            return Err(Failure::BadProfile);
        }
        Ok(())
    }

    fn publish_program_slot(&self, staged_app: &Path, target: Program) -> Result<Digest> {
        let actual = Self::measure_program_tree(staged_app)?;
        if actual != target.tree {
            return Ok(actual);
        }
        let slot = self.program_slot(target.sequence);
        if slot.exists() {
            let existing = Self::measure_program_tree(&slot)?;
            if existing == target.tree {
                return Ok(actual);
            }
            return Err(Failure::Replay);
        }
        fs::rename(staged_app, &slot)?;
        sync_dir(&self.programs)?;
        Ok(actual)
    }

    fn next_profile_generation(&self, profile: u64) -> Result<u64> {
        let profile_root = self.profiles.join(format!("p{profile}"));
        checked_root(&profile_root)?;
        let mut max_gen: u64 = 0;
        for entry in fs::read_dir(&profile_root)? {
            let entry = entry?;
            if let Some(num) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix('g'))
                .and_then(|digits| digits.parse::<u64>().ok())
            {
                max_gen = max_gen.max(num);
            }
        }
        max_gen.checked_add(1).ok_or(Failure::BadProfile)
    }

    fn root_checked(&self) -> Result<()> {
        checked_root(&self.root)
    }
}

impl Authorization for LocalLauncher {
    fn authorize(&mut self, target: Program) -> Result<()> {
        if self.trust_denied {
            return Err(Failure::Trust);
        }
        if self.revoked_programs.contains(&target.tree) {
            return Err(Failure::ProgramRevoked);
        }
        Ok(())
    }
}

impl Artifacts for LocalLauncher {
    fn reserve(&mut self, _target: Program, _format: u32, _package_bytes: u64) -> Result<()> {
        self.root_checked()?;
        checked_root(&self.staging)
    }

    fn check_base(&mut self, expected: Program) -> Result<()> {
        self.authorize(expected)?;
        if let Some(err) = self.platform_failure {
            return Err(err);
        }
        let slot = self.program_slot(expected.sequence);
        if !slot.is_dir() {
            return Err(Failure::ChangedBase);
        }
        let actual = Self::measure_program_tree(&slot).map_err(|_| Failure::ChangedBase)?;
        if actual != expected.tree {
            return Err(Failure::ChangedBase);
        }
        Ok(())
    }

    fn package(&mut self, package: &Package) -> Result<File> {
        self.requests.push(package.url.clone());
        let path = self
            .packages
            .get(&package.url)
            .ok_or(Failure::DamagedPackage)?;
        if let Some(parent) = path.parent() {
            checked_root(parent)?;
        }
        fs_util::open_regular_file(path)?.ok_or(Failure::DamagedPackage)
    }

    fn rebuild(
        &mut self,
        input: &mut File,
        base: Option<Program>,
        target: Program,
    ) -> Result<Digest> {
        self.root_checked()?;
        let label = self.next_work_label("rebuild", target.sequence);
        let guard = StagingGuard::create(&self.staging, &label)?;

        let staged_app = match base {
            Some(base_program) => {
                let base_dir = self.program_slot(base_program.sequence);
                if !base_dir.is_dir()
                    || Self::measure_program_tree(&base_dir).ok() != Some(base_program.tree)
                {
                    return Err(Failure::ChangedBase);
                }
                // Copy the verified handle into private staging so `input`'s
                // FileStamp stays untouched while `delta::reconstruct_from_delta_zip_with_cancel`
                // opens and reads the exact verified bytes.
                input.rewind()?;
                let staged_delta = guard.path().join("input.delta.zip");
                let mut copy_file = create_new_regular_file(&staged_delta)?;
                io::copy(input, &mut copy_file)?;
                copy_file.sync_all()?;
                drop(copy_file);

                let doc = {
                    let df = fs_util::open_regular_file(&staged_delta)?
                        .ok_or(Failure::DamagedPackage)?;
                    let mut z = zip::ZipArchive::new(df).map_err(|_| Failure::DamagedPackage)?;
                    let manifest_entry = z
                        .by_name("delta-manifest.json")
                        .map_err(|_| Failure::DamagedPackage)?;
                    if manifest_entry.size() > DELTA_MANIFEST_LIMIT as u64 {
                        return Err(Failure::DamagedPackage);
                    }
                    let mut raw = Vec::new();
                    manifest_entry
                        .take(DELTA_MANIFEST_LIMIT as u64 + 1)
                        .read_to_end(&mut raw)?;
                    let doc: DeltaManifestDoc = bounded_json::decode(&raw, DELTA_MANIFEST_LIMIT)
                        .map_err(|_| Failure::DamagedPackage)?;
                    if doc.schema != DELTA_MANIFEST_SCHEMA || doc.root_dir != PACKAGE_ROOT_DIR {
                        return Err(Failure::DamagedPackage);
                    }
                    doc
                };

                let expected_hex = hex_encode(&target.tree);
                let out_root = guard.path().join("reconstructed");
                fs::create_dir(&out_root)?;
                let expectation = DeltaReconstructExpectation {
                    from_version: &doc.from_version,
                    to_version: &doc.to_version,
                    platform: &doc.platform,
                    root_dir: PACKAGE_ROOT_DIR,
                    target_tree_sha256: &expected_hex,
                };
                if let Err(err) = reconstruct_from_delta_zip_with_cancel(
                    &staged_delta,
                    &base_dir,
                    &out_root,
                    &expectation,
                    &CancelToken::new(),
                ) {
                    if err
                        .downcast_ref::<StageError>()
                        .is_some_and(|e| matches!(e, StageError::Cancelled))
                    {
                        return Err(Failure::Cancelled);
                    }
                    // If the base slot drifted concurrently, classify as ChangedBase;
                    // otherwise DamagedPackage (both allow fallback to the signed full package).
                    if Self::measure_program_tree(&base_dir).ok() != Some(base_program.tree) {
                        return Err(Failure::ChangedBase);
                    }
                    return Err(Failure::DamagedPackage);
                }
                out_root.join(PACKAGE_ROOT_DIR)
            }
            None => {
                let extracted_root = guard.path().join("extracted");
                fs::create_dir(&extracted_root)?;
                extract_full_zip_app(input, &extracted_root)?
            }
        };

        self.publish_program_slot(&staged_app, target)
    }

    fn verify_platform(&mut self, target: Program) -> Result<()> {
        if let Some(err) = self.platform_failure {
            return Err(err);
        }
        let slot = self.program_slot(target.sequence);
        let actual = Self::measure_program_tree(&slot)?;
        if actual != target.tree {
            return Err(Failure::DamagedPackage);
        }
        Ok(())
    }
}

impl Launcher for LocalLauncher {
    fn validate(&mut self, pair: Pair) -> Result<()> {
        self.root_checked()?;
        let slot = self.program_slot(pair.program.sequence);
        let actual = Self::measure_program_tree(&slot)?;
        if actual != pair.program.tree {
            return Err(Failure::DamagedPackage);
        }
        self.validate_profile(pair.data)
    }

    fn authorize_repair_source(&mut self, protected: Pair) -> Result<()> {
        if self.trust_denied {
            return Err(Failure::Trust);
        }
        if !self.approved_repair_sources.contains(&protected) {
            return Err(Failure::Trust);
        }
        self.validate_profile(protected.data)
    }

    fn migrate_copy(&mut self, source: Data, target_format: u32) -> Result<u64> {
        self.root_checked()?;
        if target_format <= source.format {
            return Err(Failure::BadProfile);
        }
        self.validate_profile(source)?;
        let next_gen = self.next_profile_generation(source.profile)?;
        let label = self.next_work_label("profile", source.profile);
        let guard = StagingGuard::create(&self.staging, &label)?;
        let staged = guard.path().join(format!("g{next_gen}"));
        fs::create_dir(&staged)?;

        // Copy only user work into the fresh generation; explicitly exclude
        // cache, models, media, and authority/grant snapshots.
        let src_dir = self.profile_generation(source.profile, source.generation);
        for excluded in EXCLUDED_PROFILE_DIRS {
            debug_assert!(!staged.join(excluded).exists());
        }
        copy_regular_tree(&src_dir.join("work"), &staged.join("work"))?;
        let mut fmt_file = create_new_regular_file(&staged.join("format.txt"))?;
        fmt_file.write_all(target_format.to_string().as_bytes())?;
        fmt_file.sync_all()?;
        // Release the file handle before renaming its parent directory (Windows MoveFileExW
        // returns ERROR_ACCESS_DENIED / PermissionDenied if any child handle remains open).
        drop(fmt_file);
        sync_dir(&staged)?;

        let dest = self.profile_generation(source.profile, next_gen);
        if dest.exists() {
            return Err(Failure::Replay);
        }
        fs::rename(&staged, &dest)?;
        sync_dir(&self.profiles.join(format!("p{}", source.profile)))?;
        Ok(next_gen)
    }

    fn probe(&mut self, candidate: Pair) -> Result<Health> {
        if self.fail_extension_once {
            self.fail_extension_once = false;
            return Err(Failure::OptionalExtension);
        }
        if let Some(err) = self.probe_failure {
            return Err(err);
        }
        self.validate(candidate)?;
        // Rollback-only writeability probe on the candidate profile directory:
        // proves read-write health without mutating any user work file.
        let gen_dir = self.profile_generation(candidate.data.profile, candidate.data.generation);
        let probe_file = gen_dir.join(".probe-txn");
        let mut file = create_new_regular_file(&probe_file)?;
        file.write_all(b"probe")?;
        file.sync_all()?;
        drop(file);
        fs::remove_file(&probe_file)?;
        Ok(Health {
            main_window: true,
            data_read_write: true,
            native_backend: true,
        })
    }

    fn disable_failed_extension(&mut self) -> Result<()> {
        self.extension_disabled = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta::{DeltaEntry, compute_canonical_tree_sha256};
    use crate::recovery::Coordinator;
    use crate::recovery::engine::{Delta, Mode, Pending, Policy, Readiness, Request, Startup};
    use crate::recovery::journal::Journal;
    use crate::recovery::packages::{Feed, Release, Signed, Target, sha256};
    use crate::recovery::status::{self, Phase};
    use crate::tests::{public_key, sign_manifest};
    use ring::signature::Ed25519KeyPair;
    use tempfile::TempDir;

    const FEED_URL: &str = "https://github.com/fixture/next/releases/download/next-v1/feed.json";
    const READY: Readiness = Readiness {
        confirmed: true,
        playback_stopped: true,
        drafts_saved: true,
        jobs_resolved: true,
    };

    fn host_target() -> Target {
        let (platform, arch, install_type) = if cfg!(windows) {
            ("windows", "x86_64", "windows-zip")
        } else if cfg!(target_os = "linux") {
            ("linux", "x86_64", "linux-appimage")
        } else if cfg!(target_arch = "x86_64") {
            ("macos", "x86_64", "macos-app")
        } else {
            ("macos", "arm64", "macos-app")
        };
        Target {
            app_id: "io.github.alpenl.iris-next.dev".into(),
            channel: "dev".into(),
            platform: platform.into(),
            arch: arch.into(),
            install_type: install_type.into(),
            repository: "fixture/next".into(),
        }
    }

    fn file_package(url: &str, path: &Path) -> Package {
        let bytes = fs::read(path).unwrap();
        Package {
            url: url.to_owned(),
            size: bytes.len() as u64,
            sha256: sha256(&bytes),
        }
    }

    fn sign_and_check(
        coordinator: &mut Coordinator,
        local: &mut LocalLauncher,
        release: Release,
    ) -> Result<crate::recovery::Offer> {
        let key = Ed25519KeyPair::from_seed_unchecked(&[77; 32]).unwrap();
        let body = format!(
            "{{\"seq\":{},\"fmt\":{}}}",
            release.program.sequence, release.data_format
        )
        .into_bytes();
        let signature = sign_manifest(&key, &body);
        let feed = Feed {
            policy: Policy::PreDownload,
            pinned_url: FEED_URL,
            next_keys: &[public_key(&key)],
        };
        let signed = Signed {
            source_url: FEED_URL,
            bytes: &body,
            signature: &signature,
        };
        coordinator.check(
            &feed,
            Request::DownloadNow,
            signed,
            |raw| {
                assert_eq!(raw, body);
                Ok(release)
            },
            local,
        )
    }

    /// Build a real `IRIS-DELTA v1` `.delta.zip` combining `Copy`, 3-stream `Patch`, and `Replace`.
    fn build_real_delta_zip(
        dest: &Path,
        base_bin: &[u8],
        target_bin: &[u8],
        shared_asset: &[u8],
        new_asset: &[u8],
        corrupt_patch: bool,
    ) -> Digest {
        assert_eq!(base_bin.len(), target_bin.len());
        let diff: Vec<u8> = base_bin
            .iter()
            .zip(target_bin)
            .map(|(&old, &new)| new.wrapping_sub(old))
            .collect();
        let mut ctrl = Vec::with_capacity(16);
        ctrl.extend_from_slice(&0u32.to_le_bytes()); // extra_len = 0
        ctrl.extend_from_slice(&(target_bin.len() as u32).to_le_bytes()); // add_len
        ctrl.extend_from_slice(&0i64.to_le_bytes()); // seek_delta = 0

        let doc = DeltaManifestDoc {
            schema: DELTA_MANIFEST_SCHEMA,
            from_version: "0.0.66".into(),
            to_version: "0.0.67".into(),
            platform: "linux-x86_64".into(),
            root_dir: PACKAGE_ROOT_DIR.into(),
            entries: vec![
                DeltaEntry::Patch {
                    path: "bin/iris".into(),
                    base_sha256: hex_encode(&sha256(base_bin)),
                    target_sha256: hex_encode(&sha256(target_bin)),
                    target_size: target_bin.len() as u64,
                    mode: Some(0o755),
                    patch_id: "p0".into(),
                },
                DeltaEntry::Copy {
                    path: "share/unchanged.dat".into(),
                    sha256: hex_encode(&sha256(shared_asset)),
                    size: shared_asset.len() as u64,
                    mode: Some(0o644),
                },
                DeltaEntry::Replace {
                    path: "share/added.txt".into(),
                    sha256: hex_encode(&sha256(new_asset)),
                    size: new_asset.len() as u64,
                    mode: Some(0o644),
                    blob_id: "b0".into(),
                },
            ],
            deleted: Vec::new(),
        };
        let tree_hex = compute_canonical_tree_sha256(&doc).unwrap();
        let tree_digest = parse_hex_digest(&tree_hex).unwrap();

        let file = create_new_regular_file(dest).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("delta-manifest.json", opts).unwrap();
        zip.write_all(&serde_json::to_vec(&doc).unwrap()).unwrap();
        zip.start_file("patches/p0.ctrl", opts).unwrap();
        zip.write_all(&ctrl).unwrap();
        zip.start_file("patches/p0.diff", opts).unwrap();
        if corrupt_patch {
            let mut bad = diff;
            bad[0] ^= 0xFF;
            zip.write_all(&bad).unwrap();
        } else {
            zip.write_all(&diff).unwrap();
        }
        zip.start_file("patches/p0.extra", opts).unwrap();
        zip.write_all(b"").unwrap();
        zip.start_file("blobs/b0", opts).unwrap();
        zip.write_all(new_asset).unwrap();
        zip.finish().unwrap().sync_all().unwrap();
        tree_digest
    }

    #[test]
    fn delta_apply_succeeds_over_real_files_and_commits_paired_upgrade() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();

        let shared = vec![0x42u8; 4096];
        let v1_bin = vec![0x11u8; 2048];
        let mut v2_bin = v1_bin.clone();
        v2_bin[100..112].copy_from_slice(b"IRIS-NEXT-V2");
        let new_asset = b"release-v2-metadata";

        let p1 = local
            .seed_program(
                4,
                &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            )
            .unwrap();
        let d1 = local
            .seed_profile(10, 1, 1, &[("bookmarks.tsv", b"bookmark-1")])
            .unwrap();
        // Add excluded directories alongside `work/` to prove migration drops them.
        for excluded in EXCLUDED_PROFILE_DIRS {
            let dir = local.profile_generation(10, 1).join(excluded);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("ignored.bin"), b"never-copied").unwrap();
        }
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let downloads = root.join("downloads");
        fs::create_dir(&downloads).unwrap();
        let delta_zip = downloads.join("v4-to-v8.delta.zip");
        let full_zip = downloads.join("v8-full.zip");
        let v2_tree = build_real_delta_zip(&delta_zip, &v1_bin, &v2_bin, &shared, new_asset, false);
        // Make full ZIP larger than delta ZIP so transfer() selects the delta path.
        let mut padding = vec![0x7Au8; 16 * 1024];
        padding[..new_asset.len()].copy_from_slice(new_asset);
        // Keep full ZIP valid for v2 with identical canonical files by storing uncompressed.
        {
            let file = create_new_regular_file(&full_zip).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, body) in [
                ("app/bin/iris", v2_bin.as_slice()),
                ("app/share/unchanged.dat", shared.as_slice()),
                ("app/share/added.txt", new_asset.as_slice()),
            ] {
                zip.start_file(name, stored).unwrap();
                zip.write_all(body).unwrap();
            }
            zip.finish().unwrap().sync_all().unwrap();
        }
        assert!(fs::metadata(&delta_zip).unwrap().len() < fs::metadata(&full_zip).unwrap().len());

        let delta_url = FEED_URL.replace("feed.json", "v4-to-v8.delta.zip");
        let full_url = FEED_URL.replace("feed.json", "v8-full.zip");
        local.register_package(&delta_url, delta_zip.clone());
        local.register_package(&full_url, full_zip.clone());

        let mut coord = Coordinator::initialize(
            &local.control_dir(),
            host_target(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();
        let release = Release {
            target: host_target(),
            program: Program {
                sequence: 8,
                tree: v2_tree,
            },
            data_format: 2,
            full: file_package(&full_url, &full_zip),
            delta: Some(Delta {
                base: p1,
                package: file_package(&delta_url, &delta_zip),
            }),
        };
        let offer = sign_and_check(&mut coord, &mut local, release).unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        // Delta succeeded directly — full package was NEVER requested.
        assert_eq!(local.requests(), &[delta_url]);

        let committed = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(committed.program.sequence, 8);
        assert_eq!(committed.program.tree, v2_tree);
        assert_eq!(
            committed.data,
            Data {
                profile: 10,
                generation: 2,
                format: 2
            }
        );
        assert_eq!(
            fs::read(local.program_slot(8).join("bin/iris")).unwrap(),
            v2_bin
        );
        assert_eq!(
            fs::read(local.profile_generation(10, 2).join("work/bookmarks.tsv")).unwrap(),
            b"bookmark-1"
        );
        for excluded in EXCLUDED_PROFILE_DIRS {
            assert!(!local.profile_generation(10, 2).join(excluded).exists());
        }
        // Staging directory must have zero leftover residue.
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn corrupt_delta_and_changed_base_fall_back_to_full_while_trust_and_revocation_never_do() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();

        let shared = vec![0x33u8; 4096];
        let v1_bin = vec![0x22u8; 2048];
        let mut v2_bin = v1_bin.clone();
        v2_bin[0..8].copy_from_slice(b"V2-PATCH");
        let new_asset = b"v2-added";

        let p1 = local
            .seed_program(
                4,
                &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            )
            .unwrap();
        let d1 = local
            .seed_profile(10, 1, 1, &[("notes.md", b"keep-me")])
            .unwrap();
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let downloads = root.join("downloads");
        fs::create_dir(&downloads).unwrap();
        let bad_delta_zip = downloads.join("bad-delta.zip");
        let full_zip = downloads.join("v8-full.zip");
        let v2_tree =
            build_real_delta_zip(&bad_delta_zip, &v1_bin, &v2_bin, &shared, new_asset, true);
        {
            let file = create_new_regular_file(&full_zip).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, body) in [
                ("app/bin/iris", v2_bin.as_slice()),
                ("app/share/unchanged.dat", shared.as_slice()),
                ("app/share/added.txt", new_asset.as_slice()),
            ] {
                zip.start_file(name, stored).unwrap();
                zip.write_all(body).unwrap();
            }
            zip.finish().unwrap().sync_all().unwrap();
        }
        let delta_url = FEED_URL.replace("feed.json", "bad-delta.zip");
        let full_url = FEED_URL.replace("feed.json", "v8-full.zip");
        local.register_package(&delta_url, bad_delta_zip.clone());
        local.register_package(&full_url, full_zip.clone());

        let mut coord = Coordinator::initialize(
            &local.control_dir(),
            host_target(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();

        let make_release = || Release {
            target: host_target(),
            program: Program {
                sequence: 8,
                tree: v2_tree,
            },
            data_format: 2,
            full: file_package(&full_url, &full_zip),
            delta: Some(Delta {
                base: p1,
                package: file_package(&delta_url, &bad_delta_zip),
            }),
        };

        // 1. Failure::Trust during check_base MUST abort without falling back to full.
        local.set_platform_failure(Some(Failure::Trust));
        let offer = sign_and_check(&mut coord, &mut local, make_release()).unwrap();
        assert_eq!(coord.stage(offer, &mut local).err(), Some(Failure::Trust));
        assert!(local.requests().is_empty());
        local.set_platform_failure(None);

        // 2. Failure::ProgramRevoked on active base MUST abort without falling back to full.
        local.revoke_program(p1.tree);
        let offer = sign_and_check(&mut coord, &mut local, make_release()).unwrap();
        assert_eq!(
            coord.stage(offer, &mut local).err(),
            Some(Failure::ProgramRevoked)
        );
        assert!(local.requests().is_empty());
        local.revoked_programs.remove(&p1.tree);

        // 3. Corrupt delta (DamagedPackage) falls back to full ZIP -> atomic switch succeeds.
        let offer = sign_and_check(&mut coord, &mut local, make_release()).unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        assert_eq!(local.requests(), &[delta_url.clone(), full_url.clone()]);
        let committed = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(committed.program.sequence, 8);
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);

        // 4. Separate root: on-disk base modification (ChangedBase) also falls back cleanly to full.
        let tmp2 = TempDir::new().unwrap();
        let root2 = tmp2.path().canonicalize().unwrap();
        let mut local2 = LocalLauncher::new(&root2).unwrap();
        let p1_b = local2
            .seed_program(
                4,
                &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            )
            .unwrap();
        let d1_b = local2
            .seed_profile(10, 1, 1, &[("notes.md", b"keep-me")])
            .unwrap();
        let pair1_b = Pair {
            program: p1_b,
            data: d1_b,
        };
        local2.register_package(&delta_url, bad_delta_zip.clone());
        local2.register_package(&full_url, full_zip.clone());
        let mut coord2 = Coordinator::initialize(
            &local2.control_dir(),
            host_target(),
            Mode::Online,
            pair1_b,
            &mut local2,
        )
        .unwrap();
        // Modify base slot after initialization -> check_base sees ChangedBase and skips straight to full.
        fs::write(local2.program_slot(4).join("bin/iris"), b"drifted").unwrap();
        let offer2 = sign_and_check(&mut coord2, &mut local2, make_release()).unwrap();
        let _staged2 = coord2.stage(offer2, &mut local2).unwrap();
        assert_eq!(local2.requests(), &[full_url]);
        assert_eq!(fs::read_dir(local2.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn pre_commit_crash_in_prepared_and_trial_rolls_back_cleanly_with_zero_residue() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();

        let p1 = local.seed_program(4, &[("iris", b"v1-binary")]).unwrap();
        let d1 = local
            .seed_profile(10, 1, 1, &[("favorites.tsv", b"orig-fav")])
            .unwrap();
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let full_zip = root.join("v8-full.zip");
        LocalLauncher::build_full_zip(&full_zip, &[("iris", b"v2-binary")]).unwrap();
        let v2_tree = {
            let tmp_m = TempDir::new().unwrap();
            let dir = tmp_m.path().canonicalize().unwrap();
            fs::write(dir.join("iris"), b"v2-binary").unwrap();
            LocalLauncher::measure_program_tree(&dir).unwrap()
        };
        let full_url = FEED_URL.replace("feed.json", "v8-full.zip");
        local.register_package(&full_url, full_zip.clone());

        let target = host_target();
        let mut coord = Coordinator::initialize(
            &local.control_dir(),
            target.clone(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();
        let release = Release {
            target: target.clone(),
            program: Program {
                sequence: 8,
                tree: v2_tree,
            },
            data_format: 2,
            full: file_package(&full_url, &full_zip),
            delta: None,
        };
        let offer = sign_and_check(&mut coord, &mut local, release).unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();

        // Simulate crash/failure during Trial before commit.
        local.set_probe_failure(Some(Failure::Unhealthy));
        assert_eq!(
            coord.install(staged, READY, &mut local).err(),
            Some(Failure::Unhealthy)
        );
        drop(coord);

        // Read-only selector sees uncommitted Trial(8) while active pair remains 4.
        let sel = status::selector(
            &local.control_dir(),
            &target.channel,
            &target.install_type,
            &target.repository,
            Mode::Offline,
        )
        .unwrap();
        assert_eq!(sel.sequence, 4);
        assert_eq!(sel.data_format, 1);
        assert!(!sel.retained);
        assert_eq!(sel.phase, Phase::Trial(8));

        // Reopen & resume rolls back cleanly to exact pair1 and clears pending Trial.
        let mut reopened =
            Coordinator::open(&local.control_dir(), target.clone(), Mode::Online).unwrap();
        assert_eq!(reopened.resume(&mut local).unwrap(), Startup::Active(pair1));
        assert_eq!(
            fs::read(local.profile_generation(10, 1).join("work/favorites.tsv")).unwrap(),
            b"orig-fav"
        );
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
        drop(reopened);

        // Also verify pre-commit power loss at Phase::Prepared(8) rolls back identically.
        let mut journal = Journal::open(&local.control_dir(), target.clone()).unwrap();
        let mut state = journal.state().unwrap();
        state.pending = Some(Pending::Prepared(Pair {
            program: Program {
                sequence: 8,
                tree: v2_tree,
            },
            data: Data {
                profile: 10,
                generation: 2,
                format: 2,
            },
        }));
        journal.publish(state).unwrap();
        drop(journal);

        let prep = status::selector(
            &local.control_dir(),
            &target.channel,
            &target.install_type,
            &target.repository,
            Mode::Offline,
        )
        .unwrap();
        assert_eq!(prep.sequence, 4);
        assert!(!prep.retained);
        assert_eq!(prep.phase, Phase::Prepared(8));

        let mut after_prep =
            Coordinator::open(&local.control_dir(), target.clone(), Mode::Online).unwrap();
        assert_eq!(
            after_prep.resume(&mut local).unwrap(),
            Startup::Active(pair1)
        );
        drop(after_prep);

        let settled = status::selector(
            &local.control_dir(),
            &target.channel,
            &target.install_type,
            &target.repository,
            Mode::Offline,
        )
        .unwrap();
        assert_eq!(settled.phase, Phase::Selected);
        assert_eq!(settled.sequence, 4);
        assert!(!settled.retained);
    }

    #[test]
    fn post_commit_retained_refuses_downgrade_preserves_new_work_and_repairs_forward_only() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();

        let p1 = local.seed_program(4, &[("iris", b"v1-binary")]).unwrap();
        let d1 = local
            .seed_profile(10, 1, 1, &[("notes.md", b"v1-note")])
            .unwrap();
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let make_tree = |body: &[u8]| {
            let td = TempDir::new().unwrap();
            let dir = td.path().canonicalize().unwrap();
            fs::write(dir.join("iris"), body).unwrap();
            LocalLauncher::measure_program_tree(&dir).unwrap()
        };

        let v2_zip = root.join("v8-full.zip");
        LocalLauncher::build_full_zip(&v2_zip, &[("iris", b"v2-binary-later-revoked")]).unwrap();
        let v2_tree = make_tree(b"v2-binary-later-revoked");
        let v2_url = FEED_URL.replace("feed.json", "v8-full.zip");
        local.register_package(&v2_url, v2_zip.clone());

        let target = host_target();
        let mut coord = Coordinator::initialize(
            &local.control_dir(),
            target.clone(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();
        let offer_v2 = sign_and_check(
            &mut coord,
            &mut local,
            Release {
                target: target.clone(),
                program: Program {
                    sequence: 8,
                    tree: v2_tree,
                },
                data_format: 2,
                full: file_package(&v2_url, &v2_zip),
                delta: None,
            },
        )
        .unwrap();
        let staged_v2 = coord.stage(offer_v2, &mut local).unwrap();
        let pair2 = coord.install(staged_v2, READY, &mut local).unwrap();

        // User creates new post-commit work under g2.
        let post_commit_file = local
            .profile_generation(pair2.data.profile, pair2.data.generation)
            .join("work/post-upgrade-work.md");
        fs::write(&post_commit_file, b"important user work after v2 commit").unwrap();

        // Now v2 is withdrawn/revoked: resume MUST refuse silent downgrade and protect pair2.
        local.revoke_program(pair2.program.tree);
        assert_eq!(
            coord.resume(&mut local).unwrap(),
            Startup::Repair {
                protected: pair2,
                retained: Some(pair1),
                reason: Failure::ProgramRevoked,
            }
        );
        assert_eq!(
            fs::read(&post_commit_file).unwrap(),
            b"important user work after v2 commit"
        );

        // Prepare v3 forward repair (with BOTH full and smaller delta to prove repair ignores delta).
        let v3_zip = root.join("v12-repair.zip");
        LocalLauncher::build_full_zip(&v3_zip, &[("iris", b"v3-repaired-binary-full-payload")])
            .unwrap();
        let v3_tree = make_tree(b"v3-repaired-binary-full-payload");
        let v3_delta = root.join("v8-to-v12.delta.zip");
        fs::write(&v3_delta, b"tiny").unwrap();
        let v3_full_url = FEED_URL.replace("feed.json", "v12-repair.zip");
        let v3_delta_url = FEED_URL.replace("feed.json", "v8-to-v12.delta.zip");
        local.register_package(&v3_full_url, v3_zip.clone());
        local.register_package(&v3_delta_url, v3_delta.clone());

        let make_repair_release = || Release {
            target: target.clone(),
            program: Program {
                sequence: 12,
                tree: v3_tree,
            },
            data_format: 3,
            full: file_package(&v3_full_url, &v3_zip),
            delta: Some(Delta {
                base: pair2.program,
                package: file_package(&v3_delta_url, &v3_delta),
            }),
        };

        // Without independent authorize_repair_source(pair2), install MUST fail with Failure::Trust.
        local.clear_requests();
        let offer_unauth = sign_and_check(&mut coord, &mut local, make_repair_release()).unwrap();
        let staged_unauth = coord.stage_repair(pair2, offer_unauth, &mut local).unwrap();
        assert_eq!(local.requests(), std::slice::from_ref(&v3_full_url));
        assert_eq!(
            coord.install(staged_unauth, READY, &mut local).err(),
            Some(Failure::Trust)
        );
        // Post-commit user work remains completely intact.
        assert_eq!(
            fs::read(&post_commit_file).unwrap(),
            b"important user work after v2 commit"
        );

        // With explicit repair-source authorization, forward-only repair migrates new user work to g3.
        local.approve_repair_source(pair2);
        local.clear_requests();
        let offer_v3 = sign_and_check(&mut coord, &mut local, make_repair_release()).unwrap();
        let staged_v3 = coord.stage_repair(pair2, offer_v3, &mut local).unwrap();
        // Forward repair MUST use only the full signed package, never the delta.
        assert_eq!(local.requests(), &[v3_full_url]);
        let pair3 = coord.install(staged_v3, READY, &mut local).unwrap();
        assert_eq!(pair3.program.sequence, 12);
        assert_eq!(
            pair3.data,
            Data {
                profile: 10,
                generation: 3,
                format: 3
            }
        );
        assert_eq!(
            fs::read(
                local
                    .profile_generation(10, 3)
                    .join("work/post-upgrade-work.md")
            )
            .unwrap(),
            b"important user work after v2 commit"
        );
        assert_eq!(
            fs::read(local.profile_generation(10, 3).join("work/notes.md")).unwrap(),
            b"v1-note"
        );
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn optional_extension_failure_disables_extension_and_completes_upgrade() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();

        let p1 = local.seed_program(1, &[("iris", b"v1")]).unwrap();
        let d1 = local.seed_profile(1, 1, 1, &[("work.txt", b"ok")]).unwrap();
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let full_zip = root.join("v2-full.zip");
        LocalLauncher::build_full_zip(&full_zip, &[("iris", b"v2")]).unwrap();
        let v2_tree = {
            let td = TempDir::new().unwrap();
            let dir = td.path().canonicalize().unwrap();
            fs::write(dir.join("iris"), b"v2").unwrap();
            LocalLauncher::measure_program_tree(&dir).unwrap()
        };
        let full_url = FEED_URL.replace("feed.json", "v2-full.zip");
        local.register_package(&full_url, full_zip.clone());

        let mut coord = Coordinator::initialize(
            &local.control_dir(),
            host_target(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();
        let offer = sign_and_check(
            &mut coord,
            &mut local,
            Release {
                target: host_target(),
                program: Program {
                    sequence: 2,
                    tree: v2_tree,
                },
                data_format: 1,
                full: file_package(&full_url, &full_zip),
                delta: None,
            },
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        local.fail_optional_extension_once();
        let committed = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(committed.program.sequence, 2);
        assert!(local.extension_disabled());
    }
}
