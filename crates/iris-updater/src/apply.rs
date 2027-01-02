//! Streaming download with on-the-fly SHA-256 verification, safe zip preflight
//! and staging, quarantine clearing, and detached in-place self-replacement.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use iris_base::net::http_client::{HttpClientError, HttpPhase, NetworkScope, Request, open_stream};
use iris_base::rt::{CancelToken, Deadline, RetryError, RetryPolicy, retry_with_deadline};
use ring::digest::{Context as ShaContext, SHA256};
use serde::{Deserialize, Serialize};

use super::delta::{
    DeltaReconstructExpectation, apply_unix_mode, check_no_file_or_symlink_ancestors,
    compute_dir_canonical_tree_sha256, compute_dir_canonical_tree_sha256_with_symlinks,
    create_validated_symlink, ensure_no_symlink_ancestors, fold_rel_path_key,
    hash_regular_file_bounded, hex_encode, open_zip_archive, read_chunk_cancellable,
    reconstruct_from_delta_zip_with_cancel, sanitize_delete_rel_path, validate_symlink_chains,
};
use super::manifest::{HttpRequestError, normalize_sha256_hex, parse_trusted_update_url};
#[cfg(target_os = "windows")]
use super::windows_swap::{WINDOWS_HELPER_STAGE_PREFIX, WINDOWS_SWAP_HELPER_EXE, random_nonce_hex};
use super::windows_swap::{WINDOWS_SWAP_APPLY_ARG, is_staged_helper_filename};
use super::{
    DeltaTargetKind, FallbackReason, MAX_EXTRACTED_BYTES, MAX_SYMLINK_TARGET_BYTES,
    MAX_ZIP_ENTRIES, ReleaseAssetSpec, ReleaseDeltaSpec, ReleaseUpdateInfo, ReplacementCapability,
    StageError, StagedUpdate, TargetAssetKind, UpdaterErrorKind, create_new_regular_file,
    create_truncated_regular_file, invalid_archive, is_safe_single_filename, open_regular_nofollow,
    parse_semver, probe_dir_writable, validate_relative_symlink_target, validate_relative_zip_path,
};

pub(super) const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
// Release assets are served through a redirecting CDN. A connection can be
// closed by the CDN or by a local proxy after the headers have been received.
// Retry the complete, hash-verified download a small bounded number of times
// so a transient EOF does not make an otherwise valid update unusable.
const DOWNLOAD_ATTEMPTS: u32 = 3;
const DOWNLOAD_RETRY_BACKOFF: Duration = Duration::from_millis(250);

const MACOS_WAIT_TICKS: u32 = 150; // 150 x 100 ms = 15 seconds.
#[cfg(target_os = "windows")]
const WINDOWS_WAIT_TICKS: u32 = 200; // 200 x 100 ms = 20 seconds.
pub(super) const MACOS_DEFAULT_SIGNING_REQUIREMENT: &str = r#"identifier "io.github.alpenl.iris""#;

pub(super) const MACOS_SWAP_SCRIPT: &str = r#"set -eu
PID="$1"
TARGET_APP="$2"
STAGED_APP="$3"
STAGE_DIR="$4"
RELAUNCH_MODE="$5"
WAIT_TICKS="$6"
PAYLOAD_SHA256="$7"
SIGNING_REQ="$8"

if [ -z "$PAYLOAD_SHA256" ] || [ -z "$SIGNING_REQ" ]; then
  echo "Update aborted: missing payload digest or signing requirement" >&2
  exit 1
fi

verify_payload_tree_sha256() {
  /usr/bin/perl -e '
    use strict;
    use warnings;
    use Digest::SHA ();
    use Fcntl qw(O_RDONLY O_NOFOLLOW);
    use File::Find ();
    my ($root, $expected) = @ARGV;
    exit 1 unless defined $root && defined $expected && $expected =~ /\A[0-9a-f]{64}\z/;
    exit 1 if -l $root || !-d $root;
    $root =~ s{/*\z}{};
    my $prefix = "$root/";
    my @rows;
    File::Find::find({
      no_chdir => 1,
      wanted => sub {
        my $p = $File::Find::name;
        return if $p eq $root;
        die "outside\n" unless index($p, $prefix) == 0;
        my $rel = substr($p, length($prefix));
        die "unsafe\n" if $rel eq "" || $rel =~ /[\0\r\n\t\\]/;
        lstat($p) or die "lstat\n";
        if (-l _) {
          my $t = readlink($p);
          die "link\n" unless defined $t && $t ne "" && substr($t, 0, 1) ne "/" && $t !~ /[\0\r\n]/;
          push @rows, [$rel, "L\t$rel\t$t\n"];
        } elsif (-d _) {
          return;
        } elsif (-f _) {
          sysopen(my $fh, $p, O_RDONLY | O_NOFOLLOW) or die "open\n";
          binmode($fh);
          my $sha = Digest::SHA->new(256);
          my ($buf, $n, $total) = ("", 0, 0);
          while (($n = sysread($fh, $buf, 65536)) > 0) {
            $total += $n;
            $sha->add($buf);
          }
          die "read\n" unless defined $n;
          close($fh);
          push @rows, [$rel, "F\t$rel\t$total\t" . $sha->hexdigest . "\n"];
        } else {
          die "entry\n";
        }
      },
    }, $root);
    my $tree = Digest::SHA->new(256);
    $tree->add($_->[1]) for sort { $a->[0] cmp $b->[0] } @rows;
    exit($tree->hexdigest eq $expected ? 0 : 1);
  ' -- "$1" "$2"
}

i=0
MAX_STEPS=$((WAIT_TICKS * 2))
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt "$MAX_STEPS" ]; do
  sleep 0.05
  i=$((i + 1))
done
if kill -0 "$PID" 2>/dev/null; then
  echo "Update aborted: PID $PID still running after $((i / 20)).$(((i % 20) / 2)) seconds; installation directory unchanged; staging directory: $STAGE_DIR" >&2
  exit 2
fi

BACKUP_APP="${TARGET_APP}.old.$$"
STAGE_LOCAL="${TARGET_APP}.new.$$"
# A previous failed rollback may have left the only good copy under a reused PID.
if [ -e "$BACKUP_APP" ] || [ -L "$BACKUP_APP" ] || [ -e "$STAGE_LOCAL" ] || [ -L "$STAGE_LOCAL" ]; then
  echo "Update aborted: existing recovery paths $BACKUP_APP or $STAGE_LOCAL" >&2
  exit 1
fi

COPIED_CROSS_FS=0
if mv "$STAGED_APP" "$STAGE_LOCAL" 2>/dev/null; then
  :
elif [ -x /usr/bin/ditto ] && rm -rf "$STAGE_LOCAL" && /usr/bin/ditto "$STAGED_APP" "$STAGE_LOCAL" 2>/dev/null; then
  COPIED_CROSS_FS=1
else
  rm -rf "$STAGE_LOCAL"
  if ! cp -Rp "$STAGED_APP" "$STAGE_LOCAL"; then
    rm -rf "$STAGE_LOCAL"
    exit 1
  fi
  COPIED_CROSS_FS=1
fi

if ! [ -x "$STAGE_LOCAL/Contents/MacOS/iris" ]; then
  echo "Update aborted: staged bundle missing executable Contents/MacOS/iris at $STAGE_LOCAL" >&2
  rm -rf "$STAGE_LOCAL"
  exit 1
fi

# A bundle swap invalidates PlugInKit's registration. Re-add only our own
# previously active path. Do not change elections (including a later opt-out).
THUMBNAILS="$TARGET_APP/Contents/Helpers/IrisThumbnails.appex"
RESTORE_THUMBNAILS=0
restore_thumbnails() {
  if [ "$RESTORE_THUMBNAILS" = 1 ] && [ -d "$THUMBNAILS" ]; then
    /usr/bin/pluginkit -a "$THUMBNAILS" || echo "Could not refresh Quick Look extension" >&2
  fi
}

rollback() {
  if [ -e "$BACKUP_APP" ]; then
    if [ -e "$TARGET_APP" ] || [ -L "$TARGET_APP" ] || ! mv "$BACKUP_APP" "$TARGET_APP"; then
      echo "Rollback incomplete; original backup preserved at: $BACKUP_APP" >&2
    else
      restore_thumbnails
      echo "Rollback restored original application at: $TARGET_APP" >&2
    fi
  fi
  if [ -e "$STAGE_LOCAL" ]; then
    if [ "$COPIED_CROSS_FS" = "1" ] && [ -e "$STAGED_APP" ]; then
      rm -rf "$STAGE_LOCAL"
    elif [ -e "$STAGED_APP" ] || ! mv "$STAGE_LOCAL" "$STAGED_APP"; then
      echo "Replacement preserved at: $STAGE_LOCAL" >&2
    fi
  fi
  exit 1
}

# Once the replacement has been launched, no staged package is needed anymore.
# Remove every update artifact in the cache, including old versions and partial
# downloads. Keep swap.log as the update audit record. The cache root is
# derived from the staging path and is guarded against filesystem roots.
clear_update_cache() {
  CACHE_ROOT="${STAGE_DIR%/*}"
  if [ "$CACHE_ROOT" = "$STAGE_DIR" ]; then
    CACHE_ROOT="."
  fi
  if [ -z "$CACHE_ROOT" ] || [ "$CACHE_ROOT" = "." ] || [ "$CACHE_ROOT" = "/" ]; then
    echo "Update cache cleanup skipped for unsafe root: $CACHE_ROOT" >&2
    return 0
  fi
  for entry in "$CACHE_ROOT"/* "$CACHE_ROOT"/.[!.]* "$CACHE_ROOT"/..?*; do
    if [ -e "$entry" ] || [ -L "$entry" ]; then
      if [ "${entry##*/}" = "swap.log" ]; then
        continue
      fi
      rm -rf -- "$entry" || echo "Update cache entry preserved: $entry" >&2
    fi
  done
}

# Verify the final local copy after the old process has quit, including cross-volume copies.
if [ -L "$STAGE_LOCAL" ] || ! /usr/bin/codesign --verify --deep --strict -R "=$SIGNING_REQ" "$STAGE_LOCAL"; then
  echo "Update aborted: staged bundle signature invalid, original application unchanged" >&2
  rollback
fi
if ! verify_payload_tree_sha256 "$STAGE_LOCAL" "$PAYLOAD_SHA256"; then
  echo "Update aborted: staged bundle SHA-256 mismatch, original application unchanged" >&2
  rollback
fi

if [ -d "$THUMBNAILS" ] && [ -x /usr/bin/pluginkit ] &&
   /usr/bin/pluginkit -m -v -A -D -i io.github.alpenl.iris.thumbnails |
     IRIS_APPEX="$THUMBNAILS" /usr/bin/awk -F '\t' '
        NF >= 4 { total++ }
        NF == 4 && /^\+/ && $4 == ENVIRON["IRIS_APPEX"] { active++ }
        END { exit !(total == 1 && active == 1) }'; then
  RESTORE_THUMBNAILS=1
fi

if [ -e "$TARGET_APP" ]; then
  if ! mv "$TARGET_APP" "$BACKUP_APP"; then
    echo "Update aborted: failed to back up $TARGET_APP to $BACKUP_APP" >&2
    rollback
  fi
fi

if mv "$STAGE_LOCAL" "$TARGET_APP"; then
  if [ -x /usr/bin/touch ]; then
    /usr/bin/touch "$TARGET_APP" >/dev/null 2>&1 || true
  fi
  if [ "$COPIED_CROSS_FS" = "1" ] && [ -x /usr/bin/xattr ]; then
    /usr/bin/xattr -crs "$TARGET_APP" >/dev/null 2>&1 || true
  fi
  CLEANUP_STAGE="${STAGE_DIR}.cleanup.$$"
  if ! mv "$STAGE_DIR" "$CLEANUP_STAGE" 2>/dev/null; then
    CLEANUP_STAGE="$STAGE_DIR"
  fi
  if [ "$RELAUNCH_MODE" = "open" ] && ! /usr/bin/open -n "$TARGET_APP" >/dev/null; then
    echo "Update relaunch failed: open rejected $TARGET_APP" >&2
    if [ "$CLEANUP_STAGE" != "$STAGE_DIR" ]; then
      if [ -e "$STAGE_DIR" ] || ! mv "$CLEANUP_STAGE" "$STAGE_DIR"; then
        echo "Staging directory preserved at: $CLEANUP_STAGE" >&2
      fi
    fi
    if [ ! -e "$BACKUP_APP" ]; then
      echo "No original backup; replacement preserved at: $TARGET_APP" >&2
      exit 1
    fi
    if [ -e "$TARGET_APP" ] && ! mv "$TARGET_APP" "$STAGE_LOCAL"; then
      echo "Rollback incomplete; original backup preserved at: $BACKUP_APP" >&2
      exit 1
    fi
    rollback
  fi
  rm -rf "$BACKUP_APP" "$CLEANUP_STAGE"
  clear_update_cache
  LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
  if [ -x "$LSREGISTER" ]; then
    "$LSREGISTER" -f "$TARGET_APP" >/dev/null 2>&1 || true
  fi
  restore_thumbnails
else
  echo "Update replacement failed at: $TARGET_APP" >&2
  rollback
fi
"#;

/// Structured error returned when spawning the detached in-place update swapper fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelaunchError {
    MissingOrMismatchedMacPayload,
    MissingOrMismatchedWindowsSetupPayload,
    MissingOrMismatchedWindowsPortablePayload,
    UnsupportedTarget(FallbackReason),
    SpawnMacHelperFailed(String),
    SpawnWindowsHelperFailed(String),
    WindowsHelperOnlyOnWindows,
}

impl std::fmt::Display for RelaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingOrMismatchedMacPayload => {
                f.write_str("staged macOS update bundle is missing or mismatched")
            }
            Self::MissingOrMismatchedWindowsSetupPayload => {
                f.write_str("staged Windows installer is missing or mismatched")
            }
            Self::MissingOrMismatchedWindowsPortablePayload => {
                f.write_str("staged Windows portable directory is missing or mismatched")
            }
            Self::UnsupportedTarget(reason) => write!(f, "{reason}"),
            Self::SpawnMacHelperFailed(err) => {
                write!(f, "failed to launch macOS in-place swap helper: {err}")
            }
            Self::SpawnWindowsHelperFailed(err) => {
                write!(f, "failed to launch Windows in-place swap helper: {err}")
            }
            Self::WindowsHelperOnlyOnWindows => {
                f.write_str("Windows update swap helper is only available on Windows")
            }
        }
    }
}

impl std::error::Error for RelaunchError {}

pub(super) fn classify_download_error(err: &anyhow::Error) -> UpdaterErrorKind {
    if let Some(stage) = err.downcast_ref::<StageError>() {
        return match stage {
            StageError::HttpStatus(code) => UpdaterErrorKind::DownloadHttpStatus(*code),
            StageError::ArchiveTooLarge => UpdaterErrorKind::ArchiveTooLarge,
            StageError::Cancelled => UpdaterErrorKind::DownloadCancelled,
            StageError::Timeout => UpdaterErrorKind::DownloadTimeout,
            StageError::SizeMismatch { .. } => UpdaterErrorKind::SizeMismatch,
            StageError::Sha256Mismatch { .. } => UpdaterErrorKind::Sha256Mismatch,
            StageError::InvalidArchive(_) => UpdaterErrorKind::InvalidArchive,
            StageError::CodeSignatureInvalid => UpdaterErrorKind::CodeSignatureInvalid,
        };
    }
    UpdaterErrorKind::DownloadOrVerifyFailed
}

/// Detected installation layout of the currently running Iris executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallTargetKind {
    MacAppBundle { app_bundle: PathBuf },
    WindowsInnoInstaller { app_dir: PathBuf, exe_path: PathBuf },
    WindowsPortableDir { app_dir: PathBuf, exe_path: PathBuf },
    Unsupported { reason: FallbackReason },
}

impl InstallTargetKind {
    pub fn replacement_capability(&self) -> ReplacementCapability {
        match self {
            Self::MacAppBundle { .. }
            | Self::WindowsInnoInstaller { .. }
            | Self::WindowsPortableDir { .. } => ReplacementCapability::InPlace,
            Self::Unsupported { reason } => ReplacementCapability::Manual(reason.clone()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyMarker {
    version: String,
    sha256: String,
    payload_sha256: String,
    kind: TargetAssetKind,
    payload_rel: String,
    #[serde(default)]
    used_delta: bool,
    #[serde(default)]
    deleted_rel_paths: Vec<String>,
}

/// Inspects `std::env::current_exe()` to determine whether Iris can replace itself in place.
pub fn inspect_current_install_target() -> InstallTargetKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallTargetKind::Unsupported {
            reason: FallbackReason::CannotLocateExecutable,
        };
    };
    inspect_exe_install_target(&exe)
}

pub(super) fn inspect_exe_install_target(exe: &Path) -> InstallTargetKind {
    let unsupported = |reason| InstallTargetKind::Unsupported { reason };
    if cfg!(target_os = "macos") {
        let Some(bundle) = iris_base::fs_util::enclosing_macos_app_bundle(exe) else {
            return unsupported(FallbackReason::NotMacAppBundle);
        };
        let bundle_str = bundle.to_string_lossy();
        if bundle_str.starts_with("/Volumes/") {
            return unsupported(FallbackReason::MacReadOnlyDiskImage);
        }
        if bundle_str.contains("/AppTranslocation/") {
            return unsupported(FallbackReason::MacAppTranslocation);
        }
        let Some(parent) = bundle.parent() else {
            return unsupported(FallbackReason::CannotResolveInstallDir);
        };
        if !probe_dir_writable(parent) {
            return unsupported(FallbackReason::InstallDirNotWritable);
        }
        return InstallTargetKind::MacAppBundle {
            app_bundle: bundle.to_path_buf(),
        };
    }

    if cfg!(target_os = "windows") {
        let Some(app_dir) = exe.parent().map(Path::to_path_buf) else {
            return unsupported(FallbackReason::CannotResolveInstallDir);
        };
        if app_dir.join("unins000.exe").is_file() || app_dir.join("unins001.exe").is_file() {
            return InstallTargetKind::WindowsInnoInstaller {
                app_dir,
                exe_path: exe.to_path_buf(),
            };
        }
        if probe_dir_writable(&app_dir) {
            return InstallTargetKind::WindowsPortableDir {
                app_dir,
                exe_path: exe.to_path_buf(),
            };
        }
        return unsupported(FallbackReason::InstallDirNotWritable);
    }

    unsupported(FallbackReason::UnsupportedPlatform)
}

fn remove_staged_helper_if_regular(path: &Path, name: &str) {
    if is_staged_helper_filename(name)
        && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
    {
        let _ = fs::remove_file(path);
    }
}

/// Removes stale `<updates_root>/v*` directories whose version is `<= current_version`
/// (along with any partial downloads staged inside them) and any unlocked staged
/// Windows swap helper copies (`.iris-updater-*.exe`) left behind after a completed swap.
pub fn cleanup_stale_updates(updates_root: &Path, current_version: &str) {
    let Some(cur_semver) = parse_semver(current_version) else {
        return;
    };
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(ver_str) = name.strip_prefix('v')
            && parse_semver(ver_str).is_some_and(|dir_ver| dir_ver <= cur_semver)
        {
            let _ = fs::remove_dir_all(&path);
        } else {
            remove_staged_helper_if_regular(&path, name);
        }
    }
}

struct StageTransactionSpec<'a> {
    updates_root: &'a Path,
    version: &'a str,
    file_name: &'a str,
    raw_url: &'a str,
    download_sha256: &'a str,
    marker_sha256: &'a str,
    declared_size: Option<u64>,
    staged_kind: TargetAssetKind,
    used_delta: bool,
    allow_loopback_http: bool,
    macos_signing_requirement: Option<&'a str>,
}

struct StagedPayload {
    payload_rel: String,
    payload_sha256: String,
    deleted_rel_paths: Vec<String>,
}

fn inspect_real_dir_if_present(path: &Path, label: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if iris_base::fs_util::is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(invalid_archive(format!("{label} must be a real directory")));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {label}")),
    }
}

/// Shared staging skeleton for both full-archive and incremental-delta updates:
/// validates inputs, checks the `ready.json` cache fast path, downloads & verifies
/// the archive, runs the payload-specific extractor/reconstructor, and commits `ready.json`.
fn stage_update_transaction(
    spec: &StageTransactionSpec<'_>,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    prepare_payload: impl FnOnce(&Path, &Path) -> Result<StagedPayload>,
) -> Result<StagedUpdate> {
    // `ReleaseUpdateInfo` is also accepted by the public `start_download` API and may
    // originate from a cached UI event rather than the manifest parser. Keep the
    // staging directory below `updates_root` even for that entry point by requiring
    // the same canonical stable version format used by manifest discovery.
    if parse_semver(spec.version).is_none_or(|version| version.to_string() != spec.version) {
        return Err(invalid_archive(
            "update release version is not canonical semver",
        ));
    }
    if !is_safe_single_filename(spec.file_name) {
        return Err(invalid_archive("invalid update asset filename"));
    }
    inspect_real_dir_if_present(spec.updates_root, "update cache root")?;
    let stage_dir = spec.updates_root.join(format!("v{}", spec.version));
    let marker_path = stage_dir.join("ready.json");
    inspect_real_dir_if_present(&stage_dir, "update staging directory")?;

    if let Some((existing_payload, marker)) = load_valid_ready_marker(
        &stage_dir,
        spec.version,
        spec.marker_sha256,
        spec.staged_kind,
        spec.used_delta,
        spec.macos_signing_requirement,
    ) {
        return Ok(StagedUpdate {
            version: spec.version.to_owned(),
            kind: spec.staged_kind,
            staging_dir: stage_dir,
            payload_path: existing_payload,
            payload_sha256: marker.payload_sha256,
            used_delta: marker.used_delta,
            deleted_rel_paths: marker.deleted_rel_paths,
            macos_signing_requirement: spec.macos_signing_requirement.map(str::to_owned),
        });
    }

    if inspect_real_dir_if_present(&stage_dir, "update staging directory")? {
        fs::remove_dir_all(&stage_dir).context("failed to clear stale update staging directory")?;
    }
    fs::create_dir_all(spec.updates_root).context("failed to create update cache root")?;
    if !inspect_real_dir_if_present(spec.updates_root, "update cache root")? {
        return Err(invalid_archive("update cache root is missing"));
    }
    fs::create_dir(&stage_dir).context("failed to create update staging directory")?;
    if !inspect_real_dir_if_present(&stage_dir, "update staging directory")? {
        return Err(invalid_archive("update staging directory is missing"));
    }

    let archive_path = stage_dir.join(spec.file_name);
    let part_path = stage_dir.join(format!("{}.part", spec.file_name));
    let _ = fs::remove_file(&part_path);

    let download_res = stream_download_verified(
        &VerifiedDownload {
            raw_url: spec.raw_url,
            part_path: &part_path,
            expected_sha256: spec.download_sha256,
            declared_asset_size: spec.declared_size,
            allow_loopback_http: spec.allow_loopback_http,
        },
        cancel,
        on_progress,
    );
    if let Err(err) = download_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }
    iris_base::fs_util::retry_sharing_violation(|| fs::rename(&part_path, &archive_path))
        .context("failed to rename verified update package")?;
    if cancel.is_cancelled() {
        return Err(StageError::Cancelled.into());
    }

    let StagedPayload {
        payload_rel,
        payload_sha256,
        deleted_rel_paths,
    } = prepare_payload(&stage_dir, &archive_path)?;
    // Platform signature checks and directory hashing can outlive cancellation.
    if cancel.is_cancelled() {
        return Err(StageError::Cancelled.into());
    }

    let marker = ReadyMarker {
        version: spec.version.to_owned(),
        sha256: spec.marker_sha256.to_owned(),
        payload_sha256: payload_sha256.clone(),
        kind: spec.staged_kind,
        payload_rel: payload_rel.clone(),
        used_delta: spec.used_delta,
        deleted_rel_paths: deleted_rel_paths.clone(),
    };
    iris_base::fs_util::atomic_write(&marker_path, serde_json::to_vec_pretty(&marker)?)
        .context("failed to write update ready marker")?;

    let payload_path = stage_dir.join(&payload_rel);
    Ok(StagedUpdate {
        version: spec.version.to_owned(),
        kind: spec.staged_kind,
        staging_dir: stage_dir,
        payload_path,
        payload_sha256,
        used_delta: spec.used_delta,
        deleted_rel_paths,
        macos_signing_requirement: spec.macos_signing_requirement.map(str::to_owned),
    })
}

pub(super) fn download_and_stage_update(
    updates_root: &Path,
    install_target: &InstallTargetKind,
    info: &ReleaseUpdateInfo,
    asset: &ReleaseAssetSpec,
    allow_loopback_http: bool,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<StagedUpdate> {
    let expected_sha = normalize_sha256_hex(&asset.sha256).ok_or_else(|| {
        StageError::InvalidArchive("update asset missing valid SHA-256 digest".into())
    })?;
    let macos_signing_requirement = (asset.kind == TargetAssetKind::MacAppZip)
        .then(|| resolve_macos_signing_requirement(install_target))
        .transpose()?;
    stage_update_transaction(
        &StageTransactionSpec {
            updates_root,
            version: &info.version,
            file_name: &asset.name,
            raw_url: &asset.url,
            download_sha256: &expected_sha,
            marker_sha256: &expected_sha,
            declared_size: asset.size,
            staged_kind: asset.kind,
            used_delta: false,
            allow_loopback_http,
            macos_signing_requirement: macos_signing_requirement.as_deref(),
        },
        cancel,
        on_progress,
        |stage_dir, archive_path| {
            let (payload_rel, payload_sha256) = if asset.kind == TargetAssetKind::WindowsSetupExe {
                verify_pe_executable_magic(archive_path)?;
                (asset.name.clone(), expected_sha.clone())
            } else {
                let extract_dir = stage_dir.join("extracted");
                fs::create_dir_all(&extract_dir)
                    .context("failed to create extraction directory")?;
                let res = if asset.kind == TargetAssetKind::MacAppZip {
                    let signing_req = macos_signing_requirement
                        .as_deref()
                        .unwrap_or(MACOS_DEFAULT_SIGNING_REQUIREMENT);
                    stage_macos_zip(archive_path, &extract_dir, signing_req, cancel)?;
                    let tree_sha = compute_dir_canonical_tree_sha256_with_symlinks(
                        &extract_dir.join("Iris.app"),
                        true,
                    )?;
                    ("extracted/Iris.app".to_owned(), tree_sha)
                } else {
                    let rel = stage_windows_portable_zip(archive_path, &extract_dir, cancel)?;
                    let tree_sha = compute_dir_canonical_tree_sha256(&stage_dir.join(&rel))?;
                    (rel, tree_sha)
                };
                let _ = fs::remove_file(archive_path);
                res
            };
            Ok(StagedPayload {
                payload_rel,
                payload_sha256,
                deleted_rel_paths: Vec::new(),
            })
        },
    )
}

/// Inputs for staging an incremental (`.delta.zip`) update against an installed app tree.
pub(super) struct DeltaStageRequest<'a> {
    pub(super) updates_root: &'a Path,
    pub(super) install_target: &'a InstallTargetKind,
    pub(super) current_version: &'a str,
    pub(super) info: &'a ReleaseUpdateInfo,
    pub(super) delta: &'a ReleaseDeltaSpec,
    pub(super) allow_loopback_http: bool,
}

/// Downloads a signed `.delta.zip`, verifies its SHA-256, reconstructs the full target app tree
/// against `install_target`'s existing files, verifies every file's SHA-256, canonical tree digest,
/// and platform executable/code-signature invariants, and writes `ready.json`.
pub(super) fn download_and_stage_delta_update(
    req: &DeltaStageRequest<'_>,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<StagedUpdate> {
    let DeltaStageRequest {
        updates_root,
        install_target,
        current_version,
        info,
        delta,
        allow_loopback_http,
    } = *req;
    let expected_delta_sha = normalize_sha256_hex(&delta.sha256).ok_or_else(|| {
        StageError::InvalidArchive("delta update missing valid SHA-256 digest".into())
    })?;
    let expected_tree_sha = normalize_sha256_hex(&delta.target_tree_sha256).ok_or_else(|| {
        StageError::InvalidArchive("delta update missing valid target tree SHA-256 digest".into())
    })?;
    let (base_dir, root_dir, staged_kind, payload_rel) = match (install_target, delta.target_kind) {
        (InstallTargetKind::MacAppBundle { app_bundle }, DeltaTargetKind::MacAppZip) => (
            app_bundle.as_path(),
            "Iris.app",
            TargetAssetKind::MacAppZip,
            "extracted/Iris.app",
        ),
        (
            InstallTargetKind::WindowsPortableDir { app_dir, .. }
            | InstallTargetKind::WindowsInnoInstaller { app_dir, .. },
            DeltaTargetKind::WindowsDir,
        ) => (
            app_dir.as_path(),
            "Iris",
            TargetAssetKind::WindowsDirDelta,
            "extracted/Iris",
        ),
        _ => {
            return Err(invalid_archive(
                "delta target kind does not match local installation layout",
            ));
        }
    };

    let macos_signing_requirement = (staged_kind == TargetAssetKind::MacAppZip)
        .then(|| resolve_macos_signing_requirement(install_target))
        .transpose()?;

    stage_update_transaction(
        &StageTransactionSpec {
            updates_root,
            version: &info.version,
            file_name: &delta.name,
            raw_url: &delta.url,
            download_sha256: &expected_delta_sha,
            marker_sha256: &expected_tree_sha,
            declared_size: Some(delta.size),
            staged_kind,
            used_delta: true,
            allow_loopback_http,
            macos_signing_requirement: macos_signing_requirement.as_deref(),
        },
        cancel,
        on_progress,
        |stage_dir, archive_path| {
            let extract_dir = stage_dir.join("extracted");
            fs::create_dir_all(&extract_dir)
                .context("failed to create delta extraction directory")?;
            let deleted_rel_paths = reconstruct_from_delta_zip_with_cancel(
                archive_path,
                base_dir,
                &extract_dir,
                &DeltaReconstructExpectation {
                    from_version: current_version,
                    to_version: &info.version,
                    platform: &delta.platform,
                    root_dir,
                    target_tree_sha256: &expected_tree_sha,
                },
                cancel,
            )?;
            let _ = fs::remove_file(archive_path);

            let payload_path = stage_dir.join(payload_rel);
            match staged_kind {
                TargetAssetKind::MacAppZip => {
                    let signing_req = macos_signing_requirement
                        .as_deref()
                        .unwrap_or(MACOS_DEFAULT_SIGNING_REQUIREMENT);
                    prepare_staged_macos_bundle(&payload_path, signing_req)?;
                    let actual_tree =
                        compute_dir_canonical_tree_sha256_with_symlinks(&payload_path, true)?;
                    if actual_tree != expected_tree_sha {
                        return Err(StageError::Sha256Mismatch {
                            expected: expected_tree_sha.clone(),
                            actual: actual_tree,
                        }
                        .into());
                    }
                }
                TargetAssetKind::WindowsDirDelta => {
                    let exe = payload_path.join("iris.exe");
                    if !exe.is_file() {
                        return Err(invalid_archive(
                            "reconstructed Windows delta directory is missing iris.exe",
                        ));
                    }
                    verify_pe_executable_magic(&exe)?;
                    // Persist sanitized delete list for the detached native Windows swap helper.
                    write_delta_delete_list(stage_dir, &deleted_rel_paths)?;
                }
                _ => unreachable!(),
            }

            Ok(StagedPayload {
                payload_rel: payload_rel.to_owned(),
                payload_sha256: expected_tree_sha.clone(),
                deleted_rel_paths,
            })
        },
    )
}

fn delta_delete_list(paths: &[String]) -> Result<String> {
    let mut list = String::new();
    for path in paths {
        if sanitize_delete_rel_path(path).is_none() {
            return Err(invalid_archive("invalid delete path in staged delta"));
        }
        list.push_str(path);
        list.push('\n');
    }
    Ok(list)
}

fn write_delta_delete_list(stage_dir: &Path, paths: &[String]) -> Result<()> {
    let list = delta_delete_list(paths)?;
    if !list.is_empty() {
        iris_base::fs_util::atomic_write(&stage_dir.join("delete-list.txt"), list)
            .context("failed to write delta delete list")?;
    }
    Ok(())
}

fn delete_list_sha256(list: &str) -> String {
    hex_encode(ring::digest::digest(&SHA256, list.as_bytes()).as_ref())
}

struct VerifiedDownload<'a> {
    raw_url: &'a str,
    part_path: &'a Path,
    expected_sha256: &'a str,
    declared_asset_size: Option<u64>,
    allow_loopback_http: bool,
}

enum DownloadAttemptError {
    Stage(StageError),
    Transport(HttpRequestError),
    NonRetryable(anyhow::Error),
}

impl DownloadAttemptError {
    fn retryable(&self) -> bool {
        match self {
            Self::Stage(stage) => match stage {
                StageError::HttpStatus(code) => matches!(code, 408 | 429 | 500..=599),
                StageError::SizeMismatch { .. } | StageError::Sha256Mismatch { .. } => true,
                StageError::ArchiveTooLarge
                | StageError::Cancelled
                | StageError::Timeout
                | StageError::InvalidArchive(_)
                | StageError::CodeSignatureInvalid => false,
            },
            Self::Transport(http_err) => http_err.retryable(),
            Self::NonRetryable(_) => false,
        }
    }

    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Stage(stage) => stage.into(),
            Self::Transport(HttpRequestError::Io(_, io::ErrorKind::TimedOut)) => {
                StageError::Timeout.into()
            }
            Self::Transport(http_err) => anyhow::anyhow!("{http_err}"),
            Self::NonRetryable(err) => err,
        }
    }
}

fn stream_download_verified(
    spec: &VerifiedDownload<'_>,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    stream_download_verified_with_policy(
        spec,
        cancel,
        RetryPolicy {
            max_attempts: DOWNLOAD_ATTEMPTS,
            timeout: DOWNLOAD_TOTAL_TIMEOUT,
            backoff: DOWNLOAD_RETRY_BACKOFF,
        },
        on_progress,
    )
}

fn stream_download_verified_with_policy(
    spec: &VerifiedDownload<'_>,
    cancel: &CancelToken,
    policy: RetryPolicy,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    retry_with_deadline(
        cancel,
        policy,
        |_, deadline| {
            let _ = fs::remove_file(spec.part_path);
            stream_download_verified_once(spec, cancel, on_progress, deadline)
        },
        DownloadAttemptError::retryable,
    )
    .map_err(|err| match err {
        RetryError::Cancelled => StageError::Cancelled.into(),
        RetryError::Failed { error, .. } => error.into_anyhow(),
    })
}

fn stream_download_verified_once(
    spec: &VerifiedDownload<'_>,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    deadline: Deadline,
) -> std::result::Result<(), DownloadAttemptError> {
    let VerifiedDownload {
        raw_url,
        part_path,
        expected_sha256,
        declared_asset_size,
        allow_loopback_http,
    } = *spec;
    let url = parse_trusted_update_url(raw_url, allow_loopback_http)
        .map_err(DownloadAttemptError::NonRetryable)?;
    let scope = NetworkScope::new(url.clone());
    let mut stream = open_stream(
        Request {
            method: "GET",
            url,
            headers: &BTreeMap::new(),
            body: None,
            range: None,
        },
        &scope,
        cancel,
        Some(deadline.instant()),
    )
    .map_err(|err| {
        if cancel.is_cancelled()
            || err.downcast_ref::<HttpClientError>() == Some(&HttpClientError::Cancelled)
        {
            return DownloadAttemptError::Stage(StageError::Cancelled);
        }
        if deadline.is_expired()
            || err.downcast_ref::<HttpClientError>() == Some(&HttpClientError::Timeout)
        {
            return DownloadAttemptError::Stage(StageError::Timeout);
        }
        DownloadAttemptError::Transport(HttpRequestError::from_http(err, HttpPhase::Request))
    })?;
    if stream.status != 200 {
        return Err(DownloadAttemptError::Stage(StageError::HttpStatus(
            stream.status,
        )));
    }
    let content_len = stream
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<u64>().ok())
        .or(declared_asset_size);
    if content_len.is_some_and(|len| len > MAX_ARCHIVE_BYTES) {
        return Err(DownloadAttemptError::Stage(StageError::ArchiveTooLarge));
    }

    let mut file = create_new_regular_file(part_path)
        .context("failed to create temporary update file")
        .map_err(DownloadAttemptError::NonRetryable)?;
    let mut hasher = ShaContext::new(&SHA256);
    let mut downloaded = 0u64;
    let mut buf = vec![0u8; 256 * 1024];

    loop {
        if cancel.is_cancelled() {
            return Err(DownloadAttemptError::Stage(StageError::Cancelled));
        }
        if deadline.is_expired() {
            return Err(DownloadAttemptError::Stage(StageError::Timeout));
        }
        let n = match stream.body().read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) if cancel.is_cancelled() => {
                return Err(DownloadAttemptError::Stage(StageError::Cancelled));
            }
            Err(_) if deadline.is_expired() => {
                return Err(DownloadAttemptError::Stage(StageError::Timeout));
            }
            Err(err) => {
                return Err(DownloadAttemptError::Transport(HttpRequestError::Io(
                    HttpPhase::ResponseBody,
                    err.kind(),
                )));
            }
        };
        if n == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > MAX_ARCHIVE_BYTES {
            return Err(DownloadAttemptError::Stage(StageError::ArchiveTooLarge));
        }
        if let Some(expected_len) = declared_asset_size
            && downloaded > expected_len
        {
            return Err(DownloadAttemptError::Stage(StageError::SizeMismatch {
                expected: expected_len,
                actual: downloaded,
            }));
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .context("failed to write update package to disk")
            .map_err(DownloadAttemptError::NonRetryable)?;
        on_progress(downloaded, content_len);
    }
    file.sync_data()
        .context("failed to flush update package to disk")
        .map_err(DownloadAttemptError::NonRetryable)?;
    drop(file);
    if cancel.is_cancelled() {
        return Err(DownloadAttemptError::Stage(StageError::Cancelled));
    }

    if let Some(expected_len) = declared_asset_size
        && downloaded != expected_len
    {
        return Err(DownloadAttemptError::Stage(StageError::SizeMismatch {
            expected: expected_len,
            actual: downloaded,
        }));
    }

    let actual_hex = hex_encode(hasher.finish().as_ref());
    if actual_hex != expected_sha256 {
        return Err(DownloadAttemptError::Stage(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_hex,
        }));
    }
    Ok(())
}

fn read_regular_header<const N: usize>(path: &Path, label: &str) -> Result<(File, [u8; N])> {
    let mut f = open_regular_nofollow(path).with_context(|| format!("failed to open {label}"))?;
    let mut magic = [0u8; N];
    f.read_exact(&mut magic)
        .with_context(|| format!("failed to read {label} header"))?;
    Ok((f, magic))
}

fn verify_pe_executable_magic(path: &Path) -> Result<()> {
    let (_, magic) = read_regular_header::<2>(path, "Windows executable")?;
    (&magic == b"MZ")
        .then_some(())
        .ok_or_else(|| invalid_archive("downloaded Windows updater lacks valid PE (MZ) header"))
}

fn verify_macho_executable(path: &Path) -> Result<()> {
    let (f, magic) = read_regular_header::<4>(path, "macOS executable")?;
    if !matches!(
        magic,
        [0xCF, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    ) {
        return Err(invalid_archive(
            "updated macOS binary is not a valid Mach-O executable",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if f.metadata()?.permissions().mode() & 0o111 == 0 {
            return Err(invalid_archive("macOS update binary is not executable"));
        }
    }
    #[cfg(not(unix))]
    let _ = f;
    Ok(())
}

#[cfg(test)]
pub(super) fn preflight_zip_entries(archive_path: &Path, require_mac_app_root: bool) -> Result<()> {
    preflight_zip_archive(
        &mut open_zip_archive(archive_path, "ZIP update archive")?,
        require_mac_app_root,
    )
    .map(|_| ())
}

fn preflight_zip_archive(
    zip: &mut zip::ZipArchive<File>,
    require_mac_app_root: bool,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    if zip.is_empty() || zip.len() > MAX_ZIP_ENTRIES {
        return Err(invalid_archive(format!(
            "unexpected ZIP entry count ({})",
            zip.len()
        )));
    }
    let mut total_uncompressed = 0u64;
    let mut dir_paths: HashMap<String, PathBuf> = HashMap::new();
    let mut file_paths: HashSet<String> = HashSet::new();
    let mut symlink_map: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
    let mut bundle_symlink_map: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
    let mut all_paths: Vec<PathBuf> = Vec::with_capacity(zip.len());
    let mut symlinks_ordered: Vec<(PathBuf, PathBuf)> = Vec::new();

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).context("failed to read ZIP entry header")?;
        let raw_name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| StageError::InvalidArchive("ZIP entry path is not valid UTF-8".into()))?;
        let rel = validate_relative_zip_path(raw_name)?;
        if require_mac_app_root {
            let top = raw_name.split('/').next().unwrap_or("");
            if top != "Iris.app" && top != "__MACOSX" {
                return Err(invalid_archive(format!(
                    "unexpected top-level entry in macOS archive: {top}"
                )));
            }
        }
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > MAX_EXTRACTED_BYTES {
            return Err(invalid_archive("extracted ZIP size exceeds 512 MiB limit"));
        }
        let is_dir = raw_name.ends_with('/') || entry.is_dir();
        if rel == Path::new("Iris.app") && (!is_dir || entry.is_symlink()) {
            return Err(invalid_archive(
                "top-level Iris.app entry must be a directory",
            ));
        }
        let folded_key = fold_rel_path_key(&rel);
        let seen_any = symlink_map.contains_key(&folded_key)
            || file_paths.contains(&folded_key)
            || dir_paths.contains_key(&folded_key);
        if entry.is_symlink() {
            if require_mac_app_root && !rel.starts_with("Iris.app") {
                return Err(invalid_archive(format!(
                    "ZIP symlink outside Iris.app bundle: {raw_name}"
                )));
            }
            if seen_any {
                return Err(invalid_archive(format!(
                    "duplicate or colliding ZIP symlink path: {raw_name}"
                )));
            }
            let mut link_target = String::new();
            (&mut entry)
                .take(MAX_SYMLINK_TARGET_BYTES + 1)
                .read_to_string(&mut link_target)
                .map_err(|_| {
                    StageError::InvalidArchive(format!(
                        "ZIP symlink target is not valid UTF-8: {}",
                        rel.display()
                    ))
                })?;
            // Symlinks inside `Iris.app/...` must stay strictly within `Iris.app` (not merely
            // within `extract_dir` above `Iris.app`) because `Iris.app` is moved out of staging.
            let scope_rel = rel
                .strip_prefix("Iris.app")
                .ok()
                .filter(|p| !p.as_os_str().is_empty());
            let target_rel =
                validate_relative_symlink_target(scope_rel.unwrap_or(&rel), &link_target)?;
            if let Some(inner) = scope_rel {
                bundle_symlink_map.insert(
                    fold_rel_path_key(inner),
                    (inner.to_path_buf(), target_rel.clone()),
                );
            }
            all_paths.push(rel.clone());
            symlink_map.insert(folded_key, (rel.clone(), target_rel.clone()));
            symlinks_ordered.push((rel, target_rel));
        } else if is_dir {
            if symlink_map.contains_key(&folded_key) || file_paths.contains(&folded_key) {
                return Err(invalid_archive(format!(
                    "ZIP directory collides with file or symlink: {raw_name}"
                )));
            }
            if let Some(existing) = dir_paths.get(&folded_key) {
                if existing != &rel {
                    return Err(invalid_archive(format!(
                        "case-colliding ZIP directory path: {raw_name}"
                    )));
                }
            } else {
                all_paths.push(rel.clone());
                dir_paths.insert(folded_key, rel);
            }
        } else {
            if seen_any {
                return Err(invalid_archive(format!(
                    "duplicate or colliding ZIP entry path: {raw_name}"
                )));
            }
            all_paths.push(rel);
            file_paths.insert(folded_key);
        }
    }

    check_no_file_or_symlink_ancestors(&all_paths, &symlink_map, &file_paths)?;
    validate_symlink_chains(&symlink_map)?;
    if !bundle_symlink_map.is_empty() {
        validate_symlink_chains(&bundle_symlink_map)?;
    }
    Ok(symlinks_ordered)
}

fn run_silent_cmd(bin: &str, args: &[&str], target: &Path) -> io::Result<std::process::ExitStatus> {
    Command::new(bin)
        .args(args)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

fn is_certificate_backed_requirement(req: &str) -> bool {
    req.contains("certificate ") || req.contains("anchor ")
}

pub(super) fn is_valid_macos_signing_requirement(req: &str) -> bool {
    !req.is_empty()
        && req.len() <= 2048
        && !req.chars().any(char::is_control)
        && req.contains("identifier \"")
        && !req.contains("cdhash")
}

/// Parses an explicit, certificate-backed designated requirement from `codesign -dr-`
/// stdout (e.g. Developer ID or Keychain-continuity self-signed certificate).
/// Commented ad-hoc `# designated => cdhash ...` lines return `None`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_designated_requirement(codesign_dr_stdout: &str) -> Option<String> {
    for line in codesign_dr_stdout.lines() {
        let trimmed = line.trim();
        if let Some(expr) = trimmed.strip_prefix("designated => ") {
            let expr = expr.trim();
            if is_valid_macos_signing_requirement(expr) && is_certificate_backed_requirement(expr) {
                return Some(expr.to_owned());
            }
            return None;
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn is_adhoc_designated_output(codesign_dr_stdout: &str) -> bool {
    codesign_dr_stdout
        .lines()
        .any(|line| line.trim().starts_with("# designated => "))
}

/// Resolves the macOS code-signing requirement that staged updates must satisfy:
/// - If the installed `.app` bundle has a certificate-backed designated requirement
///   (Developer ID or pinned self-signed continuity certificate), require that exact
///   designated requirement so local ad-hoc re-signing cannot bypass verification.
/// - If the installed `.app` is ad-hoc signed (local dev/test builds or first-time
///   transition to a continuity certificate), require the canonical Iris bundle identifier.
/// - If a signed installed `.app` (`Contents/_CodeSignature` present) fails `codesign -dr-`
///   or yields an unrecognized requirement, fail closed instead of downgrading.
pub(super) fn resolve_macos_signing_requirement(
    install_target: &InstallTargetKind,
) -> Result<String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = install_target;
        Ok(MACOS_DEFAULT_SIGNING_REQUIREMENT.to_owned())
    }
    #[cfg(target_os = "macos")]
    {
        let InstallTargetKind::MacAppBundle { app_bundle } = install_target else {
            return Ok(MACOS_DEFAULT_SIGNING_REQUIREMENT.to_owned());
        };
        if !app_bundle.join("Contents/_CodeSignature").exists() {
            return Ok(MACOS_DEFAULT_SIGNING_REQUIREMENT.to_owned());
        }
        let output = Command::new("/usr/bin/codesign")
            .arg("-dr-")
            .arg(app_bundle)
            .stdin(Stdio::null())
            .output()
            .context("failed to inspect installed macOS bundle signing requirement")?;
        if !output.status.success() {
            return Err(StageError::CodeSignatureInvalid.into());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(designated) = parse_macos_designated_requirement(&stdout) {
            return Ok(designated);
        }
        if is_adhoc_designated_output(&stdout) {
            return Ok(MACOS_DEFAULT_SIGNING_REQUIREMENT.to_owned());
        }
        Err(StageError::CodeSignatureInvalid.into())
    }
}

pub(super) fn resolve_macos_signing_requirement_for_handoff(
    app_bundle: &Path,
    staged_req: Option<&str>,
) -> Result<String> {
    let target_req = resolve_macos_signing_requirement(&InstallTargetKind::MacAppBundle {
        app_bundle: app_bundle.to_path_buf(),
    })?;
    match staged_req {
        None => Ok(target_req),
        Some(req) => {
            if !is_valid_macos_signing_requirement(req) {
                return Err(StageError::CodeSignatureInvalid.into());
            }
            if is_certificate_backed_requirement(&target_req) {
                if is_certificate_backed_requirement(req) && req != target_req {
                    return Err(StageError::CodeSignatureInvalid.into());
                }
                Ok(target_req)
            } else {
                Ok(req.to_owned())
            }
        }
    }
}

fn stage_macos_zip(
    archive_path: &Path,
    extract_dir: &Path,
    signing_requirement: &str,
    cancel: &CancelToken,
) -> Result<()> {
    extract_zip_pure_rust_with_root_cancel(archive_path, extract_dir, true, cancel)?;
    prepare_staged_macos_bundle(&extract_dir.join("Iris.app"), signing_requirement)
}

fn prepare_staged_macos_bundle(app_bundle: &Path, signing_requirement: &str) -> Result<()> {
    if cfg!(target_os = "macos") {
        let _ = run_silent_cmd("/usr/bin/xattr", &["-crs"], app_bundle);
    }
    verify_staged_macos_bundle(app_bundle, signing_requirement)
}

fn verify_staged_macos_bundle(app_bundle: &Path, signing_requirement: &str) -> Result<()> {
    if !is_valid_macos_signing_requirement(signing_requirement) {
        return Err(StageError::CodeSignatureInvalid.into());
    }
    ensure_no_symlink_ancestors(app_bundle, Path::new("Contents/MacOS/iris"))?;
    let macos_bin = app_bundle.join("Contents/MacOS/iris");
    require_regular_or_dir(
        &macos_bin,
        false,
        "update archive is missing Iris.app/Contents/MacOS/iris",
        "updated macOS executable must be a regular file",
    )?;
    verify_macho_executable(&macos_bin)?;
    if cfg!(target_os = "macos") {
        let requirement_arg = format!("={signing_requirement}");
        if !run_silent_cmd(
            "/usr/bin/codesign",
            &["--verify", "--deep", "--strict", "-R", &requirement_arg],
            app_bundle,
        )
        .context("failed to run codesign on updated app bundle")?
        .success()
        {
            return Err(StageError::CodeSignatureInvalid.into());
        }
    }
    Ok(())
}

/// The location, code-signing requirement, and canonical tree digest are all part of
/// the macOS cache and handoff contract, preventing local ad-hoc re-signing bypasses.
fn verify_cached_macos_bundle(
    stage_dir: &Path,
    payload: &Path,
    expected_payload_sha256: &str,
    signing_requirement: &str,
) -> Result<()> {
    let expected_sha = normalize_sha256_hex(expected_payload_sha256)
        .ok_or_else(|| invalid_archive("staged macOS update missing valid SHA-256 digest"))?;
    let rel = Path::new("extracted/Iris.app");
    if fs::symlink_metadata(stage_dir)
        .is_ok_and(|meta| iris_base::fs_util::is_symlink_or_reparse(&meta))
        || payload != stage_dir.join(rel)
    {
        return Err(invalid_archive("unexpected staged app location"));
    }
    ensure_no_symlink_ancestors(stage_dir, rel)?;
    require_regular_or_dir(
        payload,
        true,
        "missing staged macOS app bundle",
        "staged macOS app path is not a directory",
    )?;
    verify_staged_macos_bundle(payload, signing_requirement)?;
    let actual_tree = compute_dir_canonical_tree_sha256_with_symlinks(payload, true)?;
    if actual_tree != expected_sha {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha,
            actual: actual_tree,
        }
        .into());
    }
    Ok(())
}

fn verify_file_sha256_bounded(path: &Path, expected_sha256: &str, max_bytes: u64) -> Result<()> {
    let mut buf = [0u8; 64 * 1024];
    let (_, actual) = hash_regular_file_bounded(path, max_bytes, &mut buf, &CancelToken::new())
        .context("failed to verify staged update file")?;
    if actual != expected_sha256 {
        return Err(StageError::Sha256Mismatch {
            expected: expected_sha256.to_owned(),
            actual,
        }
        .into());
    }
    Ok(())
}

fn require_regular_or_dir(
    path: &Path,
    want_dir: bool,
    missing: &str,
    wrong: &str,
) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(|_| invalid_archive(missing))?;
    let ok = if want_dir {
        meta.file_type().is_dir()
    } else {
        meta.file_type().is_file()
    };
    if !ok || iris_base::fs_util::is_symlink_or_reparse(&meta) {
        return Err(invalid_archive(wrong));
    }
    Ok(meta)
}

fn verify_cached_windows_payload(
    kind: TargetAssetKind,
    stage_dir: &Path,
    payload: &Path,
    expected_payload_sha256: &str,
) -> Result<()> {
    let expected_sha = normalize_sha256_hex(expected_payload_sha256)
        .ok_or_else(|| invalid_archive("staged Windows update missing valid SHA-256 digest"))?;
    if fs::symlink_metadata(stage_dir)
        .is_ok_and(|meta| iris_base::fs_util::is_symlink_or_reparse(&meta))
    {
        return Err(invalid_archive(
            "staged update directory must not be a symlink",
        ));
    }
    match kind {
        TargetAssetKind::WindowsSetupExe => {
            let file_name = payload
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid_archive("unexpected staged Windows installer path"))?;
            if payload.parent() != Some(stage_dir) || !is_safe_single_filename(file_name) {
                return Err(invalid_archive(
                    "unexpected staged Windows installer location",
                ));
            }
            ensure_no_symlink_ancestors(stage_dir, Path::new(file_name))?;
            let meta = require_regular_or_dir(
                payload,
                false,
                "missing staged Windows installer",
                "staged Windows installer is not a regular file",
            )?;
            if meta.len() > MAX_ARCHIVE_BYTES {
                return Err(StageError::ArchiveTooLarge.into());
            }
            verify_pe_executable_magic(payload)?;
            verify_file_sha256_bounded(payload, &expected_sha, MAX_ARCHIVE_BYTES)
        }
        TargetAssetKind::WindowsPortableZip | TargetAssetKind::WindowsDirDelta => {
            let rel = Path::new("extracted/Iris");
            if payload != stage_dir.join(rel) {
                return Err(invalid_archive(
                    "unexpected staged Windows payload directory location",
                ));
            }
            ensure_no_symlink_ancestors(stage_dir, rel)?;
            require_regular_or_dir(
                payload,
                true,
                "missing staged Windows payload directory",
                "staged Windows payload path is not a directory",
            )?;
            ensure_no_symlink_ancestors(payload, Path::new("iris.exe"))?;
            let exe = payload.join("iris.exe");
            require_regular_or_dir(
                &exe,
                false,
                "staged Windows payload missing iris.exe",
                "staged Windows iris.exe is not a regular file",
            )?;
            verify_pe_executable_magic(&exe)?;
            let actual_tree = compute_dir_canonical_tree_sha256(payload)?;
            if actual_tree != expected_sha {
                return Err(StageError::Sha256Mismatch {
                    expected: expected_sha,
                    actual: actual_tree,
                }
                .into());
            }
            Ok(())
        }
        TargetAssetKind::MacAppZip => Err(invalid_archive(
            "macOS bundle passed to Windows payload verifier",
        )),
    }
}

fn verify_delta_delete_list_file(stage_dir: &Path, paths: &[String]) -> Result<()> {
    let expected = delta_delete_list(paths)?;
    if expected.is_empty() {
        return Ok(());
    }
    let rel = Path::new("delete-list.txt");
    ensure_no_symlink_ancestors(stage_dir, rel)?;
    let path = stage_dir.join(rel);
    let meta = require_regular_or_dir(
        &path,
        false,
        "missing delete-list.txt for staged Windows delta",
        "invalid Windows delta delete list",
    )?;
    if meta.len() != expected.len() as u64 {
        return Err(invalid_archive("invalid Windows delta delete list"));
    }
    verify_file_sha256_bounded(&path, &delete_list_sha256(&expected), meta.len())
}

impl StagedUpdate {
    /// Run on a background executor immediately before either a manual reveal
    /// or an automatic replacement. The swap helper still verifies its copy.
    pub fn verify_for_handoff(&self) -> Result<(), (UpdaterErrorKind, String)> {
        let result = (|| {
            if self.kind == TargetAssetKind::MacAppZip {
                let signing_req = self
                    .macos_signing_requirement
                    .as_deref()
                    .unwrap_or(MACOS_DEFAULT_SIGNING_REQUIREMENT);
                return verify_cached_macos_bundle(
                    &self.staging_dir,
                    &self.payload_path,
                    &self.payload_sha256,
                    signing_req,
                );
            }
            if self.kind == TargetAssetKind::WindowsDirDelta {
                verify_delta_delete_list_file(&self.staging_dir, &self.deleted_rel_paths)?;
            }
            verify_cached_windows_payload(
                self.kind,
                &self.staging_dir,
                &self.payload_path,
                &self.payload_sha256,
            )
        })();
        result.map_err(|err| (classify_download_error(&err), err.to_string()))
    }
}

fn stage_windows_portable_zip(
    archive_path: &Path,
    extract_dir: &Path,
    cancel: &CancelToken,
) -> Result<String> {
    extract_zip_pure_rust_with_root_cancel(archive_path, extract_dir, false, cancel)?;
    let nested_exe = extract_dir.join("Iris").join("iris.exe");
    if fs::symlink_metadata(&nested_exe).is_ok_and(|meta| meta.file_type().is_file()) {
        verify_pe_executable_magic(&nested_exe)?;
        return Ok("extracted/Iris".to_owned());
    }
    Err(invalid_archive(
        "Iris/iris.exe not found inside Windows portable update archive",
    ))
}

#[cfg(test)]
pub(super) fn extract_zip_pure_rust(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    extract_zip_pure_rust_with_root_cancel(archive_path, extract_dir, false, &CancelToken::new())
}

fn extract_zip_pure_rust_with_root_cancel(
    archive_path: &Path,
    extract_dir: &Path,
    require_mac_app_root: bool,
    cancel: &CancelToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(StageError::Cancelled.into());
    }
    let mut zip = open_zip_archive(archive_path, "ZIP archive")?;
    let symlinks = preflight_zip_archive(&mut zip, require_mac_app_root)?;
    let mut written_total = 0u64;
    let mut copy_buf = vec![0u8; 256 * 1024];

    // Pass 1: extract all directories and regular files (deferring symlinks to pass 2).
    for i in 0..zip.len() {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        let mut entry = zip.by_index(i).context("failed to read ZIP entry")?;
        let raw_name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| StageError::InvalidArchive("ZIP entry name is not valid UTF-8".into()))?;
        let rel = validate_relative_zip_path(raw_name)?;
        if rel.starts_with("__MACOSX") || entry.is_symlink() {
            continue;
        }
        ensure_no_symlink_ancestors(extract_dir, &rel)?;
        let dest = extract_dir.join(&rel);
        let is_dir = raw_name.ends_with('/') || entry.is_dir();
        if is_dir {
            fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = create_new_regular_file(&dest)?;
        let res: Result<()> = (|| {
            loop {
                let n = read_chunk_cancellable(&mut entry, &mut copy_buf, cancel)?;
                if n == 0 {
                    break;
                }
                written_total = written_total.saturating_add(n as u64);
                if written_total > MAX_EXTRACTED_BYTES {
                    return Err(invalid_archive("extracted ZIP size exceeds 512 MiB limit"));
                }
                out.write_all(&copy_buf[..n])?;
            }
            Ok(())
        })();
        drop(out);
        if let Err(err) = res {
            let _ = fs::remove_file(&dest);
            return Err(err);
        }
        apply_unix_mode(&dest, entry.unix_mode());
    }

    // Pass 2: create validated symlinks after all regular files and directories exist.
    for (rel, target_rel) in symlinks {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        if !rel.starts_with("__MACOSX") {
            create_validated_symlink(extract_dir, &rel, &target_rel, &rel.display().to_string())?;
        }
    }
    Ok(())
}

fn load_valid_ready_marker(
    stage_dir: &Path,
    version: &str,
    expected_sha: &str,
    expected_kind: TargetAssetKind,
    require_delta: bool,
    macos_signing_requirement: Option<&str>,
) -> Option<(PathBuf, ReadyMarker)> {
    const MAX_MARKER_BYTES: usize = 64 * 1024;
    let marker_path = stage_dir.join("ready.json");
    let marker_bytes =
        iris_base::fs_util::read_regular_file_bounded(&marker_path, MAX_MARKER_BYTES).ok()??;
    let marker: ReadyMarker =
        iris_base::bounded_json::decode(&marker_bytes, MAX_MARKER_BYTES).ok()?;
    if marker.version != version
        || marker.sha256 != expected_sha
        || marker.kind != expected_kind
        || marker.used_delta != require_delta
    {
        return None;
    }
    let rel = validate_relative_zip_path(&marker.payload_rel).ok()?;
    if marker.kind == TargetAssetKind::WindowsDirDelta {
        verify_delta_delete_list_file(stage_dir, &marker.deleted_rel_paths).ok()?;
    } else if !marker.deleted_rel_paths.is_empty() {
        return None;
    }
    let existing_payload = stage_dir.join(&rel);
    match expected_kind {
        TargetAssetKind::MacAppZip => {
            if require_delta && marker.payload_sha256 != expected_sha {
                return None;
            }
            let signing_req =
                macos_signing_requirement.unwrap_or(MACOS_DEFAULT_SIGNING_REQUIREMENT);
            // Recheck signature identity and canonical tree digest on the exact files we would install.
            verify_cached_macos_bundle(
                stage_dir,
                &existing_payload,
                &marker.payload_sha256,
                signing_req,
            )
            .ok()?;
        }
        TargetAssetKind::WindowsSetupExe
        | TargetAssetKind::WindowsDirDelta
        | TargetAssetKind::WindowsPortableZip => {
            if expected_kind != TargetAssetKind::WindowsPortableZip
                && marker.payload_sha256 != expected_sha
            {
                return None;
            }
            verify_cached_windows_payload(
                expected_kind,
                stage_dir,
                &existing_payload,
                &marker.payload_sha256,
            )
            .ok()?;
        }
    }
    Some((existing_payload, marker))
}

/// Spawns a detached OS process that waits for the current Iris process to exit,
/// replaces the application in place, cleans up staging files, and relaunches Iris.
pub fn spawn_in_place_relaunch(
    install_target: &InstallTargetKind,
    staged: &StagedUpdate,
) -> Result<()> {
    match install_target {
        InstallTargetKind::MacAppBundle { app_bundle } => {
            if staged.kind != TargetAssetKind::MacAppZip || !staged.payload_path.exists() {
                return Err(RelaunchError::MissingOrMismatchedMacPayload.into());
            }
            let payload_sha256 = normalize_sha256_hex(&staged.payload_sha256)
                .ok_or(RelaunchError::MissingOrMismatchedMacPayload)?;
            let signing_req = resolve_macos_signing_requirement_for_handoff(
                app_bundle,
                staged.macos_signing_requirement.as_deref(),
            )
            .map_err(|_| RelaunchError::MissingOrMismatchedMacPayload)?;
            spawn_macos_swap_helper(
                std::process::id(),
                app_bundle,
                &staged.payload_path,
                &staged.staging_dir,
                true,
                &payload_sha256,
                &signing_req,
            )
        }
        InstallTargetKind::WindowsInnoInstaller { app_dir, exe_path } => match staged.kind {
            TargetAssetKind::WindowsSetupExe if staged.payload_path.is_file() => {
                spawn_windows_swap_helper("inno", app_dir, exe_path, staged)
            }
            TargetAssetKind::WindowsDirDelta if staged.payload_path.is_dir() => {
                spawn_windows_swap_helper("dir_delta", app_dir, exe_path, staged)
            }
            _ => Err(RelaunchError::MissingOrMismatchedWindowsSetupPayload.into()),
        },
        InstallTargetKind::WindowsPortableDir { app_dir, exe_path } => match staged.kind {
            TargetAssetKind::WindowsPortableZip if staged.payload_path.is_dir() => {
                spawn_windows_swap_helper("portable", app_dir, exe_path, staged)
            }
            TargetAssetKind::WindowsDirDelta if staged.payload_path.is_dir() => {
                spawn_windows_swap_helper("dir_delta", app_dir, exe_path, staged)
            }
            _ => Err(RelaunchError::MissingOrMismatchedWindowsPortablePayload.into()),
        },
        InstallTargetKind::Unsupported { reason } => {
            Err(RelaunchError::UnsupportedTarget(reason.clone()).into())
        }
    }
}

pub(super) fn spawn_macos_swap_helper(
    wait_pid: u32,
    target_app: &Path,
    staged_app: &Path,
    stage_dir: &Path,
    relaunch_open: bool,
    payload_sha256: &str,
    signing_requirement: &str,
) -> Result<()> {
    let mut cmd = macos_swap_command(
        wait_pid,
        target_app,
        staged_app,
        stage_dir,
        relaunch_open,
        MACOS_WAIT_TICKS,
        payload_sha256,
        signing_requirement,
    );
    let log_path = set_swap_stdio(&mut cmd, stage_dir);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map_err(|err| RelaunchError::SpawnMacHelperFailed(err.to_string()))?;
    log::info!("Update swap helper started; log: {}", log_path.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn macos_swap_command(
    wait_pid: u32,
    target_app: &Path,
    staged_app: &Path,
    stage_dir: &Path,
    relaunch_open: bool,
    wait_ticks: u32,
    payload_sha256: &str,
    signing_requirement: &str,
) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(MACOS_SWAP_SCRIPT)
        .arg("iris-updater-swap")
        .arg(wait_pid.to_string())
        .arg(target_app)
        .arg(staged_app)
        .arg(stage_dir)
        .arg(if relaunch_open { "open" } else { "none" })
        .arg(wait_ticks.to_string())
        .arg(payload_sha256)
        .arg(signing_requirement);
    cmd
}

fn set_swap_stdio(cmd: &mut Command, stage_dir: &Path) -> PathBuf {
    let log_path = stage_dir.parent().unwrap_or(stage_dir).join("swap.log");
    cmd.stdin(Stdio::null());
    match create_truncated_regular_file(&log_path).and_then(|file| Ok((file.try_clone()?, file))) {
        Ok((stdout, stderr)) => {
            cmd.stdout(stdout).stderr(stderr);
        }
        Err(err) => {
            log::warn!("Cannot open swap log {}: {err}", log_path.display());
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    log_path
}

#[cfg(target_os = "windows")]
fn sweep_stale_staged_helpers(updates_root: &Path) {
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            remove_staged_helper_if_regular(&path, name);
        }
    }
}

#[cfg(target_os = "windows")]
fn stage_windows_swap_helper(app_dir: &Path, updates_root: &Path) -> Result<PathBuf> {
    let source = app_dir.join(WINDOWS_SWAP_HELPER_EXE);
    let (mut src_file, magic) =
        read_regular_header::<2>(&source, "Windows swap helper").map_err(|_| {
            StageError::InvalidArchive("Windows swap helper is missing or truncated".into())
        })?;
    if &magic != b"MZ" {
        return Err(invalid_archive(
            "Windows swap helper is not a valid PE executable",
        ));
    }
    fs::create_dir_all(updates_root).with_context(|| {
        format!(
            "failed to prepare update helper directory {}",
            updates_root.display()
        )
    })?;
    sweep_stale_staged_helpers(updates_root);
    let dest = updates_root.join(format!(
        "{WINDOWS_HELPER_STAGE_PREFIX}{}-{}.exe",
        std::process::id(),
        random_nonce_hex()
    ));
    let mut dst_file = create_new_regular_file(&dest).with_context(|| {
        format!(
            "failed to create staged Windows swap helper {}",
            dest.display()
        )
    })?;
    if let Err(err) = dst_file
        .write_all(&magic)
        .and_then(|()| io::copy(&mut src_file, &mut dst_file))
        .and_then(|_| dst_file.flush())
    {
        drop(dst_file);
        let _ = fs::remove_file(&dest);
        return Err(err).context("failed to copy Windows swap helper into update cache");
    }
    Ok(dest)
}

#[cfg(target_os = "windows")]
fn spawn_windows_swap_helper(
    mode: &str,
    app_dir: &Path,
    exe_path: &Path,
    staged: &StagedUpdate,
) -> Result<()> {
    let (log_path, _child) = spawn_windows_swap_helper_with_pid(
        mode,
        app_dir,
        exe_path,
        staged,
        std::process::id(),
        WINDOWS_WAIT_TICKS,
    )?;
    log::info!("Update swap helper started; log: {}", log_path.display());
    Ok(())
}

/// Copies `app_dir/iris-updater.exe` into the writable staging parent (unlocking the
/// installed copy so in-place swaps and Inno upgrades can replace it) and launches it
/// detached with `swap.log` redirected.
#[cfg(target_os = "windows")]
pub fn spawn_windows_swap_helper_with_pid(
    mode: &str,
    app_dir: &Path,
    exe_path: &Path,
    staged: &StagedUpdate,
    wait_pid: u32,
    wait_ticks: u32,
) -> Result<(PathBuf, std::process::Child)> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let updates_root = staged
        .staging_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(&staged.staging_dir);
    let staged_helper = stage_windows_swap_helper(app_dir, updates_root)
        .map_err(|err| RelaunchError::SpawnWindowsHelperFailed(err.to_string()))?;
    let mut cmd = match windows_swap_command(
        &staged_helper,
        mode,
        app_dir,
        exe_path,
        staged,
        wait_pid,
        wait_ticks,
    ) {
        Ok(cmd) => cmd,
        Err(err) => {
            let _ = fs::remove_file(&staged_helper);
            return Err(err);
        }
    };
    let log_path = set_swap_stdio(&mut cmd, &staged.staging_dir);
    let child = match cmd
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            let _ = fs::remove_file(&staged_helper);
            return Err(RelaunchError::SpawnWindowsHelperFailed(err.to_string()).into());
        }
    };
    Ok((log_path, child))
}

/// Builds the command invoking the native Rust `iris-updater.exe` swap helper.
pub fn windows_swap_command(
    helper_exe: &Path,
    mode: &str,
    app_dir: &Path,
    exe_path: &Path,
    staged: &StagedUpdate,
    wait_pid: u32,
    wait_ticks: u32,
) -> Result<Command> {
    let list = delta_delete_list(&staged.deleted_rel_paths)?;
    let mut cmd = Command::new(helper_exe);
    cmd.arg(WINDOWS_SWAP_APPLY_ARG)
        .env("IRIS_UPD_MODE", mode)
        .env("IRIS_UPD_PID", wait_pid.to_string())
        .env("IRIS_UPD_WAIT_TICKS", wait_ticks.to_string())
        .env("IRIS_UPD_SRC", &staged.payload_path)
        .env("IRIS_UPD_DST", app_dir)
        .env("IRIS_UPD_EXE", exe_path)
        .env("IRIS_UPD_STAGE", &staged.staging_dir)
        .env("IRIS_UPD_VERSION", &staged.version)
        .env("IRIS_UPD_DELETE_BYTES", list.len().to_string())
        .env("IRIS_UPD_DELETE_SHA256", delete_list_sha256(&list));
    Ok(cmd)
}

#[cfg(not(target_os = "windows"))]
fn spawn_windows_swap_helper(
    _mode: &str,
    _app_dir: &Path,
    _exe_path: &Path,
    _staged: &StagedUpdate,
) -> Result<()> {
    Err(RelaunchError::WindowsHelperOnlyOnWindows.into())
}

#[cfg(test)]
mod tests {
    use iris_base::rt::CancelToken;
    use ring::digest::{SHA256, digest};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;

    #[test]
    fn macos_swap_script_enforces_xattr_and_cache_cleanup() {
        // [CORE-6]: macOS swap script passes -crs to xattr (never follows symlinks).
        assert!(super::MACOS_SWAP_SCRIPT.contains("/usr/bin/xattr -crs "));
        assert!(!super::MACOS_SWAP_SCRIPT.contains("/usr/bin/xattr -cr "));
        assert!(super::MACOS_SWAP_SCRIPT.contains("clear_update_cache"));
        assert!(
            super::MACOS_SWAP_SCRIPT
                .contains("/usr/bin/codesign --verify --deep --strict -R \"=$SIGNING_REQ\"")
        );
        assert!(
            super::MACOS_SWAP_SCRIPT
                .contains("verify_payload_tree_sha256 \"$STAGE_LOCAL\" \"$PAYLOAD_SHA256\"")
        );
    }

    #[test]
    fn macos_designated_requirement_parser_enforces_certificate_backed_identities() {
        let continuity = "designated => identifier \"io.github.alpenl.iris\" and certificate leaf = H\"8c4a1cce839624724e778fbfd83b3cd77879bf2a\"\n";
        assert_eq!(
            super::parse_macos_designated_requirement(continuity).as_deref(),
            Some(
                "identifier \"io.github.alpenl.iris\" and certificate leaf = H\"8c4a1cce839624724e778fbfd83b3cd77879bf2a\""
            )
        );
        let dev_id = "designated => anchor apple generic and identifier \"io.github.alpenl.iris\" and certificate leaf[subject.OU] = \"ABCDE12345\"\n";
        assert!(super::parse_macos_designated_requirement(dev_id).is_some());

        // Ad-hoc output is commented `# designated => cdhash ...`, never parsed as cert-backed.
        let adhoc = "# designated => cdhash H\"175cc72b725f848237404e1a67d4eed9a7b5f599\"\n";
        assert!(super::parse_macos_designated_requirement(adhoc).is_none());
        assert!(super::is_adhoc_designated_output(adhoc));

        // Unconstrained or cdhash-only designated requirements are rejected.
        for bad in [
            "designated => always\n",
            "designated => cdhash H\"1234\"\n",
            "designated => identifier \"io.github.alpenl.iris\"\n",
        ] {
            assert!(
                super::parse_macos_designated_requirement(bad).is_none(),
                "{bad}"
            );
        }

        assert!(super::is_valid_macos_signing_requirement(
            super::MACOS_DEFAULT_SIGNING_REQUIREMENT
        ));
        for bad_req in [
            "",
            "always",
            "cdhash H\"1234\"",
            "identifier \"io.github.alpenl.iris\"\nmalicious",
        ] {
            assert!(
                !super::is_valid_macos_signing_requirement(bad_req),
                "{bad_req:?}"
            );
        }
    }

    #[test]
    fn extraction_stops_when_cancelled_after_download() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = super::extract_zip_pure_rust_with_root_cancel(
            Path::new("missing-update.zip"),
            Path::new("missing-update-extract"),
            false,
            &cancel,
        )
        .expect_err("cancelled extraction must stop before opening the archive");
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadCancelled
        );
    }

    fn download_spec<'a>(
        raw_url: &'a str,
        part_path: &'a Path,
        expected_sha256: &'a str,
        declared_asset_size: Option<u64>,
        allow_loopback_http: bool,
    ) -> super::VerifiedDownload<'a> {
        super::VerifiedDownload {
            raw_url,
            part_path,
            expected_sha256,
            declared_asset_size,
            allow_loopback_http,
        }
    }

    #[test]
    fn cancellation_during_payload_preparation_does_not_publish_ready_marker() {
        use std::io::{BufRead, BufReader};

        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/setup.exe", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for line in BufReader::new(&stream).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nMZ")
                .unwrap();
        });
        let sha = super::hex_encode(digest(&SHA256, b"MZ").as_ref());
        let cancel = CancelToken::new();
        let err = super::stage_update_transaction(
            &super::StageTransactionSpec {
                updates_root: root.path(),
                version: "0.0.5",
                file_name: "setup.exe",
                raw_url: &url,
                download_sha256: &sha,
                marker_sha256: &sha,
                declared_size: Some(2),
                staged_kind: super::TargetAssetKind::WindowsSetupExe,
                used_delta: false,
                allow_loopback_http: true,
                macos_signing_requirement: None,
            },
            &cancel,
            &mut |_, _| {},
            |_, archive| {
                super::verify_pe_executable_magic(archive)?;
                cancel.cancel();
                Ok(super::StagedPayload {
                    payload_rel: "setup.exe".into(),
                    payload_sha256: sha.clone(),
                    deleted_rel_paths: Vec::new(),
                })
            },
        )
        .expect_err("a cancelled payload cannot be marked ready");
        server.join().unwrap();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadCancelled
        );
        assert!(!root.path().join("v0.0.5/ready.json").exists());
    }

    #[test]
    fn transient_download_eof_retries_and_discards_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let body = (0..8192u32)
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        let expected = super::hex_encode(digest(&SHA256, &body).as_ref());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = Arc::clone(&attempts);
        let server_body = body.clone();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let attempt = server_attempts.fetch_add(1, Ordering::SeqCst);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                let slice = if attempt == 0 {
                    &server_body[..server_body.len() / 2]
                } else {
                    &server_body[..]
                };
                stream.write_all(slice).unwrap();
            }
        });

        let part = dir.path().join("asset.zip.part");
        let url = format!("http://{address}/asset.zip");
        super::stream_download_verified(
            &download_spec(&url, &part, &expected, Some(body.len() as u64), true),
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .expect("a transient truncated response must be retried");
        server.join().unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(std::fs::read(&part).unwrap(), body);
    }

    #[test]
    fn download_open_stream_timeout_and_cancel_classify_strictly_without_post_deadline_retries() {
        use super::UpdaterErrorKind::{DownloadCancelled, DownloadTimeout};
        use iris_base::rt::RetryPolicy;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("asset.zip.part");
        let sha = "a".repeat(64);

        // The deadline can expire before connect. Never block in accept after
        // the client has returned, and count every connection, including retries.
        for (name, timeout, expected, connections) in [
            ("expired", Duration::ZERO, DownloadTimeout, 0),
            ("stalled", Duration::from_millis(500), DownloadTimeout, 1),
            ("cancel", Duration::from_secs(5), DownloadCancelled, 1),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/{name}.zip", listener.local_addr().unwrap());
            let cancel = CancelToken::new();
            thread::scope(|scope| {
                let client = scope.spawn(|| {
                    super::stream_download_verified_with_policy(
                        &download_spec(&url, &part, &sha, Some(16), true),
                        &cancel,
                        RetryPolicy {
                            max_attempts: 3,
                            timeout,
                            backoff: Duration::from_millis(250),
                        },
                        &mut |_, _| {},
                    )
                    .expect_err("a server that sends no headers cannot succeed")
                });
                let end = Instant::now() + timeout + Duration::from_secs(1);
                let mut stalled = Vec::new();
                loop {
                    let finished = client.is_finished();
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if expected == DownloadCancelled {
                                stream.set_nonblocking(false).unwrap();
                                stream
                                    .set_read_timeout(Some(Duration::from_secs(2)))
                                    .unwrap();
                                let mut method = [0; 3];
                                stream.read_exact(&mut method).unwrap();
                                assert_eq!(&method, b"GET");
                                cancel.cancel();
                            }
                            stalled.push(stream);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if finished {
                                break;
                            }
                            if Instant::now() >= end {
                                cancel.cancel();
                                panic!("{name} download did not finish");
                            }
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("accept {name} download: {e}"),
                    }
                }
                let err = client.join().unwrap();
                assert_eq!(super::classify_download_error(&err), expected, "{name}");
                assert_eq!(stalled.len(), connections, "{name}");
            });
        }

        // Untrusted URL and local disk errors are classified non-retryable.
        let started = Instant::now();
        let err = super::stream_download_verified_with_policy(
            &download_spec(
                "https://evil.invalid/update.zip",
                &part,
                &sha,
                Some(16),
                false,
            ),
            &CancelToken::new(),
            RetryPolicy {
                max_attempts: 3,
                timeout: Duration::from_secs(10),
                backoff: Duration::from_secs(2),
            },
            &mut |_, _| {},
        )
        .expect_err("untrusted URL must fail immediately without backoff");
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadOrVerifyFailed
        );
        assert!(started.elapsed() < Duration::from_millis(500));

        for non_retryable in [
            super::DownloadAttemptError::Transport(super::HttpRequestError::Proxy(
                iris_base::net::http_client::proxy::HttpConnectRejected { status: 407 },
            )),
            super::DownloadAttemptError::Transport(super::HttpRequestError::Io(
                iris_base::net::http_client::HttpPhase::TlsHandshake,
                std::io::ErrorKind::InvalidData,
            )),
            super::DownloadAttemptError::NonRetryable(anyhow::anyhow!("ENOSPC")),
            super::DownloadAttemptError::Stage(super::StageError::Timeout),
        ] {
            assert!(!non_retryable.retryable());
        }
    }

    fn write_marker(
        dir: &Path,
        sha: &str,
        payload_sha: &str,
        kind: super::TargetAssetKind,
        payload_rel: &str,
        used_delta: bool,
        deleted: &[&str],
    ) {
        let marker = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: sha.into(),
            payload_sha256: payload_sha.into(),
            kind,
            payload_rel: payload_rel.into(),
            used_delta,
            deleted_rel_paths: deleted.iter().map(|s| (*s).to_owned()).collect(),
        };
        std::fs::write(dir.join("ready.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
    }

    fn staged_update(
        kind: super::TargetAssetKind,
        staging_dir: &Path,
        payload_path: &Path,
        payload_sha256: &str,
    ) -> super::StagedUpdate {
        super::StagedUpdate {
            version: "1.0.0".into(),
            kind,
            staging_dir: staging_dir.to_path_buf(),
            payload_path: payload_path.to_path_buf(),
            payload_sha256: payload_sha256.into(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
            macos_signing_requirement: None,
        }
    }

    #[test]
    fn ready_marker_rejects_traversal_payload_and_unsafe_delete_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("stage");
        std::fs::create_dir_all(&dir).unwrap();
        let sha = "a".repeat(64);
        std::fs::write(tmp.path().join("iris-outside-probe"), b"x").unwrap();

        let make_marker = |s, ps, k, r, d, del| write_marker(&dir, s, ps, k, r, d, del);

        let mac_kind = super::TargetAssetKind::MacAppZip;
        make_marker(&sha, &sha, mac_kind, "../iris-outside-probe", false, &[]);
        assert!(
            super::load_valid_ready_marker(&dir, "1.0.0", &sha, mac_kind, false, None).is_none()
        );

        let payload_dir = dir.join("extracted/Iris");
        std::fs::create_dir_all(&payload_dir).unwrap();
        std::fs::write(payload_dir.join("iris.exe"), b"MZ-valid-pe").unwrap();
        let tree_sha = super::compute_dir_canonical_tree_sha256(&payload_dir).unwrap();

        let kind = super::TargetAssetKind::WindowsDirDelta;
        let check_delta =
            || super::load_valid_ready_marker(&dir, "1.0.0", &tree_sha, kind, true, None);
        make_marker(
            &tree_sha,
            &tree_sha,
            kind,
            "extracted/Iris",
            true,
            &["../../etc/passwd"],
        );
        assert!(check_delta().is_none());

        make_marker(
            &tree_sha,
            &tree_sha,
            kind,
            "extracted/Iris",
            true,
            &["old.dll"],
        );
        assert!(check_delta().is_none());
        std::fs::write(dir.join("delete-list.txt"), "old.dll\n").unwrap();
        assert!(check_delta().is_some());

        let legacy = serde_json::json!({
            "version": "1.0.0", "sha256": tree_sha, "kind": "windows_dir_delta",
            "payload_rel": "extracted/Iris", "used_delta": true, "deleted_rel_paths": ["old.dll"]
        });
        std::fs::write(dir.join("ready.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(check_delta().is_none());
    }

    #[test]
    fn windows_cached_payload_and_handoff_detect_tampering_across_all_kinds() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let set_marker = |sha: &str, psha: &str, kind: super::TargetAssetKind, rel: &str| {
            write_marker(dir, sha, psha, kind, rel, false, &[]);
        };

        let (setup_bytes, setup_name) = (
            b"MZ-installer-payload",
            "Iris-1.0.0-windows-x86_64-setup.exe",
        );
        let setup_path = dir.join(setup_name);
        std::fs::write(&setup_path, setup_bytes).unwrap();
        let setup_sha = super::hex_encode(digest(&SHA256, setup_bytes).as_ref());
        let setup_kind = super::TargetAssetKind::WindowsSetupExe;
        set_marker(&setup_sha, &setup_sha, setup_kind, setup_name);
        assert!(
            super::load_valid_ready_marker(dir, "1.0.0", &setup_sha, setup_kind, false, None)
                .is_some()
        );
        let staged_setup = staged_update(setup_kind, dir, &setup_path, &setup_sha);
        assert!(staged_setup.verify_for_handoff().is_ok());

        std::fs::write(&setup_path, b"MZ-tampered-payload!").unwrap();
        assert!(
            super::load_valid_ready_marker(dir, "1.0.0", &setup_sha, setup_kind, false, None)
                .is_none()
        );
        assert_eq!(
            staged_setup.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::Sha256Mismatch
        );

        let portable_dir = dir.join("extracted/Iris");
        std::fs::create_dir_all(&portable_dir).unwrap();
        std::fs::write(portable_dir.join("iris.exe"), b"MZ-portable").unwrap();
        std::fs::write(portable_dir.join("mpv-2.dll"), b"dll-bytes").unwrap();
        let (tree_sha, zip_sha) = (
            super::compute_dir_canonical_tree_sha256(&portable_dir).unwrap(),
            "c".repeat(64),
        );
        let pkind = super::TargetAssetKind::WindowsPortableZip;
        set_marker(&zip_sha, &tree_sha, pkind, "extracted/Iris");
        assert!(
            super::load_valid_ready_marker(dir, "1.0.0", &zip_sha, pkind, false, None).is_some()
        );
        let staged_portable = staged_update(pkind, dir, &portable_dir, &tree_sha);
        assert!(staged_portable.verify_for_handoff().is_ok());

        std::fs::write(portable_dir.join("mpv-2.dll"), b"evil-dll!").unwrap();
        assert!(
            super::load_valid_ready_marker(dir, "1.0.0", &zip_sha, pkind, false, None).is_none()
        );
        assert_eq!(
            staged_portable.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::Sha256Mismatch
        );

        std::fs::write(portable_dir.join("iris.exe"), b"NOT_PE").unwrap();
        assert_eq!(
            staged_portable.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::InvalidArchive
        );
    }

    #[test]
    fn download_aborts_immediately_when_stream_exceeds_declared_asset_size() {
        let tmp = tempfile::tempdir().unwrap();
        let part = tmp.path().join("oversized.part");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/big.bin", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = stream.read(&mut req);
            let body = vec![0xABu8; 4096];
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body);
        });
        let err = super::stream_download_verified_with_policy(
            &download_spec(&url, &part, &"0".repeat(64), Some(64), true),
            &CancelToken::new(),
            iris_base::rt::RetryPolicy {
                max_attempts: 1,
                timeout: std::time::Duration::from_secs(5),
                backoff: std::time::Duration::ZERO,
            },
            &mut |_, _| {},
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::SizeMismatch
        );
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn update_file_helpers_reject_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        let link = dir.path().join("payload");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(super::open_regular_nofollow(&link).is_err());
        assert!(super::create_new_regular_file(&link).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn extract_zip_pure_rust_caps_oversized_symlink_target() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bomb.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            writer
                .add_symlink(
                    "Iris.app/link",
                    "a/".repeat(3000),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        let out_dir = dir.path().join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let err = super::extract_zip_pure_rust(&zip_path, &out_dir).unwrap_err();
        assert!(err.to_string().contains("4096"), "got: {err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn stage_update_transaction_rejects_symlink_stage_dir_and_updates_root() {
        let dir = tempfile::tempdir().unwrap();
        let payload_bytes = b"MZ\x90\x00fake-setup-installer-bytes";
        let payload_sha =
            super::hex_encode(ring::digest::digest(&super::SHA256, payload_bytes).as_ref());

        let serve_once = |body: Vec<u8>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while std::time::Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut req = [0u8; 512];
                            let _ = stream.read(&mut req);
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(&body);
                            return;
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(_) => return,
                    }
                }
            });
            (
                format!("http://{addr}/Iris-0.0.99-windows-x86_64-setup.exe"),
                handle,
            )
        };

        let make_info_and_asset = |url: String| {
            let asset = super::ReleaseAssetSpec {
                name: "Iris-0.0.99-windows-x86_64-setup.exe".into(),
                url,
                sha256: payload_sha.clone(),
                size: Some(payload_bytes.len() as u64),
                kind: super::TargetAssetKind::WindowsSetupExe,
            };
            let info = super::ReleaseUpdateInfo {
                version: "0.0.99".into(),
                tag: "v0.0.99".into(),
                html_url: "https://github.com/Alpenl/iris/releases/tag/v0.0.99".into(),
                notes: String::new(),
                published_at: None,
                asset: Some(asset.clone()),
                delta: None,
            };
            (info, asset)
        };

        let target = super::InstallTargetKind::WindowsInnoInstaller {
            app_dir: dir.path().join("install"),
            exe_path: dir.path().join("install/iris.exe"),
        };

        // Counterexample 1: stage_dir is a symlink to an external directory.
        let updates_root = dir.path().join("updates-stage-link");
        let outside = dir.path().join("outside-target");
        std::fs::create_dir_all(&updates_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, updates_root.join("v0.0.99")).unwrap();
        let (url, server) = serve_once(payload_bytes.to_vec());
        let (info, asset) = make_info_and_asset(url);
        let err = super::download_and_stage_update(
            &updates_root,
            &target,
            &info,
            &asset,
            true,
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::InvalidArchive,
            "symlink stage_dir must fail closed: {err:#}"
        );
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            0,
            "symlink target directory must remain completely untouched"
        );
        let _ = server.join();

        // Counterexample 2: dangling symlink at stage_dir.
        let updates_dangling = dir.path().join("updates-dangling");
        let dangling_target = dir.path().join("never-created");
        std::fs::create_dir_all(&updates_dangling).unwrap();
        std::os::unix::fs::symlink(&dangling_target, updates_dangling.join("v0.0.99")).unwrap();
        let (info2, asset2) = make_info_and_asset("http://127.0.0.1:18080/unused.exe".into());
        let err = super::download_and_stage_update(
            &updates_dangling,
            &target,
            &info2,
            &asset2,
            true,
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::InvalidArchive
        );
        assert!(!dangling_target.exists());

        // Counterexample 3: updates_root itself is a symlink.
        let outside_root = dir.path().join("outside-root");
        std::fs::create_dir_all(&outside_root).unwrap();
        let root_link = dir.path().join("updates-root-link");
        std::os::unix::fs::symlink(&outside_root, &root_link).unwrap();
        let err = super::download_and_stage_update(
            &root_link,
            &target,
            &info2,
            &asset2,
            true,
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::InvalidArchive
        );
        assert_eq!(std::fs::read_dir(&outside_root).unwrap().count(), 0);

        // Counterexample 4: regular file occupying stage_dir path.
        let updates_file = dir.path().join("updates-file");
        std::fs::create_dir_all(&updates_file).unwrap();
        std::fs::write(updates_file.join("v0.0.99"), b"keep-me").unwrap();
        let err = super::download_and_stage_update(
            &updates_file,
            &target,
            &info2,
            &asset2,
            true,
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::InvalidArchive
        );
        assert_eq!(
            std::fs::read(updates_file.join("v0.0.99")).unwrap(),
            b"keep-me"
        );

        // Normal control: real directory stages cleanly.
        let updates_clean = dir.path().join("updates-clean");
        let (clean_url, clean_server) = serve_once(payload_bytes.to_vec());
        let (clean_info, clean_asset) = make_info_and_asset(clean_url);
        let staged = super::download_and_stage_update(
            &updates_clean,
            &target,
            &clean_info,
            &clean_asset,
            true,
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .expect("real directory staging must succeed");
        clean_server.join().unwrap();
        assert_eq!(staged.version, "0.0.99");
        assert!(staged.staging_dir.join("ready.json").is_file());
    }
}
