//! Filesystem-backed staged swapper and paired recovery launcher (`M5-1c`, `M5-1j`).
//!
//! Owns isolated on-disk program slots (`programs/slot-<seq>/`), profile
//! generations (`profiles/p<profile>/g<gen>/`), and RAII-cleaned staging trees
//! (`staging/`). Reconstructs `IRIS-DELTA v1` updates via `crate::delta`, falls
//! back to the manifest's signed full archive ONLY on `ChangedBase` or
//! `DamagedPackage` (never on `Trust` or `ProgramRevoked`), refuses post-commit
//! downgrades when `retained = true`, and supports forward-only `stage_repair`.

mod export;
mod publish;
mod withdrawals;
mod work;

use super::engine::{
    Authorization, Data, Digest, Failure, Health, Launcher, Package, Pair, Program, Result,
};
use super::journal::checked_root;
use super::status::{self, TargetPackageFormat};
use super::{Mode, Target, packages::Artifacts};
use crate::apply::MAX_ARCHIVE_BYTES;
use crate::delta::{
    DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, DeltaReconstructExpectation,
    check_no_file_or_symlink_ancestors, compute_dir_canonical_tree_sha256,
    ensure_no_symlink_ancestors, fold_rel_path_key, hex_encode, read_chunk_cancellable,
    reconstruct_from_delta_zip_with_cancel,
};
use crate::{
    MAX_EXTRACTED_BYTES, MAX_ZIP_ENTRIES, StageError, create_new_regular_file,
    validate_relative_zip_path,
};
pub use export::WorkExport;
use iris_base::{
    bounded_json,
    fs_util::{self, new_file::NewFile},
    rt::CancelToken,
};
use publish::publish;
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
use withdrawals::Withdrawals;
use work::Snapshot;

const DELTA_MANIFEST_LIMIT: usize = 4 * 1024 * 1024;
const INSTALL_POLICY_LIMIT: usize = 64 * 1024;
const PROFILE_FORMAT_LIMIT: usize = 64;
const APPIMAGE_HEADER_BYTES: usize = 64;
const SQUASHFS_SUPERBLOCK_BYTES: usize = 96;
const MIN_APPIMAGE_BYTES: u64 = (APPIMAGE_HEADER_BYTES + SQUASHFS_SUPERBLOCK_BYTES) as u64;

#[cfg(test)]
const EXCLUDED_PROFILE_DIRS: [&str; 4] = ["cache", "models", "media", "grants"];

struct StagingGuard {
    dir: PathBuf,
    identity: File,
}

fn private_directory(path: &Path) -> Result<()> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}

fn nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Failure::Trust)?;
    Ok(hex_encode(&bytes))
}

fn check_space(root: &Path, bytes: u64) -> Result<()> {
    checked_root(root)?;
    let reserved = root.join(format!(".input-{}", nonce()?));
    NewFile::selected(&reserved)?.check_space(bytes)?;
    Ok(())
}

impl StagingGuard {
    fn create(staging_root: &Path, label: &str) -> Result<Self> {
        checked_root(staging_root)?;
        // An interrupted process leaves its private scratch tree behind.
        // Never reuse or clean someone else's unpublished files on retry.
        let dir = staging_root.join(format!("{label}-{}", nonce()?));
        private_directory(&dir)?;
        let identity = fs_util::open_directory(&dir)?;
        Ok(Self { dir, identity })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if checked_root(&self.dir).is_ok()
            && fs_util::open_directory(&self.dir)
                .and_then(|live| fs_util::same_directory(&self.identity, &live))
                .unwrap_or(false)
        {
            let _ = fs::remove_dir_all(&self.dir);
        }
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
    fs_util::open_directory(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Reconstructed patch files and nested directory entries must reach storage
/// before the selector can ever refer to this program generation.
fn sync_tree(root: &Path) -> Result<()> {
    let mut dirs = vec![root.to_path_buf()];
    let mut index = 0;
    while index < dirs.len() {
        checked_root(&dirs[index])?;
        for entry in fs::read_dir(&dirs[index])? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if fs_util::is_symlink_or_reparse(&meta) {
                return Err(Failure::DamagedPackage);
            }
            if meta.is_dir() {
                dirs.push(path);
            } else {
                let file = fs_util::open_regular_file(&path)?.ok_or(Failure::DamagedPackage)?;
                if !fs_util::has_single_link(&file)? {
                    return Err(Failure::DamagedPackage);
                }
                // Windows FlushFileBuffers needs a write handle. Never open a
                // reparse target for writing or truncate an existing file.
                #[cfg(windows)]
                let file = {
                    use std::os::windows::fs::OpenOptionsExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
                    let writer = File::options()
                        .write(true)
                        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                        .open(&path)?;
                    if !fs_util::same_file(&file, &writer)? {
                        return Err(Failure::DamagedPackage);
                    }
                    writer
                };
                file.sync_all()?;
            }
        }
        index += 1;
    }
    for dir in dirs.iter().rev() {
        sync_dir(dir)?;
    }
    Ok(())
}

fn write_zip_entries(
    dest: &Path,
    method: zip::CompressionMethod,
    entries: &[(&str, &[u8])],
) -> Result<()> {
    let mut zip = zip::ZipWriter::new(create_new_regular_file(dest)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(method);
    for (name, body) in entries {
        zip.start_file(*name, opts)
            .map_err(|_| Failure::DamagedPackage)?;
        zip.write_all(body)?;
    }
    zip.finish()
        .map_err(|_| Failure::DamagedPackage)?
        .sync_all()?;
    Ok(())
}

fn write_regular_files(root: &Path, files: &[(&str, &[u8])], invalid: Failure) -> Result<()> {
    for (raw_rel, body) in files {
        let rel = validate_relative_zip_path(raw_rel).map_err(|_| invalid)?;
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = create_new_regular_file(&dest)?;
        file.write_all(body)?;
        file.sync_all()?;
    }
    Ok(())
}

fn write_format_file(dir: &Path, format: u32) -> Result<()> {
    let mut fmt_file = create_new_regular_file(&dir.join("format.txt"))?;
    fmt_file.write_all(format.to_string().as_bytes())?;
    fmt_file.sync_all()?;
    Ok(())
}

fn extract_full_zip_app(
    input: &mut File,
    destination_root: &Path,
    expected_root_dir: &str,
) -> Result<PathBuf> {
    input.rewind()?;
    let mut archive = zip::ZipArchive::new(input).map_err(|_| Failure::DamagedPackage)?;
    if archive.is_empty() || archive.len() > MAX_ZIP_ENTRIES {
        return Err(Failure::DamagedPackage);
    }
    let mut file_keys = HashSet::with_capacity(archive.len());
    let mut all_paths = Vec::with_capacity(archive.len());
    let mut file_entries = Vec::with_capacity(archive.len());
    let mut declared_total = 0u64;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(|_| Failure::DamagedPackage)?;
        if entry.is_symlink() {
            return Err(Failure::DamagedPackage);
        }
        let raw_name = entry.name().map_err(|_| Failure::DamagedPackage)?;
        let trimmed = if entry.is_dir() {
            raw_name.trim_end_matches('/')
        } else {
            &raw_name
        };
        if trimmed.is_empty() {
            continue;
        }
        let rel = validate_relative_zip_path(trimmed).map_err(|_| Failure::DamagedPackage)?;
        let mut comps = rel.components();
        if comps.next().and_then(|c| c.as_os_str().to_str()) != Some(expected_root_dir) {
            return Err(Failure::DamagedPackage);
        }
        if !entry.is_dir() {
            let sub_rel = comps.as_path().to_path_buf();
            if sub_rel.as_os_str().is_empty() {
                return Err(Failure::DamagedPackage);
            }
            declared_total = declared_total.saturating_add(entry.size());
            if declared_total > MAX_EXTRACTED_BYTES || !file_keys.insert(fold_rel_path_key(&rel)) {
                return Err(Failure::DamagedPackage);
            }
            file_entries.push((idx, sub_rel));
        }
        all_paths.push(rel);
    }
    if file_entries.is_empty() {
        return Err(Failure::DamagedPackage);
    }
    check_no_file_or_symlink_ancestors(&all_paths, &HashMap::new(), &file_keys)
        .map_err(|_| Failure::DamagedPackage)?;
    check_space(destination_root, declared_total)?;

    let mut written_total: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    let never = CancelToken::new();
    let app_root = destination_root.join(expected_root_dir);
    fs::create_dir_all(&app_root)?;

    for (idx, sub_rel) in file_entries {
        let mut entry = archive.by_index(idx).map_err(|_| Failure::DamagedPackage)?;
        let expected_bytes = entry.size();
        let before = written_total;
        ensure_no_symlink_ancestors(&app_root, &sub_rel).map_err(|_| Failure::DamagedPackage)?;
        let dest = app_root.join(&sub_rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = create_new_regular_file(&dest)?;
        let res: Result<()> = (|| {
            loop {
                let n = read_chunk_cancellable(&mut entry, &mut buf, &never)
                    .map_err(|_| Failure::DamagedPackage)?;
                if n == 0 {
                    break;
                }
                written_total = written_total.saturating_add(n as u64);
                if written_total - before > expected_bytes || written_total > MAX_EXTRACTED_BYTES {
                    return Err(Failure::DamagedPackage);
                }
                out.write_all(&buf[..n])?;
            }
            if written_total - before != expected_bytes {
                return Err(Failure::DamagedPackage);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if entry.unix_mode().is_some_and(|m| m & 0o111 != 0) {
                    0o700
                } else {
                    0o600
                };
                out.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            Ok(())
        })();
        drop(out);
        if let Err(err) = res {
            let _ = fs::remove_file(&dest);
            return Err(err);
        }
    }
    Ok(app_root)
}

/// Validates the ELF64 x86_64 Type-2 AppImage header (`scripts/release/next_install.py`).
fn validate_type2_appimage_header(header: &[u8; APPIMAGE_HEADER_BYTES]) -> bool {
    let e_type = u16::from_le_bytes([header[16], header[17]]);
    let e_machine = u16::from_le_bytes([header[18], header[19]]);
    let e_version = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    &header[0..7] == b"\x7fELF\x02\x01\x01"
        && &header[8..11] == b"AI\x02"
        && matches!(e_type, 2 | 3)
        && e_machine == 62
        && e_version == 1
}

/// Stages and structurally validates a Linux x86_64 Type-2 AppImage into a private slot
/// directory as `<filename>` (matching `next_install.py::inspect_container`).
fn stage_full_appimage(
    input: &mut File,
    destination_root: &Path,
    filename: &str,
) -> Result<PathBuf> {
    let rel = validate_relative_zip_path(filename).map_err(|_| Failure::DamagedPackage)?;
    if rel.components().count() != 1 {
        return Err(Failure::DamagedPackage);
    }
    let meta = input.metadata()?;
    let size = meta.len();
    if !meta.is_file() || !(MIN_APPIMAGE_BYTES..=MAX_ARCHIVE_BYTES).contains(&size) {
        return Err(Failure::DamagedPackage);
    }
    check_space(destination_root, size)?;
    input.rewind()?;

    let dest = destination_root.join(&rel);
    let mut out = create_new_regular_file(&dest)?;
    let res: Result<()> = (|| {
        let mut header = [0u8; APPIMAGE_HEADER_BYTES];
        let mut header_len = 0usize;
        let mut header_checked = false;
        let mut found_squashfs = false;
        let mut written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut scan_buf = Vec::with_capacity(64 * 1024 + SQUASHFS_SUPERBLOCK_BYTES);
        let never = CancelToken::new();

        loop {
            let n = read_chunk_cancellable(input, &mut buf, &never)
                .map_err(|_| Failure::DamagedPackage)?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            let written_before = written;
            written = written.saturating_add(n as u64);
            if written > size || written > MAX_ARCHIVE_BYTES {
                return Err(Failure::DamagedPackage);
            }
            if header_len < APPIMAGE_HEADER_BYTES {
                let take = (APPIMAGE_HEADER_BYTES - header_len).min(n);
                header[header_len..header_len + take].copy_from_slice(&chunk[..take]);
                header_len += take;
                if header_len == APPIMAGE_HEADER_BYTES {
                    if !validate_type2_appimage_header(&header) {
                        return Err(Failure::DamagedPackage);
                    }
                    header_checked = true;
                }
            }
            if !found_squashfs {
                let tail_len = scan_buf.len();
                scan_buf.extend_from_slice(chunk);
                let mut pos = 0usize;
                while pos + SQUASHFS_SUPERBLOCK_BYTES <= scan_buf.len() {
                    if &scan_buf[pos..pos + 4] == b"hsqs" {
                        let offset = (written_before - tail_len as u64) + pos as u64;
                        let major = u16::from_le_bytes([scan_buf[pos + 28], scan_buf[pos + 29]]);
                        let minor = u16::from_le_bytes([scan_buf[pos + 30], scan_buf[pos + 31]]);
                        let used = u64::from_le_bytes(
                            scan_buf[pos + 40..pos + 48]
                                .try_into()
                                .map_err(|_| Failure::DamagedPackage)?,
                        );
                        if offset >= APPIMAGE_HEADER_BYTES as u64
                            && (major, minor) == (4, 0)
                            && (SQUASHFS_SUPERBLOCK_BYTES as u64..=size - offset).contains(&used)
                        {
                            found_squashfs = true;
                            break;
                        }
                    }
                    pos += 1;
                }
                if !found_squashfs {
                    let keep = scan_buf.len().min(SQUASHFS_SUPERBLOCK_BYTES - 1);
                    let drop_len = scan_buf.len() - keep;
                    scan_buf.drain(..drop_len);
                } else {
                    scan_buf.clear();
                }
            }
            out.write_all(chunk)?;
        }

        if written != size || !header_checked || !found_squashfs {
            return Err(Failure::DamagedPackage);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    })();
    drop(out);
    if let Err(err) = res {
        let _ = fs::remove_file(&dest);
        return Err(err);
    }
    Ok(destination_root.to_path_buf())
}

/// Reads the installed base slot's embedded `next-install.json` version when present
/// so delta manifests cannot claim an arbitrary `from_version` on real Next installs.
fn installed_slot_version(slot_dir: &Path, compliance_rel: &str) -> Result<Option<String>> {
    let policy_rel = Path::new(compliance_rel).join("next-install.json");
    ensure_no_symlink_ancestors(slot_dir, &policy_rel).map_err(|_| Failure::DamagedPackage)?;
    let policy_path = slot_dir.join(policy_rel);
    let Some(bytes) = fs_util::read_regular_file_bounded(&policy_path, INSTALL_POLICY_LIMIT)?
    else {
        return Ok(None);
    };
    let doc: serde_json::Value =
        bounded_json::decode(&bytes, INSTALL_POLICY_LIMIT).map_err(|_| Failure::DamagedPackage)?;
    let version = doc["version"].as_str().ok_or(Failure::DamagedPackage)?;
    let parsed = crate::parse_semver(version).ok_or(Failure::DamagedPackage)?;
    if parsed.to_string() != version {
        return Err(Failure::DamagedPackage);
    }
    Ok(Some(version.to_owned()))
}

/// A filesystem digest alone cannot vouch for a device, a platform signature
/// or a usable window. These live checks belong to the trusted local host.
/// Do not populate them from metadata, a previous run or a profile backup.
pub struct HostChecks {
    pub authorize: Box<dyn FnMut(Program) -> Result<()>>,
    pub verify_platform: Box<dyn FnMut(Program) -> Result<()>>,
    pub authorize_repair: Box<dyn FnMut(Pair) -> Result<()>>,
    pub probe: Box<dyn FnMut(Pair) -> Result<Health>>,
    pub disable_failed_extension: Box<dyn FnMut() -> Result<()>>,
}

/// Concrete filesystem-backed Next launcher and artifact store. Opening a
/// root enables local inspection only, never execution or a trial commit.
pub struct LocalLauncher {
    root: PathBuf,
    target: Target,
    control: PathBuf,
    programs: PathBuf,
    staging: PathBuf,
    profiles: PathBuf,
    packages: BTreeMap<String, PathBuf>,
    withdrawals: Withdrawals,
    checks: Option<HostChecks>,
    #[cfg(test)]
    requests: Vec<String>,
}

impl LocalLauncher {
    /// Provision only a new, empty private Next storage root. Never repair
    /// a partially restored installation by reinitializing missing records.
    pub fn new(root: &Path, target: &Target) -> Result<Self> {
        target.check(Mode::Offline)?;
        checked_root(root)?;
        if fs::read_dir(root)?.next().transpose()?.is_some() {
            return Err(Failure::InvalidRecord);
        }
        for name in [
            "installations",
            "profiles",
            "security",
            "security/revocations",
        ] {
            private_directory(&root.join(name))?;
        }
        let installation = root.join("installations").join(&target.install_type);
        private_directory(&installation)?;
        for child in ["control", "programs", "staging"] {
            private_directory(&installation.join(child))?;
        }
        Withdrawals::create(&root.join("security"))?;
        sync_dir(&installation)?;
        sync_dir(&root.join("installations"))?;
        sync_dir(root)?;
        Self::open(root, target)
    }

    /// Reopening is read-only. All subsequent decisions recheck withdrawals
    /// on disk. Repair-source consent is intentionally never persisted.
    pub fn open(root: &Path, target: &Target) -> Result<Self> {
        let launcher = Self::open_work(root, target)?;
        checked_root(&launcher.programs)?;
        checked_root(&launcher.staging)?;
        Ok(launcher)
    }

    // A removed program or abandoned installation must not prevent offline
    // rescue. This partial view is private and cannot authorize execution.
    fn open_work(root: &Path, target: &Target) -> Result<Self> {
        target.check(Mode::Offline)?;
        // Same storage layout as next_install_layout.locations. Generations
        // and withdrawals stay outside replaceable installation files.
        let installation = root.join("installations").join(&target.install_type);
        let control = installation.join("control");
        let programs = installation.join("programs");
        let staging = installation.join("staging");
        let profiles = root.join("profiles");
        checked_root(&control)?;
        checked_root(&profiles)?;
        Ok(Self {
            root: root.to_path_buf(),
            target: target.clone(),
            control,
            programs,
            staging,
            profiles,
            packages: BTreeMap::new(),
            withdrawals: Withdrawals::open(&root.join("security"))?,
            checks: None,
            #[cfg(test)]
            requests: Vec::new(),
        })
    }

    pub fn target(&self) -> &Target {
        &self.target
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
        self.profiles.join(format!("p{profile}/g{generation}"))
    }
    pub fn register_package(&mut self, url: impl Into<String>, path: PathBuf) {
        self.packages.insert(url.into(), path);
    }
    pub fn revoke_program(&mut self, tree: Digest) -> Result<()> {
        self.withdrawals.revoke(tree)
    }
    pub fn bind_host(&mut self, checks: HostChecks) {
        self.checks = Some(checks);
    }
    fn checks(&mut self) -> Result<&mut HostChecks> {
        self.checks.as_mut().ok_or(Failure::Trust)
    }
    #[cfg(test)]
    fn requests(&self) -> &[String] {
        &self.requests
    }
    #[cfg(test)]
    fn clear_requests(&mut self) {
        self.requests.clear();
    }

    /// Measure the recursive regular-file canonical SHA-256 of a program directory.
    pub fn measure_program_tree(dir: &Path) -> Result<Digest> {
        checked_root(dir)?;
        parse_hex_digest(
            &compute_dir_canonical_tree_sha256(dir).map_err(|_| Failure::DamagedPackage)?,
        )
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
        let staged = guard.path().join("program");
        fs::create_dir(&staged)?;
        write_regular_files(&staged, files, Failure::DamagedPackage)?;
        let tree = Self::measure_program_tree(&staged)?;
        sync_tree(&staged)?;
        publish(&staged, &slot)?;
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
        checked_root(&self.profiles)?;
        if !profile_root.try_exists()? {
            private_directory(&profile_root)?;
            sync_dir(&self.profiles)?;
        }
        checked_root(&profile_root)?;
        let gen_dir = self.profile_generation(profile, generation);
        if gen_dir.exists() {
            return Err(Failure::Replay);
        }
        let guard = StagingGuard::create(&self.staging, "seed-profile")?;
        let staged = guard.path().join("generation");
        private_directory(&staged)?;
        let work_dir = staged.join("work");
        private_directory(&work_dir)?;
        write_regular_files(&work_dir, work_files, Failure::BadProfile)?;
        write_format_file(&staged, format)?;
        sync_tree(&staged)?;
        publish(&staged, &gen_dir)?;
        Ok(Data {
            profile,
            generation,
            format,
        })
    }

    /// Create a regular ZIP archive rooted at the pinned target's canonical Next
    /// directory (`Iris Next/`, `Iris Next.app/`, etc.) for full-package staging.
    pub fn build_full_zip(target: &Target, dest: &Path, files: &[(&str, &[u8])]) -> Result<()> {
        let TargetPackageFormat::ZipTree { root_dir, .. } = status::target_package_format(target)?
        else {
            return Err(Failure::Disabled);
        };
        let mut owned = Vec::with_capacity(files.len());
        for (raw_rel, body) in files {
            let rel = validate_relative_zip_path(raw_rel).map_err(|_| Failure::DamagedPackage)?;
            let mut parts = vec![root_dir.as_str()];
            for comp in rel.components() {
                parts.push(comp.as_os_str().to_str().ok_or(Failure::DamagedPackage)?);
            }
            owned.push((parts.join("/"), *body));
        }
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), *b)).collect();
        write_zip_entries(dest, zip::CompressionMethod::Deflated, &refs)
    }

    /// Measure a regular package file on disk and construct its verified `Package` descriptor.
    pub fn file_package(url: impl Into<String>, path: &Path) -> Result<Package> {
        if let Some(parent) = path.parent() {
            checked_root(parent)?;
        }
        let mut file = fs_util::open_regular_file(path)?.ok_or(Failure::DamagedPackage)?;
        let size = file.metadata()?.len();
        let (_, sha256) = super::packages::hash_file(&mut file, size, || Ok(()))?;
        Ok(Package {
            url: url.into(),
            size,
            sha256,
        })
    }

    fn validate_profile(&self, data: Data) -> Result<()> {
        let gen_dir = self.profile_generation(data.profile, data.generation);
        checked_root(&gen_dir)?;
        let work_dir = gen_dir.join("work");
        checked_root(&work_dir)?;
        let (fmt_bytes, _) =
            fs_util::read_stamped_file_bounded(&gen_dir.join("format.txt"), PROFILE_FORMAT_LIMIT)?
                .ok_or(Failure::BadProfile)?;
        if fmt_bytes != data.format.to_string().as_bytes() {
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
        sync_tree(staged_app)?;
        publish(staged_app, &slot)?;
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
        (self.checks()?.authorize)(target)?;
        self.withdrawals.check(target.tree)
    }
}

impl Artifacts for LocalLauncher {
    fn reserve(&mut self, _target: Program, _format: u32, package_bytes: u64) -> Result<()> {
        self.root_checked()?;
        check_space(&self.staging, package_bytes)
    }

    fn check_base(&mut self, expected: Program) -> Result<()> {
        self.authorize(expected)?;
        let slot = self.program_slot(expected.sequence);
        if !slot.is_dir() {
            return Err(Failure::ChangedBase);
        }
        // Only base bytes may be repaired by fetching the signed full
        // package. Signature errors never become a recoverable delta error.
        (self.checks()?.verify_platform)(expected).map_err(|_| Failure::Trust)?;
        let actual = Self::measure_program_tree(&slot).map_err(|_| Failure::ChangedBase)?;
        if actual != expected.tree {
            return Err(Failure::ChangedBase);
        }
        Ok(())
    }

    fn package(&mut self, package: &Package) -> Result<File> {
        #[cfg(test)]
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
        let format = status::target_package_format(&self.target)?;
        let guard = StagingGuard::create(&self.staging, &format!("rebuild-{}", target.sequence))?;

        let staged_app = match (format, base) {
            (
                TargetPackageFormat::ZipTree {
                    root_dir,
                    platform_slug,
                    compliance_rel,
                },
                Some(base_program),
            ) => {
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
                let copied = io::copy(&mut input.take(MAX_ARCHIVE_BYTES + 1), &mut copy_file)?;
                if copied > MAX_ARCHIVE_BYTES {
                    return Err(Failure::DamagedPackage);
                }
                copy_file.sync_all()?;
                drop(copy_file);

                let doc = {
                    let df = fs_util::open_regular_file(&staged_delta)?
                        .ok_or(Failure::DamagedPackage)?;
                    let mut z = zip::ZipArchive::new(df).map_err(|_| Failure::DamagedPackage)?;
                    let mut buf = [0u8; 64 * 1024];
                    let raw = crate::delta::read_zip_entry_bounded(
                        &mut z,
                        "delta-manifest.json",
                        DELTA_MANIFEST_LIMIT as u64,
                        &mut buf,
                        &CancelToken::new(),
                    )
                    .map_err(|_| Failure::DamagedPackage)?;
                    let doc: DeltaManifestDoc = bounded_json::decode(&raw, DELTA_MANIFEST_LIMIT)
                        .map_err(|_| Failure::DamagedPackage)?;
                    let from_ver = crate::parse_semver(&doc.from_version)
                        .filter(|v| v.to_string() == doc.from_version)
                        .ok_or(Failure::DamagedPackage)?;
                    let to_ver = crate::parse_semver(&doc.to_version)
                        .filter(|v| v.to_string() == doc.to_version)
                        .ok_or(Failure::DamagedPackage)?;
                    if doc.schema != DELTA_MANIFEST_SCHEMA
                        || doc.root_dir != root_dir
                        || doc.platform != platform_slug
                        || to_ver <= from_ver
                    {
                        return Err(Failure::DamagedPackage);
                    }
                    if let Some(installed_ver) = installed_slot_version(&base_dir, compliance_rel)?
                        && doc.from_version != installed_ver
                    {
                        return Err(Failure::DamagedPackage);
                    }
                    let mut total = 0u64;
                    for entry in &doc.entries {
                        let size = match entry {
                            DeltaEntry::Copy { size, .. } | DeltaEntry::Replace { size, .. } => {
                                *size
                            }
                            DeltaEntry::Patch { target_size, .. } => *target_size,
                            DeltaEntry::Symlink { .. } => return Err(Failure::DamagedPackage),
                        };
                        total = total
                            .checked_add(size)
                            .filter(|n| *n <= MAX_EXTRACTED_BYTES)
                            .ok_or(Failure::DamagedPackage)?;
                    }
                    check_space(guard.path(), total)?;
                    doc
                };

                let expected_hex = hex_encode(&target.tree);
                let out_root = guard.path().join("reconstructed");
                fs::create_dir(&out_root)?;
                let expectation = DeltaReconstructExpectation {
                    from_version: &doc.from_version,
                    to_version: &doc.to_version,
                    platform: &platform_slug,
                    root_dir: &root_dir,
                    target_tree_sha256: &expected_hex,
                };
                if let Err(err) = reconstruct_from_delta_zip_with_cancel(
                    &staged_delta,
                    &base_dir,
                    &out_root,
                    &expectation,
                    &CancelToken::new(),
                ) {
                    if let Some(error) = err.downcast_ref::<io::Error>()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::StorageFull
                                | io::ErrorKind::QuotaExceeded
                                | io::ErrorKind::PermissionDenied
                                | io::ErrorKind::ReadOnlyFilesystem
                                | io::ErrorKind::FileTooLarge
                        )
                    {
                        return Err(Failure::from(io::Error::from(error.kind())));
                    }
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
                out_root.join(&root_dir)
            }
            (TargetPackageFormat::ZipTree { root_dir, .. }, None) => {
                let extracted_root = guard.path().join("extracted");
                fs::create_dir(&extracted_root)?;
                extract_full_zip_app(input, &extracted_root, &root_dir)?
            }
            (TargetPackageFormat::LinuxAppImage { .. }, Some(_)) => {
                // Linux AppImage deliveries ship signed Type-2 AppImage binaries rather than
                // ZIP-tree deltas; fail with DamagedPackage so Offer::stage falls back to the
                // signed full AppImage package.
                return Err(Failure::DamagedPackage);
            }
            (TargetPackageFormat::LinuxAppImage { filename }, None) => {
                let staged_root = guard.path().join("appimage");
                fs::create_dir(&staged_root)?;
                stage_full_appimage(input, &staged_root, &filename)?
            }
        };

        self.publish_program_slot(&staged_app, target)
    }

    fn verify_platform(&mut self, target: Program) -> Result<()> {
        let slot = self.program_slot(target.sequence);
        let actual = Self::measure_program_tree(&slot)?;
        if actual != target.tree {
            return Err(Failure::DamagedPackage);
        }
        (self.checks()?.verify_platform)(target).map_err(|_| Failure::Trust)
    }
}

impl Launcher for LocalLauncher {
    fn validate(&mut self, pair: Pair) -> Result<()> {
        self.root_checked()?;
        self.verify_platform(pair.program)?;
        self.validate_profile(pair.data)
    }

    fn authorize_repair_source(&mut self, protected: Pair) -> Result<()> {
        (self.checks()?.authorize_repair)(protected)?;
        self.validate_profile(protected.data)
    }

    fn migrate_copy(&mut self, source: Data, target_format: u32) -> Result<u64> {
        self.root_checked()?;
        if target_format <= source.format {
            return Err(Failure::BadProfile);
        }
        self.validate_profile(source)?;
        let next_gen = self.next_profile_generation(source.profile)?;
        let guard = StagingGuard::create(&self.staging, &format!("profile-{}", source.profile))?;
        let staged = guard.path().join(format!("g{next_gen}"));
        private_directory(&staged)?;

        // Copy only user work into the fresh generation; explicitly exclude
        // cache, models, media, and authority/grant snapshots.
        let work = self
            .profile_generation(source.profile, source.generation)
            .join("work");
        let snapshot = Snapshot::capture(&work)?;
        snapshot.copy(&work, &staged.join("work"))?;
        // Closes `format.txt` handle before renaming `staged` (required by Windows MoveFileExW).
        write_format_file(&staged, target_format)?;
        sync_dir(&staged)?;

        let dest = self.profile_generation(source.profile, next_gen);
        if dest.exists() {
            return Err(Failure::Replay);
        }
        self.validate_profile(source)?;
        snapshot.verify(&work)?;
        publish(&staged, &dest)?;
        Ok(next_gen)
    }

    fn validate_migration(&mut self, source: Data, candidate: Data) -> Result<()> {
        self.validate_profile(source)?;
        self.validate_profile(candidate)?;
        let original = self
            .profile_generation(source.profile, source.generation)
            .join("work");
        let copy = self
            .profile_generation(candidate.profile, candidate.generation)
            .join("work");
        Snapshot::capture(&original)?.verify_copy(&original, &copy)
    }

    fn probe(&mut self, candidate: Pair) -> Result<Health> {
        self.validate(candidate)?;
        // Rollback-only writeability probe on the candidate profile directory:
        // proves read-write health without mutating any user work file.
        let gen_dir = self.profile_generation(candidate.data.profile, candidate.data.generation);
        let scratch = StagingGuard::create(&gen_dir, ".probe")?;
        let probe_file = scratch.path().join("txn");
        let mut file = create_new_regular_file(&probe_file)?;
        file.write_all(b"probe")?;
        file.sync_all()?;
        drop(file);
        fs::remove_file(&probe_file)?;
        (self.checks()?.probe)(candidate)
    }

    fn disable_failed_extension(&mut self) -> Result<()> {
        (self.checks()?.disable_failed_extension)()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta::compute_canonical_tree_sha256;
    use crate::recovery::Coordinator;
    use crate::recovery::engine::{Delta, Mode, Pending, Policy, Request, Startup};
    use crate::recovery::journal::Journal;
    use crate::recovery::packages::{Feed, Release, Signed, sha256};
    use crate::recovery::status::{self, Phase};
    use crate::tests::{public_key, sign_manifest};
    use ring::signature::Ed25519KeyPair;
    use tempfile::TempDir;

    const FEED_URL: &str = "https://github.com/fixture/next/releases/download/next-v1/feed.json";
    use crate::recovery::{TEST_READY as READY, test_host_target as host_target};

    fn fixture_checks() -> HostChecks {
        HostChecks {
            authorize: Box::new(|_| Ok(())),
            verify_platform: Box::new(|_| Ok(())),
            authorize_repair: Box::new(|_| Err(Failure::Trust)),
            probe: Box::new(|_| {
                Ok(Health {
                    main_window: true,
                    data_read_write: true,
                    native_backend: true,
                })
            }),
            disable_failed_extension: Box::new(|| Err(Failure::OptionalExtension)),
        }
    }

    fn reopen(root: &Path) -> LocalLauncher {
        let mut local = LocalLauncher::open(root, &host_target()).unwrap();
        local.bind_host(fixture_checks());
        local
    }

    fn file_package(url: &str, path: &Path) -> Package {
        LocalLauncher::file_package(url, path).unwrap()
    }

    fn write_stored_zip(dest: &Path, entries: &[(&str, &[u8])]) {
        write_zip_entries(dest, zip::CompressionMethod::Stored, entries).unwrap();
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

    fn zip_delta_target() -> Target {
        let host = host_target();
        if host.install_type == "linux-appimage" {
            Target {
                app_id: "io.github.alpenl.iris-next.dev".into(),
                channel: "dev".into(),
                platform: "windows".into(),
                arch: "x86_64".into(),
                install_type: "windows-zip".into(),
                repository: "fixture/next".into(),
            }
        } else {
            host
        }
    }

    fn synthetic_type2_appimage(tag: &[u8], padding_before_hsqs: usize) -> Vec<u8> {
        let hsqs_offset = APPIMAGE_HEADER_BYTES + padding_before_hsqs;
        let squashfs_used = SQUASHFS_SUPERBLOCK_BYTES as u64 + tag.len() as u64;
        let mut img = vec![0u8; hsqs_offset + SQUASHFS_SUPERBLOCK_BYTES + tag.len()];
        img[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        img[8..11].copy_from_slice(b"AI\x02");
        img[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        img[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        img[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        img[hsqs_offset..hsqs_offset + 4].copy_from_slice(b"hsqs");
        img[hsqs_offset + 28..hsqs_offset + 30].copy_from_slice(&4u16.to_le_bytes());
        img[hsqs_offset + 30..hsqs_offset + 32].copy_from_slice(&0u16.to_le_bytes());
        img[hsqs_offset + 40..hsqs_offset + 48].copy_from_slice(&squashfs_used.to_le_bytes());
        img[hsqs_offset + SQUASHFS_SUPERBLOCK_BYTES..].copy_from_slice(tag);
        img
    }

    /// Build a real `IRIS-DELTA v1` `.delta.zip` combining `Copy`, 3-stream `Patch`, and `Replace`.
    fn build_real_delta_zip(
        target: &Target,
        dest: &Path,
        base_bin: &[u8],
        target_bin: &[u8],
        shared_asset: &[u8],
        new_asset: &[u8],
        corrupt_patch: bool,
    ) -> Digest {
        let TargetPackageFormat::ZipTree {
            root_dir,
            platform_slug,
            ..
        } = status::target_package_format(target).unwrap()
        else {
            panic!("ZIP delta requires a ZipTree target");
        };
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
            platform: platform_slug,
            root_dir,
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

        let manifest_raw = serde_json::to_vec(&doc).unwrap();
        let mut diff_payload = diff;
        if corrupt_patch {
            diff_payload[0] ^= 0xFF;
        }
        write_zip_entries(
            dest,
            zip::CompressionMethod::Deflated,
            &[
                ("delta-manifest.json", &manifest_raw),
                ("patches/p0.ctrl", &ctrl),
                ("patches/p0.diff", &diff_payload),
                ("patches/p0.extra", b""),
                ("blobs/b0", new_asset),
            ],
        )
        .unwrap();
        tree_digest
    }

    fn setup_env_for(
        target: Target,
        seq: u64,
        prog_files: &[(&str, &[u8])],
        profile: u64,
        work_files: &[(&str, &[u8])],
    ) -> (TempDir, PathBuf, LocalLauncher, Coordinator, Pair) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root, &target).unwrap();
        local.bind_host(fixture_checks());
        let pair = Pair {
            program: local.seed_program(seq, prog_files).unwrap(),
            data: local.seed_profile(profile, 1, 1, work_files).unwrap(),
        };
        let coord =
            Coordinator::initialize(&local.control_dir(), target, Mode::Online, pair, &mut local)
                .unwrap();
        (tmp, root, local, coord, pair)
    }

    fn setup_env(
        seq: u64,
        prog_files: &[(&str, &[u8])],
        profile: u64,
        work_files: &[(&str, &[u8])],
    ) -> (TempDir, PathBuf, LocalLauncher, Coordinator, Pair) {
        setup_env_for(host_target(), seq, prog_files, profile, work_files)
    }

    fn single_file_release_zip(
        local: &mut LocalLauncher,
        root: &Path,
        name: &str,
        body: &[u8],
    ) -> (PathBuf, String, Digest) {
        let pkg_path = root.join(name);
        let td = TempDir::new().unwrap();
        let dir = td.path().canonicalize().unwrap();
        match status::target_package_format(local.target()).unwrap() {
            TargetPackageFormat::ZipTree { .. } => {
                LocalLauncher::build_full_zip(local.target(), &pkg_path, &[("iris", body)])
                    .unwrap();
                fs::write(dir.join("iris"), body).unwrap();
            }
            TargetPackageFormat::LinuxAppImage { filename } => {
                let bytes = synthetic_type2_appimage(body, 0);
                fs::write(&pkg_path, &bytes).unwrap();
                fs::write(dir.join(filename), &bytes).unwrap();
            }
        }
        let tree = LocalLauncher::measure_program_tree(&dir).unwrap();
        let url = FEED_URL.replace("feed.json", name);
        local.register_package(&url, pkg_path.clone());
        (pkg_path, url, tree)
    }

    fn make_release_for(
        target: Target,
        sequence: u64,
        tree: Digest,
        data_format: u32,
        full: Package,
        delta: Option<Delta>,
    ) -> Release {
        Release {
            target,
            program: Program { sequence, tree },
            data_format,
            full,
            delta,
        }
    }

    fn make_release(
        sequence: u64,
        tree: Digest,
        data_format: u32,
        full: Package,
        delta: Option<Delta>,
    ) -> Release {
        make_release_for(host_target(), sequence, tree, data_format, full, delta)
    }

    fn seed_delta_and_full(
        local: &mut LocalLauncher,
        root: &Path,
        delta_name: &str,
        (v1_bin, v2_bin): (&[u8], &[u8]),
        (shared, new_asset): (&[u8], &[u8]),
        corrupt_patch: bool,
    ) -> (PathBuf, PathBuf, String, String, Digest) {
        let downloads = root.join("downloads");
        fs::create_dir(&downloads).unwrap();
        let (delta_zip, full_zip) = (downloads.join(delta_name), downloads.join("v8-full.zip"));
        let v2_tree = build_real_delta_zip(
            local.target(),
            &delta_zip,
            v1_bin,
            v2_bin,
            shared,
            new_asset,
            corrupt_patch,
        );
        let TargetPackageFormat::ZipTree { root_dir, .. } =
            status::target_package_format(local.target()).unwrap()
        else {
            panic!("seed_delta_and_full requires a ZipTree target");
        };
        write_stored_zip(
            &full_zip,
            &[
                (&format!("{root_dir}/bin/iris"), v2_bin),
                (&format!("{root_dir}/share/unchanged.dat"), shared),
                (&format!("{root_dir}/share/added.txt"), new_asset),
            ],
        );
        let delta_url = FEED_URL.replace("feed.json", delta_name);
        let full_url = FEED_URL.replace("feed.json", "v8-full.zip");
        local.register_package(&delta_url, delta_zip.clone());
        local.register_package(&full_url, full_zip.clone());
        (delta_zip, full_zip, delta_url, full_url, v2_tree)
    }

    fn read_work(local: &LocalLauncher, profile: u64, generation: u64, rel: &str) -> Vec<u8> {
        fs::read(
            local
                .profile_generation(profile, generation)
                .join("work")
                .join(rel),
        )
        .unwrap()
    }

    #[test]
    fn delta_apply_succeeds_over_real_files_and_commits_paired_upgrade() {
        let target = zip_delta_target();
        let shared = vec![0x42u8; 4096];
        let v1_bin = vec![0x11u8; 2048];
        let mut v2_bin = v1_bin.clone();
        v2_bin[100..112].copy_from_slice(b"IRIS-NEXT-V2");
        let new_asset = b"release-v2-metadata";

        let (_tmp, root, mut local, mut coord, pair1) = setup_env_for(
            target.clone(),
            4,
            &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            10,
            &[("bookmarks.tsv", b"bookmark-1")],
        );
        // Add excluded directories alongside `work/` to prove migration drops them.
        for excluded in EXCLUDED_PROFILE_DIRS {
            let dir = local.profile_generation(10, 1).join(excluded);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("ignored.bin"), b"never-copied").unwrap();
        }
        let (delta_zip, full_zip, delta_url, full_url, v2_tree) = seed_delta_and_full(
            &mut local,
            &root,
            "v4-to-v8.delta.zip",
            (&v1_bin, &v2_bin),
            (&shared, new_asset),
            false,
        );
        assert!(fs::metadata(&delta_zip).unwrap().len() < fs::metadata(&full_zip).unwrap().len());

        let release = make_release_for(
            target,
            8,
            v2_tree,
            2,
            file_package(&full_url, &full_zip),
            Some(Delta {
                base: pair1.program,
                package: file_package(&delta_url, &delta_zip),
            }),
        );
        let offer = sign_and_check(&mut coord, &mut local, release).unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        // Delta succeeded directly — full package was NEVER requested.
        assert_eq!(local.requests(), &[delta_url]);

        let committed = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(
            committed.program,
            Program {
                sequence: 8,
                tree: v2_tree
            }
        );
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
        assert_eq!(read_work(&local, 10, 2, "bookmarks.tsv"), b"bookmark-1");
        for excluded in EXCLUDED_PROFILE_DIRS {
            assert!(!local.profile_generation(10, 2).join(excluded).exists());
        }
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn corrupt_delta_and_changed_base_fall_back_to_full_while_trust_and_revocation_never_do() {
        let target = zip_delta_target();
        let shared = vec![0x33u8; 4096];
        let v1_bin = vec![0x22u8; 2048];
        let mut v2_bin = v1_bin.clone();
        v2_bin[0..8].copy_from_slice(b"V2-PATCH");
        let new_asset = b"v2-added";

        let (_tmp, root, mut local, mut coord, pair1) = setup_env_for(
            target.clone(),
            4,
            &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            10,
            &[("notes.md", b"keep-me")],
        );
        let (bad_delta_zip, full_zip, delta_url, full_url, v2_tree) = seed_delta_and_full(
            &mut local,
            &root,
            "bad-delta.zip",
            (&v1_bin, &v2_bin),
            (&shared, new_asset),
            true,
        );
        let build_release = |base: Program| {
            make_release_for(
                target.clone(),
                8,
                v2_tree,
                2,
                file_package(&full_url, &full_zip),
                Some(Delta {
                    base,
                    package: file_package(&delta_url, &bad_delta_zip),
                }),
            )
        };

        // 1. Failure::Trust during check_base MUST abort without falling back to full.
        local.checks().unwrap().verify_platform = Box::new(|_| Err(Failure::Trust));
        let offer = sign_and_check(&mut coord, &mut local, build_release(pair1.program)).unwrap();
        assert_eq!(coord.stage(offer, &mut local).err(), Some(Failure::Trust));
        assert!(local.requests().is_empty());
        local.bind_host(fixture_checks());

        // 2. Failure::ProgramRevoked on active base MUST abort without falling back to full.
        let (_withdrawn_root, _, mut withdrawn, mut other, active) = setup_env_for(
            target.clone(),
            4,
            &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            10,
            &[("notes.md", b"keep-me")],
        );
        withdrawn.register_package(&delta_url, bad_delta_zip.clone());
        withdrawn.register_package(&full_url, full_zip.clone());
        withdrawn.revoke_program(active.program.tree).unwrap();
        let offer =
            sign_and_check(&mut other, &mut withdrawn, build_release(active.program)).unwrap();
        assert_eq!(
            other.stage(offer, &mut withdrawn).err(),
            Some(Failure::ProgramRevoked)
        );
        assert!(withdrawn.requests().is_empty());

        // 3. Corrupt delta (DamagedPackage) falls back to full ZIP -> atomic switch succeeds.
        let offer = sign_and_check(&mut coord, &mut local, build_release(pair1.program)).unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        assert_eq!(local.requests(), &[delta_url.clone(), full_url.clone()]);
        assert_eq!(
            coord
                .install(staged, READY, &mut local)
                .unwrap()
                .program
                .sequence,
            8
        );
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);

        // 4. Separate root: on-disk base modification (ChangedBase) also falls back cleanly to full.
        let (_tmp2, _root2, mut local2, mut coord2, pair1_b) = setup_env_for(
            target.clone(),
            4,
            &[("bin/iris", &v1_bin), ("share/unchanged.dat", &shared)],
            10,
            &[("notes.md", b"keep-me")],
        );
        local2.register_package(&delta_url, bad_delta_zip.clone());
        local2.register_package(&full_url, full_zip.clone());
        fs::write(local2.program_slot(4).join("bin/iris"), b"drifted").unwrap();
        let offer2 =
            sign_and_check(&mut coord2, &mut local2, build_release(pair1_b.program)).unwrap();
        coord2.stage(offer2, &mut local2).unwrap();
        assert_eq!(local2.requests(), &[full_url]);
        assert_eq!(fs::read_dir(local2.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn pre_commit_crash_in_prepared_and_trial_rolls_back_cleanly_with_zero_residue() {
        let (_tmp, root, mut local, mut coord, pair1) = setup_env(
            4,
            &[("iris", b"v1-binary")],
            10,
            &[("favorites.tsv", b"orig-fav")],
        );
        let (full_zip, full_url, v2_tree) =
            single_file_release_zip(&mut local, &root, "v8-full.zip", b"v2-binary");
        let target = host_target();
        let read_sel = |local: &LocalLauncher| {
            status::selector(
                &local.control_dir(),
                &target.channel,
                &target.install_type,
                &target.repository,
                Mode::Offline,
            )
            .unwrap()
        };

        let offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release(8, v2_tree, 2, file_package(&full_url, &full_zip), None),
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();

        // Simulate crash/failure during Trial before commit.
        local.checks().unwrap().probe = Box::new(|_| Err(Failure::Unhealthy));
        assert_eq!(
            coord.install(staged, READY, &mut local).err(),
            Some(Failure::Unhealthy)
        );
        drop(coord);

        let sel = read_sel(&local);
        assert_eq!(
            (sel.sequence, sel.data_format, sel.retained, sel.phase),
            (4, 1, false, Phase::Trial(8))
        );

        // Reopen & resume rolls back cleanly to exact pair1 and clears pending Trial.
        let mut reopened =
            Coordinator::open(&local.control_dir(), target.clone(), Mode::Online).unwrap();
        assert_eq!(reopened.resume(&mut local).unwrap(), Startup::Active(pair1));
        assert_eq!(read_work(&local, 10, 1, "favorites.tsv"), b"orig-fav");
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
        drop(reopened);

        // Also verify pre-commit power loss at Phase::Prepared(8) rolls back identically.
        let mut journal = Journal::open(&local.control_dir(), target.clone()).unwrap();
        let mut state = journal.state().unwrap();
        let next_prog = Program {
            sequence: 8,
            tree: v2_tree,
        };
        let next_data = Data {
            profile: 10,
            generation: 2,
            format: 2,
        };
        state.pending = Some(Pending::Prepared(Pair {
            program: next_prog,
            data: next_data,
        }));
        journal.publish(state).unwrap();
        drop(journal);

        let prep = read_sel(&local);
        assert_eq!(
            (prep.sequence, prep.retained, prep.phase),
            (4, false, Phase::Prepared(8))
        );

        let mut after_prep =
            Coordinator::open(&local.control_dir(), target.clone(), Mode::Online).unwrap();
        assert_eq!(
            after_prep.resume(&mut local).unwrap(),
            Startup::Active(pair1)
        );
        drop(after_prep);

        let settled = read_sel(&local);
        assert_eq!(
            (settled.phase, settled.sequence, settled.retained),
            (Phase::Selected, 4, false)
        );
    }

    #[test]
    fn post_commit_retained_refuses_downgrade_preserves_new_work_and_repairs_forward_only() {
        let (_tmp, root, mut local, mut coord, pair1) = setup_env(
            4,
            &[("iris", b"v1-binary")],
            10,
            &[("notes.md", b"v1-note")],
        );
        let (v2_zip, v2_url, v2_tree) =
            single_file_release_zip(&mut local, &root, "v8-full.zip", b"v2-binary-later-revoked");

        let offer_v2 = sign_and_check(
            &mut coord,
            &mut local,
            make_release(8, v2_tree, 2, file_package(&v2_url, &v2_zip), None),
        )
        .unwrap();
        let staged_v2 = coord.stage(offer_v2, &mut local).unwrap();
        let pair2 = coord.install(staged_v2, READY, &mut local).unwrap();

        let post_commit_file = local
            .profile_generation(pair2.data.profile, pair2.data.generation)
            .join("work/post-upgrade-work.md");
        fs::write(&post_commit_file, b"important user work after v2 commit").unwrap();

        // Withdraw v2: resume MUST refuse silent downgrade and protect pair2.
        local.revoke_program(pair2.program.tree).unwrap();
        drop((local, coord));
        let mut local = reopen(&root);
        let mut coord =
            Coordinator::open(&local.control_dir(), host_target(), Mode::Online).unwrap();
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
        let (v3_zip, v3_full_url, v3_tree) = single_file_release_zip(
            &mut local,
            &root,
            "v12-repair.zip",
            b"v3-repaired-binary-full-payload",
        );
        let v3_delta = root.join("v8-to-v12.delta.zip");
        fs::write(&v3_delta, b"tiny").unwrap();
        let v3_delta_url = FEED_URL.replace("feed.json", "v8-to-v12.delta.zip");
        local.register_package(&v3_delta_url, v3_delta.clone());

        let make_repair_release = || {
            make_release(
                12,
                v3_tree,
                3,
                file_package(&v3_full_url, &v3_zip),
                Some(Delta {
                    base: pair2.program,
                    package: file_package(&v3_delta_url, &v3_delta),
                }),
            )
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
        assert_eq!(
            fs::read(&post_commit_file).unwrap(),
            b"important user work after v2 commit"
        );

        // With explicit repair-source authorization, forward-only repair migrates new user work to g3.
        local.checks().unwrap().authorize_repair =
            Box::new(move |p| (p == pair2).then_some(()).ok_or(Failure::Trust));
        local.clear_requests();
        let offer_v3 = sign_and_check(&mut coord, &mut local, make_repair_release()).unwrap();
        let staged_v3 = coord.stage_repair(pair2, offer_v3, &mut local).unwrap();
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
            read_work(&local, 10, 3, "post-upgrade-work.md"),
            b"important user work after v2 commit"
        );
        assert_eq!(read_work(&local, 10, 3, "notes.md"), b"v1-note");
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn optional_extension_failure_disables_extension_and_completes_upgrade() {
        let (_tmp, root, mut local, mut coord, _pair1) =
            setup_env(1, &[("iris", b"v1")], 1, &[("work.txt", b"ok")]);
        let (full_zip, full_url, v2_tree) =
            single_file_release_zip(&mut local, &root, "v2-full.zip", b"v2");
        let offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release(2, v2_tree, 1, file_package(&full_url, &full_zip), None),
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        let disabled = std::rc::Rc::new(std::cell::Cell::new(false));
        let before = disabled.clone();
        local.checks().unwrap().probe = Box::new(move |pair| {
            if !before.get() {
                return Err(Failure::OptionalExtension);
            }
            (fixture_checks().probe)(pair)
        });
        let observed = disabled.clone();
        local.checks().unwrap().disable_failed_extension = Box::new(move || {
            observed.set(true);
            Ok(())
        });
        assert_eq!(
            coord
                .install(staged, READY, &mut local)
                .unwrap()
                .program
                .sequence,
            2
        );
        assert!(disabled.get());
    }

    #[test]
    fn work_export_is_bound_to_exact_source_destination_and_reviewed_scope() {
        let (_tmp, root, local, coord, active) = setup_env(
            1,
            &[("iris", b"binary")],
            1,
            &[("nested/notes.md", b"keep")],
        );
        let output = TempDir::new().unwrap();
        let destination = output.path().canonicalize().unwrap();
        let t = host_target();
        let review = |folder: &Path, mode, origin: &str| {
            WorkExport::review(
                &local.control_dir(),
                &t.channel,
                &t.install_type,
                origin,
                mode,
                folder,
            )
        };
        assert!(matches!(
            review(&destination, Mode::Offline, &t.repository),
            Err(Failure::NotReady)
        ));
        drop(coord);
        assert!(matches!(
            review(&destination, Mode::Restricted, &t.repository),
            Err(Failure::Disabled)
        ));
        assert!(matches!(
            review(&destination, Mode::Offline, "Alpenl/iris"),
            Err(Failure::Trust)
        ));
        assert!(matches!(
            review(&destination, Mode::Offline, "fixture/other"),
            Err(Failure::InvalidRecord)
        ));
        assert!(review(local.staging_dir(), Mode::Offline, &t.repository).is_err());
        assert!(review(&root, Mode::Offline, &t.repository).is_err());
        let preview = || review(&destination, Mode::Offline, &t.repository).unwrap();
        let source = local.profile_generation(1, 1).join("work/nested/notes.md");
        let review = preview();
        assert!(!review.withdrawn());
        reopen(&root).revoke_program(active.program.tree).unwrap();
        assert_eq!(review.export(), Err(Failure::Replay));
        assert_eq!(destination.read_dir().unwrap().count(), 0);
        let review = preview();
        assert!(review.withdrawn());
        fs::rename(&source, root.join("prior")).unwrap();
        fs::write(&source, b"keep").unwrap();
        assert_eq!(review.export(), Err(Failure::BadProfile));
        assert_eq!(destination.read_dir().unwrap().count(), 0);
        let review = preview();
        let concurrent = destination.join("Iris-recovered-work");
        fs::create_dir(&concurrent).unwrap();
        fs::write(concurrent.join("notes.md"), b"other").unwrap();
        assert_eq!(review.export(), Err(Failure::Replay));
        assert_eq!(fs::read(concurrent.join("notes.md")).unwrap(), b"other");
        assert_eq!(fs::read(source).unwrap(), b"keep");
    }

    #[test]
    fn work_export_survives_missing_installation_files_without_restoring_them() {
        let (_tmp, root, mut local, coord, active) = setup_env(
            1,
            &[("iris", b"binary")],
            1,
            &[("nested/notes.md", b"my only copy")],
        );
        drop(coord);
        local.revoke_program(active.program.tree).unwrap();
        fs::rename(&local.programs, root.join("damaged-programs")).unwrap();
        fs::rename(&local.staging, root.join("damaged-staging")).unwrap();
        let t = host_target();
        assert!(LocalLauncher::open(&root, &t).is_err());
        let output = TempDir::new().unwrap();
        let destination = output.path().canonicalize().unwrap();
        let review = || {
            WorkExport::review(
                &local.control_dir(),
                &t.channel,
                &t.install_type,
                &t.repository,
                Mode::Offline,
                &destination,
            )
        };
        let ledger = root.join("security/revocations/programs.json");
        fs::rename(&ledger, root.join("saved-ledger")).unwrap();
        assert!(review().is_err());
        fs::rename(root.join("saved-ledger"), ledger).unwrap();
        let export = review().unwrap();
        assert!(export.withdrawn());
        export.export().unwrap();
        let note = destination.join("Iris-recovered-work/nested/notes.md");
        assert_eq!(fs::read(note).unwrap(), b"my only copy");
        assert_eq!(read_work(&local, 1, 1, "nested/notes.md"), b"my only copy");
        assert!(!local.programs.exists() && !local.staging.exists());
    }

    #[test]
    fn staged_work_publication_never_replaces_even_an_empty_existing_directory() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let source = root.join("staged");
        let destination = root.join("selected");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        let prior = fs_util::open_directory(&destination).unwrap();
        fs::write(source.join("note.md"), b"existing").unwrap();
        assert!(publish(&source, &destination).is_err());
        assert!(
            fs_util::same_directory(&prior, &fs_util::open_directory(&destination).unwrap())
                .unwrap()
        );
        assert_eq!(destination.read_dir().unwrap().count(), 0);
        assert_eq!(fs::read(source.join("note.md")).unwrap(), b"existing");
    }

    #[test]
    fn local_restart_requires_explicit_live_checks_and_preflights_space() {
        let (_tmp, root, mut local, mut coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        let mut unbound = LocalLauncher::open(&root, &host_target()).unwrap();
        assert_eq!(
            coord.resume(&mut unbound).unwrap(),
            Startup::Repair {
                protected: active,
                retained: None,
                reason: Failure::Trust,
            }
        );
        assert!(matches!(unbound.probe(active), Err(Failure::Trust)));
        assert_eq!(
            local.reserve(active.program, 2, u64::MAX),
            Err(Failure::NoSpace)
        );
        assert_eq!(fs::read_dir(local.staging_dir()).unwrap().count(), 0);
    }

    #[test]
    fn local_restart_does_not_commit_a_healthy_trial_that_changed_the_working_copy() {
        let (_tmp, root, mut local, mut coord, active) = setup_env(
            1,
            &[("iris", b"v1")],
            1,
            &[
                ("nested/notes.md", b"keep"),
                ("nested/attachments/image", b"original"),
            ],
        );
        let (full_zip, full_url, tree) =
            single_file_release_zip(&mut local, &root, "v2-full.zip", b"v2");
        let offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release(2, tree, 2, file_package(&full_url, &full_zip), None),
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        let modified = local.profile_generation(1, 2).join("work/nested/notes.md");
        local.checks().unwrap().probe = Box::new(move |pair| {
            fs::write(&modified, b"lost")?;
            (fixture_checks().probe)(pair)
        });
        assert_eq!(
            coord.install(staged, READY, &mut local),
            Err(Failure::BadProfile)
        );
        drop((local, coord));
        let mut local = reopen(&root);
        let mut coord =
            Coordinator::open(&local.control_dir(), host_target(), Mode::Offline).unwrap();
        assert_eq!(coord.resume(&mut local).unwrap(), Startup::Active(active));
        assert_eq!(read_work(&local, 1, 1, "nested/notes.md"), b"keep");
        assert_eq!(read_work(&local, 1, 2, "nested/notes.md"), b"lost");
        assert_eq!(
            read_work(&local, 1, 2, "nested/attachments/image"),
            b"original"
        );
    }

    #[test]
    fn local_restart_keeps_withdrawals_across_launcher_instances() {
        let (_tmp, root, mut local, coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        local.revoke_program(active.program.tree).unwrap();
        drop((coord, local));
        let mut local = reopen(&root);
        let mut coord =
            Coordinator::open(&local.control_dir(), host_target(), Mode::Offline).unwrap();
        assert_eq!(
            coord.resume(&mut local).unwrap(),
            Startup::Repair {
                protected: active,
                retained: None,
                reason: Failure::ProgramRevoked,
            }
        );
        assert_eq!(read_work(&local, 1, 1, "notes.md"), b"keep");
    }

    #[test]
    fn local_restart_missing_or_corrupt_withdrawals_never_reset_the_ledger() {
        let (_tmp, root, mut local, _coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        let path = root.join("security/revocations/programs.json");
        let empty = fs::read(&path).unwrap();
        let mut other = reopen(&root);
        local.revoke_program(active.program.tree).unwrap();
        assert_eq!(
            other.authorize(active.program),
            Err(Failure::ProgramRevoked)
        );
        other.revoke_program([5; 32]).unwrap();
        let mut both = reopen(&root);
        assert_eq!(both.authorize(active.program), Err(Failure::ProgramRevoked));
        assert_eq!(
            local.authorize(Program {
                sequence: 2,
                tree: [5; 32]
            }),
            Err(Failure::ProgramRevoked)
        );
        fs::write(&path, empty).unwrap();
        assert_eq!(local.authorize(active.program), Err(Failure::InvalidRecord));
        // A reader started after the restore has no in-memory high water
        // mark. The earlier, valid checksum cannot re-enable this program.
        assert!(matches!(
            LocalLauncher::open(&root, &host_target()),
            Err(Failure::InvalidRecord)
        ));
        fs::write(&path, b"damaged").unwrap();
        assert!(LocalLauncher::open(&root, &host_target()).is_err());
        assert!(local.revoke_program([6; 32]).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
        fs::remove_file(&path).unwrap();
        assert!(LocalLauncher::open(&root, &host_target()).is_err());
        assert!(LocalLauncher::new(&root, &host_target()).is_err());
        assert!(!path.exists());
        assert_eq!(read_work(&local, 1, 1, "notes.md"), b"keep");
    }

    #[test]
    fn stale_or_interrupted_revocation_commit_blocks_reopen_and_offline_export() {
        let (_tmp, root, mut local, coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        drop(coord);
        let ledger = root.join("security/revocations/programs.json");
        let head = root.join("security/withdrawal-head");
        let pristine = fs::read(&ledger).unwrap();
        let before = fs::read(&head).unwrap();
        local.revoke_program(active.program.tree).unwrap();
        let committed = fs::read(&ledger).unwrap();
        let after = fs::read(&head).unwrap();
        let t = host_target();
        let output = TempDir::new().unwrap();
        let destination = output.path().canonicalize().unwrap();
        let control = local.control_dir();
        let review = || {
            WorkExport::review(
                &control,
                &t.channel,
                &t.install_type,
                &t.repository,
                Mode::Offline,
                &destination,
            )
        };
        assert!(review().unwrap().withdrawn());
        for (table, revision) in [
            (&pristine, Some(&after)),
            (&committed, Some(&before)),
            (&committed, None),
        ] {
            fs::write(&ledger, table).unwrap();
            if let Some(revision) = revision {
                fs::write(&head, revision).unwrap();
            } else {
                fs::remove_file(&head).unwrap();
            }
            assert!(matches!(
                LocalLauncher::open(&root, &t),
                Err(Failure::InvalidRecord)
            ));
            assert!(matches!(review(), Err(Failure::InvalidRecord)));
            assert!(local.revoke_program([6; 32]).is_err());
            assert_eq!(&fs::read(&ledger).unwrap(), table);
            assert_eq!(fs::read(&head).ok().as_ref(), revision);
        }
        fs::write(&head, after).unwrap();
        let reopened = LocalLauncher::open(&root, &t).unwrap();
        assert_eq!(read_work(&reopened, 1, 1, "notes.md"), b"keep");
        assert!(review().unwrap().withdrawn());
        assert_eq!(destination.read_dir().unwrap().count(), 0);
    }

    #[test]
    fn local_restart_retries_around_abandoned_staging_and_writability_probes() {
        let (_tmp, root, mut local, mut coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        let abandoned = local.staging_dir().join("rebuild-2-1");
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join("partial"), b"unfinished").unwrap();
        let interrupted = local.profile_generation(1, 1).join(".probe-txn");
        fs::write(&interrupted, b"preexisting").unwrap();
        let (full_zip, full_url, tree) =
            single_file_release_zip(&mut local, &root, "v2-full.zip", b"v2");
        let offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release(2, tree, 1, file_package(&full_url, &full_zip), None),
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        let committed = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(committed.data, active.data);
        assert_eq!(fs::read(abandoned.join("partial")).unwrap(), b"unfinished");
        assert_eq!(fs::read(interrupted).unwrap(), b"preexisting");
    }

    #[test]
    fn local_restart_never_copies_an_alias_to_material_outside_the_work_tree() {
        let (_tmp, root, mut local, _coord, active) =
            setup_env(1, &[("iris", b"v1")], 1, &[("notes.md", b"keep")]);
        let other = root.join("other");
        fs::write(&other, b"outside").unwrap();
        fs::hard_link(&other, local.profile_generation(1, 1).join("work/alias")).unwrap();
        assert_eq!(local.migrate_copy(active.data, 2), Err(Failure::BadProfile));
        assert!(!local.profile_generation(1, 2).exists());
        assert_eq!(fs::read(other).unwrap(), b"outside");
    }

    #[test]
    fn extract_full_zip_app_rejects_file_ancestor_collision() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("collide.zip");
        write_stored_zip(
            &zip_path,
            &[("Iris Next/foo", b"file"), ("Iris Next/Foo/bar", b"child")],
        );
        let mut f = File::open(&zip_path).unwrap();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        assert_eq!(
            extract_full_zip_app(&mut f, &out, "Iris Next").err(),
            Some(Failure::DamagedPackage)
        );
    }

    #[test]
    fn ir027_target_package_format_matches_next_install_layout_across_channels_and_platforms() {
        let mk = |channel: &str, platform: &str, arch: &str, install_type: &str| Target {
            app_id: format!("io.github.alpenl.iris-next.{channel}"),
            channel: channel.into(),
            platform: platform.into(),
            arch: arch.into(),
            install_type: install_type.into(),
            repository: "fixture/next".into(),
        };
        for (channel, name) in [
            ("stable", "Iris Next"),
            ("preview", "Iris Next Preview"),
            ("dev", "Iris Next Dev"),
        ] {
            for win_type in ["windows-zip", "windows-setup"] {
                assert_eq!(
                    status::target_package_format(&mk(channel, "windows", "x86_64", win_type))
                        .unwrap(),
                    TargetPackageFormat::ZipTree {
                        root_dir: name.into(),
                        platform_slug: "windows-x86_64".into(),
                        compliance_rel: "compliance",
                    }
                );
            }
            for arch in ["arm64", "x86_64"] {
                assert_eq!(
                    status::target_package_format(&mk(channel, "macos", arch, "macos-app"))
                        .unwrap(),
                    TargetPackageFormat::ZipTree {
                        root_dir: format!("{name}.app"),
                        platform_slug: format!("macos-{arch}"),
                        compliance_rel: "Contents/Resources/compliance",
                    }
                );
            }
            assert_eq!(
                status::target_package_format(&mk(channel, "linux", "x86_64", "linux-appimage"))
                    .unwrap(),
                TargetPackageFormat::LinuxAppImage {
                    filename: format!("{name}.AppImage"),
                }
            );
        }
    }

    #[test]
    fn ir027_counterexample_real_next_macos_windows_and_linux_appimage_packages() {
        // 1. Real Iris Next macOS stable (`Iris Next.app/`, `macos-arm64`) and Windows stable
        //    (`Iris Next/`, `windows-x86_64` for both `windows-zip` & `windows-setup`):
        //    delta + full ZIP + stage_repair all succeed, while legacy `app/`, wrong channel,
        //    wrong platform, and mismatched `next-install.json` version are rejected.
        let targets = [
            (
                Target {
                    app_id: "io.github.alpenl.iris-next.stable".into(),
                    channel: "stable".into(),
                    platform: "macos".into(),
                    arch: "arm64".into(),
                    install_type: "macos-app".into(),
                    repository: "fixture/next".into(),
                },
                "Iris Next.app",
                "Iris Next Dev.app",
                "macos-arm64",
                "windows-x86_64",
                "Contents/MacOS/iris",
                "Contents/Resources/compliance/next-install.json",
            ),
            (
                Target {
                    app_id: "io.github.alpenl.iris-next.stable".into(),
                    channel: "stable".into(),
                    platform: "windows".into(),
                    arch: "x86_64".into(),
                    install_type: "windows-zip".into(),
                    repository: "fixture/next".into(),
                },
                "Iris Next",
                "Iris Next Preview",
                "windows-x86_64",
                "macos-arm64",
                "iris.exe",
                "compliance/next-install.json",
            ),
            (
                Target {
                    app_id: "io.github.alpenl.iris-next.preview".into(),
                    channel: "preview".into(),
                    platform: "windows".into(),
                    arch: "x86_64".into(),
                    install_type: "windows-setup".into(),
                    repository: "fixture/next".into(),
                },
                "Iris Next Preview",
                "Iris Next",
                "windows-x86_64",
                "macos-x86_64",
                "iris.exe",
                "compliance/next-install.json",
            ),
        ];

        for (target, root_dir, wrong_root, plat, wrong_plat, exe_rel, policy_rel) in targets {
            let v1_bin = vec![0x10u8; 4096];
            let mut v2_bin = v1_bin.clone();
            v2_bin[0..8].copy_from_slice(b"NEXT-V02");
            let v1_policy = br#"{"schema":1,"version":"0.0.66","build":1}"#;
            let v2_policy = br#"{"schema":1,"version":"0.0.67","build":2}"#;

            let (_tmp, root, mut local, mut coord, pair1) = setup_env_for(
                target.clone(),
                4,
                &[(exe_rel, &v1_bin), (policy_rel, v1_policy)],
                10,
                &[("notes.md", b"keep")],
            );

            let make_delta =
                |name: &str, root_override: &str, plat_override: &str, from_v: &str, to_v: &str| {
                    let path = root.join(name);
                    let diff: Vec<u8> = v1_bin
                        .iter()
                        .zip(&v2_bin)
                        .map(|(&o, &n)| n.wrapping_sub(o))
                        .collect();
                    let mut ctrl = Vec::with_capacity(16);
                    ctrl.extend_from_slice(&0u32.to_le_bytes());
                    ctrl.extend_from_slice(&(v2_bin.len() as u32).to_le_bytes());
                    ctrl.extend_from_slice(&0i64.to_le_bytes());
                    let doc = DeltaManifestDoc {
                        schema: DELTA_MANIFEST_SCHEMA,
                        from_version: from_v.into(),
                        to_version: to_v.into(),
                        platform: plat_override.into(),
                        root_dir: root_override.into(),
                        entries: vec![
                            DeltaEntry::Patch {
                                path: exe_rel.into(),
                                base_sha256: hex_encode(&sha256(&v1_bin)),
                                target_sha256: hex_encode(&sha256(&v2_bin)),
                                target_size: v2_bin.len() as u64,
                                mode: Some(0o755),
                                patch_id: "p0".into(),
                            },
                            DeltaEntry::Replace {
                                path: policy_rel.into(),
                                sha256: hex_encode(&sha256(v2_policy)),
                                size: v2_policy.len() as u64,
                                mode: Some(0o644),
                                blob_id: "b0".into(),
                            },
                        ],
                        deleted: Vec::new(),
                    };
                    let tree_hex = compute_canonical_tree_sha256(&doc).unwrap();
                    let tree = parse_hex_digest(&tree_hex).unwrap();
                    let manifest_raw = serde_json::to_vec(&doc).unwrap();
                    write_zip_entries(
                        &path,
                        zip::CompressionMethod::Deflated,
                        &[
                            ("delta-manifest.json", &manifest_raw),
                            ("patches/p0.ctrl", &ctrl),
                            ("patches/p0.diff", &diff),
                            ("patches/p0.extra", b""),
                            ("blobs/b0", v2_policy),
                        ],
                    )
                    .unwrap();
                    (path, tree)
                };

            let (good_delta, v2_tree) =
                make_delta("good.delta.zip", root_dir, plat, "0.0.66", "0.0.67");
            let full_zip = root.join("full.zip");
            write_stored_zip(
                &full_zip,
                &[
                    (&format!("{root_dir}/{exe_rel}"), &v2_bin),
                    (&format!("{root_dir}/{policy_rel}"), v2_policy),
                ],
            );
            assert!(
                fs::metadata(&good_delta).unwrap().len() < fs::metadata(&full_zip).unwrap().len()
            );

            // Negative counterexamples: legacy `app/` ZIP, wrong channel ZIP, wrong platform delta,
            // legacy `app` delta, downgrade delta, and `from_version` mismatch vs `next-install.json`.
            for (bad_name, bad_root) in [("legacy-app.zip", "app"), ("wrong-chan.zip", wrong_root)]
            {
                let bad_zip = root.join(bad_name);
                write_stored_zip(
                    &bad_zip,
                    &[
                        (&format!("{bad_root}/{exe_rel}"), &v2_bin),
                        (&format!("{bad_root}/{policy_rel}"), v2_policy),
                    ],
                );
                let bad_url = FEED_URL.replace("feed.json", bad_name);
                local.register_package(&bad_url, bad_zip.clone());
                let offer = sign_and_check(
                    &mut coord,
                    &mut local,
                    make_release_for(
                        target.clone(),
                        6,
                        v2_tree,
                        1,
                        file_package(&bad_url, &bad_zip),
                        None,
                    ),
                )
                .unwrap();
                assert_eq!(
                    coord.stage(offer, &mut local).err(),
                    Some(Failure::DamagedPackage),
                    "{plat}: {bad_name} must be rejected"
                );
            }

            let bad_full_url = FEED_URL.replace("feed.json", "legacy-app.zip");
            let bad_full_path = root.join("legacy-app.zip");
            for (label, r_dir, d_plat, from_v, to_v) in [
                ("legacy-root.delta.zip", "app", plat, "0.0.66", "0.0.67"),
                (
                    "wrong-plat.delta.zip",
                    root_dir,
                    wrong_plat,
                    "0.0.66",
                    "0.0.67",
                ),
                ("downgrade.delta.zip", root_dir, plat, "0.0.66", "0.0.66"),
                (
                    "wrong-base-ver.delta.zip",
                    root_dir,
                    plat,
                    "0.0.65",
                    "0.0.67",
                ),
            ] {
                let (bad_delta, _) = make_delta(label, r_dir, d_plat, from_v, to_v);
                let bad_delta_url = FEED_URL.replace("feed.json", label);
                local.register_package(&bad_delta_url, bad_delta.clone());
                local.clear_requests();
                let offer = sign_and_check(
                    &mut coord,
                    &mut local,
                    make_release_for(
                        target.clone(),
                        7,
                        v2_tree,
                        1,
                        file_package(&bad_full_url, &bad_full_path),
                        Some(Delta {
                            base: pair1.program,
                            package: file_package(&bad_delta_url, &bad_delta),
                        }),
                    ),
                )
                .unwrap();
                // Both invalid delta and legacy fallback ZIP fail with DamagedPackage.
                assert_eq!(
                    coord.stage(offer, &mut local).err(),
                    Some(Failure::DamagedPackage),
                    "{plat}: {label} must be rejected"
                );
                assert_eq!(
                    local.requests(),
                    &[bad_delta_url, bad_full_url.clone()],
                    "{plat}: {label} should have failed delta and tried fallback"
                );
            }

            // Valid control: real Iris Next `.delta.zip` stages directly without fetching full ZIP!
            let good_delta_url = FEED_URL.replace("feed.json", "good.delta.zip");
            let full_url = FEED_URL.replace("feed.json", "full.zip");
            local.register_package(&good_delta_url, good_delta.clone());
            local.register_package(&full_url, full_zip.clone());
            local.clear_requests();
            let offer = sign_and_check(
                &mut coord,
                &mut local,
                make_release_for(
                    target.clone(),
                    8,
                    v2_tree,
                    1,
                    file_package(&full_url, &full_zip),
                    Some(Delta {
                        base: pair1.program,
                        package: file_package(&good_delta_url, &good_delta),
                    }),
                ),
            )
            .unwrap();
            let staged = coord.stage(offer, &mut local).unwrap();
            assert_eq!(local.requests(), &[good_delta_url]);
            let pair2 = coord.install(staged, READY, &mut local).unwrap();
            assert_eq!(
                fs::read(local.program_slot(8).join(exe_rel)).unwrap(),
                v2_bin
            );

            // Forward repair (`stage_repair`) uses signed full ZIP (`<root_dir>/...`) directly!
            let mut v3_bin = v2_bin.clone();
            v3_bin[0..8].copy_from_slice(b"NEXT-V03");
            let v3_zip = root.join("repair-v3.zip");
            LocalLauncher::build_full_zip(
                &target,
                &v3_zip,
                &[(exe_rel, &v3_bin), (policy_rel, v2_policy)],
            )
            .unwrap();
            let td3 = TempDir::new().unwrap();
            let d3 = td3.path().canonicalize().unwrap();
            write_regular_files(
                &d3,
                &[(exe_rel, &v3_bin), (policy_rel, v2_policy)],
                Failure::DamagedPackage,
            )
            .unwrap();
            let v3_tree = LocalLauncher::measure_program_tree(&d3).unwrap();
            let v3_url = FEED_URL.replace("feed.json", "repair-v3.zip");
            local.register_package(&v3_url, v3_zip.clone());
            local.revoke_program(pair2.program.tree).unwrap();
            local.checks().unwrap().authorize_repair =
                Box::new(move |p| (p == pair2).then_some(()).ok_or(Failure::Trust));
            local.clear_requests();
            let repair_offer = sign_and_check(
                &mut coord,
                &mut local,
                make_release_for(
                    target.clone(),
                    12,
                    v3_tree,
                    1,
                    file_package(&v3_url, &v3_zip),
                    None,
                ),
            )
            .unwrap();
            let staged_repair = coord.stage_repair(pair2, repair_offer, &mut local).unwrap();
            assert_eq!(local.requests(), &[v3_url]);
            let pair3 = coord.install(staged_repair, READY, &mut local).unwrap();
            assert_eq!(pair3.program.sequence, 12);
            assert_eq!(
                fs::read(local.program_slot(12).join(exe_rel)).unwrap(),
                v3_bin
            );
        }

        // 2. Real Iris Next Linux `linux-appimage` (`stable` -> `Iris Next.AppImage`):
        //    stages & commits valid Type-2 AppImage (including `hsqs` straddling 64 KiB read
        //    chunk boundary), falls back cleanly from delta to full AppImage, supports
        //    `stage_repair`, and rejects non-AppImage / malformed ELF / missing SquashFS.
        let linux_target = Target {
            app_id: "io.github.alpenl.iris-next.stable".into(),
            channel: "stable".into(),
            platform: "linux".into(),
            arch: "x86_64".into(),
            install_type: "linux-appimage".into(),
            repository: "fixture/next".into(),
        };
        let v1_img = synthetic_type2_appimage(b"linux-appimage-v1", 0);
        // Place `hsqs` right across the 64 KiB streaming read boundary (offset 65536 - 20).
        let v2_img =
            synthetic_type2_appimage(b"linux-appimage-v2", 65536 - 20 - APPIMAGE_HEADER_BYTES);
        let (_tmp, root, mut local, mut coord, pair1) = setup_env_for(
            linux_target.clone(),
            4,
            &[("Iris Next.AppImage", &v1_img)],
            10,
            &[("notes.md", b"linux-work")],
        );
        let v2_path = root.join("Iris-Next-stable-0.0.67-b2-linux-x86_64.AppImage");
        fs::write(&v2_path, &v2_img).unwrap();
        let td_v2 = TempDir::new().unwrap();
        let d_v2 = td_v2.path().canonicalize().unwrap();
        fs::write(d_v2.join("Iris Next.AppImage"), &v2_img).unwrap();
        let v2_tree = LocalLauncher::measure_program_tree(&d_v2).unwrap();

        // Reject invalid Linux containers: plain ZIP, wrong ELF arch, missing AI\x02, missing SquashFS.
        let mut wrong_arch = v2_img.clone();
        wrong_arch[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
        let mut no_ai2 = v2_img.clone();
        no_ai2[8..11].copy_from_slice(b"NO!");
        let mut no_hsqs = synthetic_type2_appimage(b"no-squashfs", 0);
        no_hsqs[APPIMAGE_HEADER_BYTES..APPIMAGE_HEADER_BYTES + 4].copy_from_slice(b"XXXX");
        let zip_not_appimage = root.join("not-appimage.zip");
        write_stored_zip(
            &zip_not_appimage,
            &[("Iris Next.AppDir/usr/bin/iris", b"x")],
        );
        for (idx, (label, bytes)) in [
            ("wrong-arch.AppImage", wrong_arch),
            ("no-ai2.AppImage", no_ai2),
            ("no-hsqs.AppImage", no_hsqs),
            (
                "zip-as-appimage.AppImage",
                fs::read(&zip_not_appimage).unwrap(),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let p = root.join(label);
            fs::write(&p, &bytes).unwrap();
            let u = FEED_URL.replace("feed.json", label);
            local.register_package(&u, p.clone());
            let td_bad = TempDir::new().unwrap();
            let d_bad = td_bad.path().canonicalize().unwrap();
            fs::write(d_bad.join("Iris Next.AppImage"), &bytes).unwrap();
            let bad_tree = LocalLauncher::measure_program_tree(&d_bad).unwrap();
            let offer = sign_and_check(
                &mut coord,
                &mut local,
                make_release_for(
                    linux_target.clone(),
                    5 + idx as u64,
                    bad_tree,
                    1,
                    file_package(&u, &p),
                    None,
                ),
            )
            .unwrap();
            assert_eq!(
                coord.stage(offer, &mut local).err(),
                Some(Failure::DamagedPackage),
                "linux {label} must be rejected"
            );
        }

        // Valid Type-2 AppImage stages cleanly (and if a bogus delta is listed, cleanly falls back to AppImage).
        let bogus_delta = root.join("linux-bogus.delta.zip");
        fs::write(&bogus_delta, b"tiny-delta").unwrap();
        let delta_url = FEED_URL.replace("feed.json", "linux-bogus.delta.zip");
        let full_url = FEED_URL.replace(
            "feed.json",
            "Iris-Next-stable-0.0.67-b2-linux-x86_64.AppImage",
        );
        local.register_package(&delta_url, bogus_delta.clone());
        local.register_package(&full_url, v2_path.clone());
        local.clear_requests();
        let offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release_for(
                linux_target.clone(),
                10,
                v2_tree,
                2,
                file_package(&full_url, &v2_path),
                Some(Delta {
                    base: pair1.program,
                    package: file_package(&delta_url, &bogus_delta),
                }),
            ),
        )
        .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        assert_eq!(local.requests(), &[delta_url, full_url]);
        let pair2 = coord.install(staged, READY, &mut local).unwrap();
        assert_eq!(pair2.program.sequence, 10);
        assert_eq!(
            fs::read(local.program_slot(10).join("Iris Next.AppImage")).unwrap(),
            v2_img
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(local.program_slot(10).join("Iris Next.AppImage"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        // Linux AppImage forward repair (`stage_repair`) succeeds directly via signed full AppImage.
        let v3_img = synthetic_type2_appimage(b"linux-appimage-v3-repair", 128);
        let v3_path = root.join("Iris-Next-stable-0.0.68-b3-linux-x86_64.AppImage");
        fs::write(&v3_path, &v3_img).unwrap();
        let td_v3 = TempDir::new().unwrap();
        let d_v3 = td_v3.path().canonicalize().unwrap();
        fs::write(d_v3.join("Iris Next.AppImage"), &v3_img).unwrap();
        let v3_tree = LocalLauncher::measure_program_tree(&d_v3).unwrap();
        let v3_url = FEED_URL.replace(
            "feed.json",
            "Iris-Next-stable-0.0.68-b3-linux-x86_64.AppImage",
        );
        local.register_package(&v3_url, v3_path.clone());
        local.revoke_program(pair2.program.tree).unwrap();
        local.checks().unwrap().authorize_repair =
            Box::new(move |p| (p == pair2).then_some(()).ok_or(Failure::Trust));
        local.clear_requests();
        let repair_offer = sign_and_check(
            &mut coord,
            &mut local,
            make_release_for(
                linux_target,
                14,
                v3_tree,
                2,
                file_package(&v3_url, &v3_path),
                None,
            ),
        )
        .unwrap();
        let staged_repair = coord.stage_repair(pair2, repair_offer, &mut local).unwrap();
        assert_eq!(local.requests(), &[v3_url]);
        let pair3 = coord.install(staged_repair, READY, &mut local).unwrap();
        assert_eq!(pair3.program.sequence, 14);
        assert_eq!(
            fs::read(local.program_slot(14).join("Iris Next.AppImage")).unwrap(),
            v3_img
        );
        assert_eq!(
            read_work(&local, 10, pair3.data.generation, "notes.md"),
            b"linux-work"
        );
    }
}
