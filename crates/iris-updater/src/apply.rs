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
    DeltaReconstructExpectation, check_no_file_or_symlink_ancestors,
    compute_dir_canonical_tree_sha256, ensure_no_symlink_ancestors, fold_rel_path_key, hex_encode,
    reconstruct_from_delta_zip_with_cancel, sanitize_delete_rel_path, validate_symlink_chains,
};
use super::manifest::{HttpRequestError, normalize_sha256_hex, parse_trusted_update_url};
use super::{
    DeltaTargetKind, FallbackReason, MAX_EXTRACTED_BYTES, MAX_SYMLINK_TARGET_BYTES,
    MAX_ZIP_ENTRIES, ReleaseAssetSpec, ReleaseDeltaSpec, ReleaseUpdateInfo, ReplacementCapability,
    StageError, StagedUpdate, TargetAssetKind, UpdaterErrorKind, create_new_regular_file,
    create_truncated_regular_file, open_regular_nofollow, parse_semver, probe_dir_writable,
    validate_relative_symlink_target, validate_relative_zip_path,
};

const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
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

pub(super) const MACOS_SWAP_SCRIPT: &str = r#"set -eu
PID="$1"
TARGET_APP="$2"
STAGED_APP="$3"
STAGE_DIR="$4"
RELAUNCH_MODE="$5"
WAIT_TICKS="$6"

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

rollback() {
  if [ -e "$BACKUP_APP" ]; then
    if [ -e "$TARGET_APP" ] || [ -L "$TARGET_APP" ] || ! mv "$BACKUP_APP" "$TARGET_APP"; then
      echo "Rollback incomplete; original backup preserved at: $BACKUP_APP" >&2
    else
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
if [ -L "$STAGE_LOCAL" ] || ! /usr/bin/codesign --verify --deep --strict "$STAGE_LOCAL"; then
  echo "Update aborted: staged bundle signature invalid, original application unchanged" >&2
  rollback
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
else
  echo "Update replacement failed at: $TARGET_APP" >&2
  rollback
fi
"#;

#[cfg(any(target_os = "windows", test))]
pub(super) const WINDOWS_SWAP_PS1: &str = r#"
$ErrorActionPreference = 'Stop'
$sw = [System.Diagnostics.Stopwatch]::StartNew()
try {
  $targetPid = [int]$env:IRIS_UPD_PID
  $waitTicks = [int]$env:IRIS_UPD_WAIT_TICKS
  [Console]::Out.WriteLine(('Starting Windows update swap (mode={0}, pid={1}, dst={2})' -f $env:IRIS_UPD_MODE, $targetPid, $env:IRIS_UPD_DST))
  $waitMs = $waitTicks * 100
  $stillAlive = $false
  try {
    $oldProc = [System.Diagnostics.Process]::GetProcessById($targetPid)
    try {
      if (-not $oldProc.WaitForExit($waitMs)) { $stillAlive = $true }
    } finally {
      $oldProc.Dispose()
    }
  } catch [System.ArgumentException] {
  } catch {
    $maxSteps = $waitTicks * 2
    for ($i = 0; $i -lt $maxSteps; $i++) {
      if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) { break }
      Start-Sleep -Milliseconds 50
    }
    if (Get-Process -Id $targetPid -ErrorAction SilentlyContinue) { $stillAlive = $true }
  }
  if ($stillAlive) {
    [Console]::Error.WriteLine(('Update aborted: PID {0} still running after {1} seconds; installation directory unchanged; staging directory: {2}' -f $targetPid, ($waitTicks / 10.0), $env:IRIS_UPD_STAGE))
    exit 2
  }
  [Console]::Out.WriteLine(('Old process exited ({0} ms)' -f $sw.ElapsedMilliseconds))
  $backupRoot = Split-Path -Parent $env:IRIS_UPD_STAGE
  if (-not $backupRoot) { $backupRoot = $env:IRIS_UPD_STAGE }
  $swapNonce = [Guid]::NewGuid().ToString('N')
  $backupDir = $null
  $cleanupStage = $null
  function Clear-UpdateCache([string]$cacheRoot) {
    if ([string]::IsNullOrWhiteSpace($cacheRoot)) { return }
    $fullRoot = [System.IO.Path]::GetFullPath($cacheRoot).TrimEnd('\', '/')
    $volumeRoot = [System.IO.Path]::GetPathRoot($fullRoot).TrimEnd('\', '/')
    if ([string]::IsNullOrWhiteSpace($fullRoot) -or $fullRoot -eq $volumeRoot) {
      [Console]::Error.WriteLine(('Update cache cleanup skipped for unsafe root: {0}' -f $fullRoot))
      return
    }
    if (-not [System.IO.Directory]::Exists($fullRoot)) { return }
    foreach ($entry in [System.IO.Directory]::GetFileSystemEntries($fullRoot)) {
      if ([System.IO.Path]::GetFileName($entry).Equals('swap.log', [System.StringComparison]::OrdinalIgnoreCase)) {
        continue
      }
      $removed = $false
      for ($attempt = 0; $attempt -lt 5; $attempt++) {
        try {
          if ([System.IO.Directory]::Exists($entry)) {
            [System.IO.Directory]::Delete($entry, $true)
          } elseif ([System.IO.File]::Exists($entry)) {
            [System.IO.File]::SetAttributes($entry, [System.IO.FileAttributes]::Normal)
            [System.IO.File]::Delete($entry)
          }
          $removed = $true
          break
        } catch {
          if ($attempt -lt 4) { Start-Sleep -Milliseconds 100 }
        }
      }
      if (-not $removed -and ([System.IO.Directory]::Exists($entry) -or [System.IO.File]::Exists($entry))) {
        [Console]::Error.WriteLine(('Update cache entry preserved after cleanup retries: {0}' -f $entry))
      }
    }
  }
  if ($env:IRIS_UPD_MODE -eq 'inno') {
    $installerPsi = New-Object System.Diagnostics.ProcessStartInfo
    $installerPsi.FileName = $env:IRIS_UPD_SRC
    $installerPsi.Arguments = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR=' + [char]34 + $env:IRIS_UPD_DST + [char]34
    $installerPsi.UseShellExecute = $true
    $installerPsi.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    [Console]::Out.WriteLine(('Running Inno installer: {0}' -f $env:IRIS_UPD_SRC))
    $installer = [System.Diagnostics.Process]::Start($installerPsi)
    if ($null -eq $installer) {
      [Console]::Error.WriteLine(('Inno installer failed to start (no process handle); staging directory preserved: {0}' -f $env:IRIS_UPD_STAGE))
      exit 3
    }
    $null = $installer.Handle
    $installer.WaitForExit()
    $installerExitCode = $installer.ExitCode
    [Console]::Out.WriteLine(('Inno installer exited with code: {0}' -f $installerExitCode))
    if ($null -eq $installerExitCode -or $installerExitCode -ne 0) {
      $codeText = if ($null -eq $installerExitCode) { 'null' } else { [string]$installerExitCode }
      [Console]::Error.WriteLine(('Inno installer failed with exit code {0}; staging directory preserved: {1}' -f $codeText, $env:IRIS_UPD_STAGE))
      exit 3
    }
  } else {
    function Move-OrCopyFile([string]$srcFile, [string]$dstFile, [bool]$useMove) {
      $parent = [System.IO.Path]::GetDirectoryName($dstFile)
      if ($parent -and -not [System.IO.Directory]::Exists($parent)) {
        [System.IO.Directory]::CreateDirectory($parent) | Out-Null
      }
      for ($attempt = 0; $attempt -lt 20; $attempt++) {
        try {
          if ([System.IO.File]::Exists($dstFile)) {
            [System.IO.File]::SetAttributes($dstFile, [System.IO.FileAttributes]::Normal)
            if ($useMove) { [System.IO.File]::Delete($dstFile) }
          }
          if ($useMove) {
            try {
              [System.IO.File]::Move($srcFile, $dstFile)
            } catch [System.IO.IOException] {
              if (($_.Exception.HResult -band 0xFFFF) -eq 17) {
                [System.IO.File]::Copy($srcFile, $dstFile, $true)
                [System.IO.File]::SetAttributes($srcFile, [System.IO.FileAttributes]::Normal)
                [System.IO.File]::Delete($srcFile)
              } else {
                throw
              }
            }
          } else {
            [System.IO.File]::Copy($srcFile, $dstFile, $true)
          }
          return
        } catch {
          if ($attempt -eq 19) { throw }
          Start-Sleep -Milliseconds 25
        }
      }
    }
    function Move-DirWithRetry([string]$srcDir, [string]$dstDir) {
      for ($attempt = 0; $attempt -lt 20; $attempt++) {
        try {
          [System.IO.Directory]::Move($srcDir, $dstDir)
          return
        } catch {
          if ($attempt -eq 19) { throw }
          Start-Sleep -Milliseconds 25
        }
      }
    }
    function Remove-EmptyDirs([string]$dirPath) {
      if (-not [System.IO.Directory]::Exists($dirPath)) { return }
      foreach ($sub in [System.IO.Directory]::GetDirectories($dirPath)) {
        Remove-EmptyDirs $sub
      }
      if ([System.IO.Directory]::GetFileSystemEntries($dirPath).Length -eq 0) {
        [System.IO.Directory]::Delete($dirPath, $false)
      }
    }
    function Restore-TreeLiteral([string]$src, [string]$dst, [bool]$useMove, [ref]$okRef) {
      if (-not [System.IO.Directory]::Exists($src)) { return }
      try {
        if (-not [System.IO.Directory]::Exists($dst)) {
          [System.IO.Directory]::CreateDirectory($dst) | Out-Null
        }
      } catch {
        $okRef.Value = $false
        [Console]::Error.WriteLine(('Rollback failed to create directory {0}: {1}' -f $dst, $_.Exception.Message))
        return
      }
      foreach ($dir in [System.IO.Directory]::EnumerateDirectories($src)) {
        $target = [System.IO.Path]::Combine($dst, [System.IO.Path]::GetFileName($dir))
        Restore-TreeLiteral $dir $target $useMove $okRef
      }
      foreach ($file in [System.IO.Directory]::EnumerateFiles($src)) {
        $target = [System.IO.Path]::Combine($dst, [System.IO.Path]::GetFileName($file))
        try {
          Move-OrCopyFile $file $target $useMove
        } catch {
          $okRef.Value = $false
          [Console]::Error.WriteLine(('Rollback failed to restore file {0}: {1}' -f $target, $_.Exception.Message))
        }
      }
    }
    function Apply-TreeFast([string]$src, [string]$dst, [string]$bak, [bool]$useMove, [System.Collections.ArrayList]$swappedList, [string]$dirBakRoot) {
      if (-not [System.IO.Directory]::Exists($dst)) {
        [System.IO.Directory]::CreateDirectory($dst) | Out-Null
      }
      foreach ($dir in [System.IO.Directory]::EnumerateDirectories($src)) {
        $name = [System.IO.Path]::GetFileName($dir)
        $target = [System.IO.Path]::Combine($dst, $name)
        $bakTarget = [System.IO.Path]::Combine($bak, $name)
        $movedDir = $false
        if ($useMove) {
          try {
            if ([System.IO.Directory]::Exists($target)) {
              $dirBak = [System.IO.Path]::Combine($dirBakRoot, ([string]$swappedList.Count))
              [System.IO.Directory]::Move($target, $dirBak)
              $null = $swappedList.Add(@('dir_bak', $dirBak, $target))
            }
            [System.IO.Directory]::Move($dir, $target)
            $null = $swappedList.Add(@('dir_new', $dir, $target))
            $movedDir = $true
          } catch {
            if ($swappedList.Count -gt 0) {
              $last = $swappedList[$swappedList.Count - 1]
              if ($last[0] -eq 'dir_bak' -and $last[2] -eq $target -and [System.IO.Directory]::Exists($last[1]) -and -not [System.IO.Directory]::Exists($target)) {
                try {
                  [System.IO.Directory]::Move($last[1], $target)
                  $swappedList.RemoveAt($swappedList.Count - 1)
                } catch { }
              }
            }
          }
        }
        if (-not $movedDir) {
          Apply-TreeFast $dir $target $bakTarget $useMove $swappedList $dirBakRoot
        }
      }
      foreach ($file in [System.IO.Directory]::EnumerateFiles($src)) {
        $name = [System.IO.Path]::GetFileName($file)
        $target = [System.IO.Path]::Combine($dst, $name)
        $bakTarget = [System.IO.Path]::Combine($bak, $name)
        if ([System.IO.File]::Exists($target)) {
          if (-not [System.IO.File]::Exists($bakTarget)) {
            Move-OrCopyFile $target $bakTarget $useMove
          }
        }
        Move-OrCopyFile $file $target $useMove
        $null = $swappedList.Add(@('file', $file, $target))
      }
    }
    $backupDir = [System.IO.Path]::Combine($backupRoot, ('.iris-backup-' + $PID + '-' + $swapNonce))
    if (Test-Path -LiteralPath $backupDir) {
      throw ('Update aborted: backup directory already exists: ' + $backupDir)
    }
    $fileBackupDir = [System.IO.Path]::Combine($backupDir, 'f')
    $dirBackupDir = [System.IO.Path]::Combine($backupDir, 'd')
    [System.IO.Directory]::CreateDirectory($fileBackupDir) | Out-Null
    [System.IO.Directory]::CreateDirectory($dirBackupDir) | Out-Null
    $dstFull = [System.IO.Path]::GetFullPath($env:IRIS_UPD_DST).TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $bakFull = [System.IO.Path]::GetFullPath($backupDir)
    $sameVol = [System.IO.Path]::GetPathRoot($dstFull).Equals([System.IO.Path]::GetPathRoot($bakFull), [System.StringComparison]::OrdinalIgnoreCase)
    if ($sameVol -and [System.IO.Directory]::Exists($env:IRIS_UPD_DST)) {
      $probeSrc = [System.IO.Path]::Combine($backupDir, ('.iris-vol-probe-' + $PID + '-' + $swapNonce))
      $probeDst = [System.IO.Path]::Combine($env:IRIS_UPD_DST, ('.iris-vol-probe-' + $PID + '-' + $swapNonce))
      try {
        [System.IO.File]::WriteAllText($probeSrc, '1')
        [System.IO.File]::Move($probeSrc, $probeDst)
        [System.IO.File]::Delete($probeDst)
      } catch {
        $sameVol = $false
      } finally {
        try { if ([System.IO.File]::Exists($probeSrc)) { [System.IO.File]::Delete($probeSrc) } } catch { }
        try { if ([System.IO.File]::Exists($probeDst)) { [System.IO.File]::Delete($probeDst) } } catch { }
      }
    }
    $swapped = New-Object System.Collections.ArrayList
    try {
      if (-not [System.IO.Directory]::Exists($env:IRIS_UPD_SRC)) {
        throw ('Staged payload directory missing: ' + $env:IRIS_UPD_SRC)
      }
      if ($env:IRIS_UPD_MODE -eq 'dir_delta') {
        # The helper waits for Iris to exit. Verify and consume one bounded
        # snapshot against the expected bytes passed by the launching process.
        $expectedBytes = [int]$env:IRIS_UPD_DELETE_BYTES
        if ($expectedBytes -gt 0) {
          $listPath = [System.IO.Path]::Combine($env:IRIS_UPD_STAGE, 'delete-list.txt')
          $stream = [System.IO.File]::OpenRead($listPath)
          try {
            if ($stream.Length -ne $expectedBytes) { throw 'Delta delete list size changed' }
            $bytes = [System.IO.BinaryReader]::new($stream).ReadBytes($expectedBytes)
          } finally { $stream.Dispose() }
          $sha = [System.Security.Cryptography.SHA256]::Create()
          try {
            $actual = [System.BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '')
          } finally { $sha.Dispose() }
          if ($actual -ne $env:IRIS_UPD_DELETE_SHA256) { throw 'Delta delete list changed' }
          [System.Text.Encoding]::UTF8.GetString($bytes).Split([char]10) | ForEach-Object {
            $rel = $_
            if (-not $rel) { return }
            $norm = $rel.Replace('/', [System.IO.Path]::DirectorySeparatorChar)
            $lc = $norm.ToLowerInvariant()
            if ($lc -eq 'unins000.exe' -or $lc -eq 'unins000.dat' -or $lc -eq 'unins001.exe' -or $lc -eq 'unins001.dat') { return }
            $cand = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($env:IRIS_UPD_DST, $norm))
            $candName = [System.IO.Path]::GetFileName($cand).ToLowerInvariant()
            if ($candName -eq 'unins000.exe' -or $candName -eq 'unins000.dat' -or $candName -eq 'unins001.exe' -or $candName -eq 'unins001.dat') { return }
            if ($cand.StartsWith($dstFull, [System.StringComparison]::OrdinalIgnoreCase) -and [System.IO.File]::Exists($cand)) {
              $bakPath = [System.IO.Path]::Combine($fileBackupDir, $norm)
              Move-OrCopyFile $cand $bakPath $sameVol
              if (-not $sameVol) {
                [System.IO.File]::SetAttributes($cand, [System.IO.FileAttributes]::Normal)
                [System.IO.File]::Delete($cand)
              }
            }
          }
        }
      } else {
        Get-ChildItem -LiteralPath $env:IRIS_UPD_DST -Filter '*.dll' -File -ErrorAction SilentlyContinue |
          ForEach-Object {
            $bakPath = [System.IO.Path]::Combine($fileBackupDir, $_.Name)
            Move-OrCopyFile $_.FullName $bakPath $sameVol
            if (-not $sameVol) {
              [System.IO.File]::SetAttributes($_.FullName, [System.IO.FileAttributes]::Normal)
              [System.IO.File]::Delete($_.FullName)
            }
          }
      }
      Apply-TreeFast $env:IRIS_UPD_SRC $env:IRIS_UPD_DST $fileBackupDir $sameVol $swapped $dirBackupDir
      [Console]::Out.WriteLine(('Payload swap completed ({0} ms, sameVol={1})' -f $sw.ElapsedMilliseconds, $sameVol))
      $isInnoDir = [System.IO.File]::Exists([System.IO.Path]::Combine($env:IRIS_UPD_DST, 'unins000.exe')) -or [System.IO.File]::Exists([System.IO.Path]::Combine($env:IRIS_UPD_DST, 'unins001.exe'))
      if ($env:IRIS_UPD_MODE -eq 'dir_delta' -and $env:IRIS_UPD_VERSION -and $isInnoDir) {
        try {
          $uninstKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{D8B2D853-0F4D-490C-B55E-61F686D0C1E8}_is1'
          if (Test-Path -LiteralPath $uninstKey) {
            $instLoc = (Get-ItemProperty -LiteralPath $uninstKey -Name 'InstallLocation' -ErrorAction SilentlyContinue).InstallLocation
            $locMatches = $true
            if ($instLoc) {
              $instFull = [System.IO.Path]::GetFullPath($instLoc).TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
              $locMatches = $instFull.Equals($dstFull, [System.StringComparison]::OrdinalIgnoreCase)
            }
            if ($locMatches) {
              Set-ItemProperty -LiteralPath $uninstKey -Name 'DisplayVersion' -Value $env:IRIS_UPD_VERSION
              Set-ItemProperty -LiteralPath $uninstKey -Name 'DisplayName' -Value ('Iris version ' + $env:IRIS_UPD_VERSION)
            }
          }
        } catch { }
      }
    } catch {
      $rollbackOk = $true
      try {
        for ($k = $swapped.Count - 1; $k -ge 0; $k--) {
          $entry = $swapped[$k]
          $kind = $entry[0]
          if ($kind -eq 'dir_new') {
            if ([System.IO.Directory]::Exists($entry[2])) {
              if (-not [System.IO.Directory]::Exists($entry[1])) {
                try {
                  Move-DirWithRetry $entry[2] $entry[1]
                } catch {
                  $rollbackOk = $false
                  [Console]::Error.WriteLine(('Rollback failed to move staged directory back {0}: {1}' -f $entry[2], $_.Exception.Message))
                }
              } else {
                $rollbackOk = $false
                [Console]::Error.WriteLine(('Rollback skipped staged directory because source still exists: {0}' -f $entry[1]))
              }
            }
          } elseif ($kind -eq 'dir_bak') {
            if ([System.IO.Directory]::Exists($entry[1])) {
              if ([System.IO.Directory]::Exists($entry[2])) {
                try { Remove-EmptyDirs $entry[2] } catch { }
              }
              if (-not [System.IO.Directory]::Exists($entry[2])) {
                try {
                  Move-DirWithRetry $entry[1] $entry[2]
                } catch {
                  $rollbackOk = $false
                  [Console]::Error.WriteLine(('Rollback failed to restore backup directory {0}: {1}' -f $entry[2], $_.Exception.Message))
                }
              } else {
                $rollbackOk = $false
                [Console]::Error.WriteLine(('Rollback could not restore backup directory because destination is non-empty: {0}' -f $entry[2]))
              }
            }
          } elseif ($sameVol) {
            if ([System.IO.File]::Exists($entry[2])) {
              try {
                Move-OrCopyFile $entry[2] $entry[1] $true
              } catch {
                $rollbackOk = $false
                [Console]::Error.WriteLine(('Rollback failed to move staged file back {0}: {1}' -f $entry[2], $_.Exception.Message))
              }
            }
          } else {
            if ([System.IO.File]::Exists($entry[2])) {
              try {
                [System.IO.File]::SetAttributes($entry[2], [System.IO.FileAttributes]::Normal)
                [System.IO.File]::Delete($entry[2])
              } catch {
                $rollbackOk = $false
                [Console]::Error.WriteLine(('Rollback failed to remove copied file {0}: {1}' -f $entry[2], $_.Exception.Message))
              }
            }
          }
        }
        Restore-TreeLiteral $fileBackupDir $env:IRIS_UPD_DST $sameVol ([ref]$rollbackOk)
      } catch {
        $rollbackOk = $false
        [Console]::Error.WriteLine(('Rollback encountered unexpected error: {0}' -f $_.Exception.Message))
      }
      if ($backupDir -and (Test-Path -LiteralPath $backupDir)) {
        if ($rollbackOk) {
          Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction SilentlyContinue
        } else {
          [Console]::Error.WriteLine(('Rollback incomplete; original backup preserved at: {0}' -f $backupDir))
        }
      }
      throw
    }
  }
  if ($env:IRIS_UPD_STAGE -and [System.IO.Directory]::Exists($env:IRIS_UPD_STAGE)) {
    $cleanupStage = [System.IO.Path]::Combine($backupRoot, ('.iris-stage-' + $PID + '-' + $swapNonce))
    try {
      [System.IO.Directory]::Move($env:IRIS_UPD_STAGE, $cleanupStage)
    } catch {
      $cleanupStage = $env:IRIS_UPD_STAGE
    }
  }
  [Console]::Out.WriteLine(('Relaunching updated application: {0} ({1} ms)' -f $env:IRIS_UPD_EXE, $sw.ElapsedMilliseconds))
  $relaunchPsi = New-Object System.Diagnostics.ProcessStartInfo
  $relaunchPsi.FileName = $env:IRIS_UPD_EXE
  $relaunchPsi.WorkingDirectory = $env:IRIS_UPD_DST
  $relaunchPsi.UseShellExecute = $true
  $null = [System.Diagnostics.Process]::Start($relaunchPsi)
  if ($backupDir -and [System.IO.Directory]::Exists($backupDir)) {
    try {
      [System.IO.Directory]::Delete($backupDir, $true)
    } catch {
      Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction SilentlyContinue
    }
  }
  if ($cleanupStage) {
    for ($c = 0; $c -lt 5; $c++) {
      if (-not [System.IO.Directory]::Exists($cleanupStage)) { break }
      try {
        [System.IO.Directory]::Delete($cleanupStage, $true)
      } catch {
        Remove-Item -LiteralPath $cleanupStage -Recurse -Force -ErrorAction SilentlyContinue
      }
      if ([System.IO.Directory]::Exists($cleanupStage)) { Start-Sleep -Milliseconds 100 }
    }
  }
  Clear-UpdateCache $backupRoot
  if ($env:IRIS_UPD_MODE -ne 'inno') {
    $existingLnks = @()
    try {
      $lnkCandidates = @()
      $programsDir = [Environment]::GetFolderPath('Programs')
      if ($programsDir) {
        $lnkCandidates += [System.IO.Path]::Combine($programsDir, 'Iris\Iris.lnk')
      }
      $desktopDir = [Environment]::GetFolderPath('DesktopDirectory')
      if ($desktopDir) {
        $lnkCandidates += [System.IO.Path]::Combine($desktopDir, 'Iris.lnk')
      }
      $appDataDir = [Environment]::GetFolderPath('ApplicationData')
      if ($appDataDir) {
        $lnkCandidates += [System.IO.Path]::Combine($appDataDir, 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\Iris.lnk')
      }
      $nowUtc = [DateTime]::UtcNow
      foreach ($lnk in $lnkCandidates) {
        if ($lnk -and [System.IO.File]::Exists($lnk)) {
          $existingLnks += $lnk
          try {
            [System.IO.File]::SetLastWriteTimeUtc($lnk, $nowUtc)
          } catch { }
        }
      }
    } catch { }
    try {
      $q = [char]34
      $memberDef = ('[System.Runtime.InteropServices.DllImport({0}shell32.dll{0}, CharSet = System.Runtime.InteropServices.CharSet.Unicode)] public static extern void SHChangeNotify(int wEventId, uint uFlags, string dwItem1, System.IntPtr dwItem2); [System.Runtime.InteropServices.DllImport({0}shell32.dll{0}, EntryPoint = {0}SHChangeNotify{0})] public static extern void SHChangeNotifyNull(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);' -f $q)
      $shellType = Add-Type -Name 'IrisShellNotify' -Namespace 'IrisUpdater' -PassThru -MemberDefinition $memberDef
      $shcneUpdateItem = 0x00002000
      $shcneAssocChanged = 0x08000000
      $shcnfPathWFlush = [uint32]0x1005
      $shcnfIdListFlush = [uint32]0x1000
      if ($env:IRIS_UPD_EXE -and [System.IO.File]::Exists($env:IRIS_UPD_EXE)) {
        $shellType::SHChangeNotify($shcneUpdateItem, $shcnfPathWFlush, $env:IRIS_UPD_EXE, [System.IntPtr]::Zero)
      }
      foreach ($lnk in $existingLnks) {
        $shellType::SHChangeNotify($shcneUpdateItem, $shcnfPathWFlush, $lnk, [System.IntPtr]::Zero)
      }
      $shellType::SHChangeNotifyNull($shcneAssocChanged, $shcnfIdListFlush, [System.IntPtr]::Zero, [System.IntPtr]::Zero)
    } catch { }
    try {
      $ie4 = if ($env:SystemRoot) { [System.IO.Path]::Combine($env:SystemRoot, 'System32\ie4uinit.exe') } else { $null }
      if ($ie4 -and [System.IO.File]::Exists($ie4)) {
        $iePsi = New-Object System.Diagnostics.ProcessStartInfo
        $iePsi.FileName = $ie4
        $iePsi.Arguments = '-show'
        $iePsi.UseShellExecute = $false
        $iePsi.CreateNoWindow = $true
        $ieProc = [System.Diagnostics.Process]::Start($iePsi)
        if ($null -ne $ieProc) {
          try {
            $null = $ieProc.WaitForExit(3000)
          } finally {
            $ieProc.Dispose()
          }
        }
      }
    } catch { }
  }
} catch {
  if ($env:IRIS_UPD_MODE -eq 'portable') {
    [Console]::Error.WriteLine(('Portable update failed: {0}; installation directory may be incomplete; staged package path: {1}; download the full package again from the release page.' -f $_.Exception.Message, $env:IRIS_UPD_STAGE))
  } else {
    [Console]::Error.WriteLine(('Update failed: {0}; staged package path: {1}' -f $_.Exception.Message, $env:IRIS_UPD_STAGE))
  }
  exit 1
}
exit 0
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
    if cfg!(target_os = "macos") {
        let Some(bundle) = find_enclosing_mac_app_bundle(exe) else {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::NotMacAppBundle,
            };
        };
        let bundle_str = bundle.to_string_lossy();
        if bundle_str.starts_with("/Volumes/") {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::MacReadOnlyDiskImage,
            };
        }
        if bundle_str.contains("/AppTranslocation/") {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::MacAppTranslocation,
            };
        }
        let Some(parent) = bundle.parent() else {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::CannotResolveInstallDir,
            };
        };
        if !probe_dir_writable(parent) {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::InstallDirNotWritable,
            };
        }
        return InstallTargetKind::MacAppBundle { app_bundle: bundle };
    }

    if cfg!(target_os = "windows") {
        let Some(app_dir) = exe.parent().map(Path::to_path_buf) else {
            return InstallTargetKind::Unsupported {
                reason: FallbackReason::CannotResolveInstallDir,
            };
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
        return InstallTargetKind::Unsupported {
            reason: FallbackReason::InstallDirNotWritable,
        };
    }

    InstallTargetKind::Unsupported {
        reason: FallbackReason::UnsupportedPlatform,
    }
}

pub(super) fn find_enclosing_mac_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|s| s.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|s| s.to_str()) != Some("Contents") {
        return None;
    }
    let bundle = contents_dir.parent()?;
    bundle
        .extension()
        .and_then(|s| s.to_str())
        .filter(|ext| ext.eq_ignore_ascii_case("app"))?;
    Some(bundle.to_path_buf())
}

/// Removes stale `<updates_root>/v*` directories whose version is `<= current_version`
/// (along with any partial downloads staged inside them).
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
            && let Some(dir_ver) = parse_semver(ver_str)
            && dir_ver <= cur_semver
        {
            let _ = fs::remove_dir_all(&path);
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
}

struct StagedPayload {
    payload_rel: String,
    payload_sha256: String,
    deleted_rel_paths: Vec<String>,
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
        return Err(StageError::InvalidArchive(
            "update release version is not canonical semver".into(),
        )
        .into());
    }
    if !is_safe_single_filename(spec.file_name) {
        return Err(StageError::InvalidArchive("invalid update asset filename".into()).into());
    }
    let stage_dir = spec.updates_root.join(format!("v{}", spec.version));
    let marker_path = stage_dir.join("ready.json");

    if let Some((existing_payload, marker)) = load_valid_ready_marker(
        &stage_dir,
        spec.version,
        spec.marker_sha256,
        spec.staged_kind,
        spec.used_delta,
    ) {
        return Ok(StagedUpdate {
            version: spec.version.to_owned(),
            kind: spec.staged_kind,
            staging_dir: stage_dir,
            payload_path: existing_payload,
            payload_sha256: marker.payload_sha256,
            used_delta: marker.used_delta,
            deleted_rel_paths: marker.deleted_rel_paths,
        });
    }

    if stage_dir.exists() {
        let _ = fs::remove_dir_all(&stage_dir);
    }
    fs::create_dir_all(&stage_dir).context("failed to create update staging directory")?;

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
    })
}

pub(super) fn download_and_stage_update(
    updates_root: &Path,
    info: &ReleaseUpdateInfo,
    asset: &ReleaseAssetSpec,
    allow_loopback_http: bool,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<StagedUpdate> {
    let expected_sha = normalize_sha256_hex(&asset.sha256).ok_or_else(|| {
        StageError::InvalidArchive("update asset missing valid SHA-256 digest".into())
    })?;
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
        },
        cancel,
        on_progress,
        |stage_dir, archive_path| {
            let (payload_rel, payload_sha256) = match asset.kind {
                TargetAssetKind::WindowsSetupExe => {
                    verify_pe_executable_magic(archive_path)?;
                    (asset.name.clone(), expected_sha.clone())
                }
                TargetAssetKind::MacAppZip => {
                    let extract_dir = stage_dir.join("extracted");
                    fs::create_dir_all(&extract_dir)
                        .context("failed to create extraction directory")?;
                    stage_macos_zip(archive_path, &extract_dir, cancel)?;
                    let _ = fs::remove_file(archive_path);
                    ("extracted/Iris.app".to_owned(), expected_sha.clone())
                }
                TargetAssetKind::WindowsPortableZip | TargetAssetKind::WindowsDirDelta => {
                    let extract_dir = stage_dir.join("extracted");
                    fs::create_dir_all(&extract_dir)
                        .context("failed to create extraction directory")?;
                    let rel = stage_windows_portable_zip(archive_path, &extract_dir, cancel)?;
                    let _ = fs::remove_file(archive_path);
                    let tree_sha = compute_dir_canonical_tree_sha256(&stage_dir.join(&rel))?;
                    (rel, tree_sha)
                }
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
            return Err(StageError::InvalidArchive(
                "delta target kind does not match local installation layout".into(),
            )
            .into());
        }
    };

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
                    prepare_staged_macos_bundle(&payload_path)?;
                }
                TargetAssetKind::WindowsDirDelta => {
                    let exe = payload_path.join("iris.exe");
                    if !exe.is_file() {
                        return Err(StageError::InvalidArchive(
                            "reconstructed Windows delta directory is missing iris.exe".into(),
                        )
                        .into());
                    }
                    verify_pe_executable_magic(&exe)?;
                    // Persist sanitized delete list for the detached PowerShell swapper.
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
            return Err(
                StageError::InvalidArchive("invalid delete path in staged delta".into()).into(),
            );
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

fn verify_pe_executable_magic(path: &Path) -> Result<()> {
    let mut f = open_regular_nofollow(path).context("failed to open Windows installer")?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .context("failed to read Windows executable header")?;
    if &magic != b"MZ" {
        return Err(StageError::InvalidArchive(
            "downloaded Windows updater lacks valid PE (MZ) header".into(),
        )
        .into());
    }
    Ok(())
}

fn verify_macho_magic(path: &Path) -> Result<()> {
    let mut f = open_regular_nofollow(path).context("failed to open macOS executable")?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .context("failed to read macOS Mach-O header")?;
    let valid = matches!(
        magic,
        [0xCF, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    );
    if !valid {
        return Err(StageError::InvalidArchive(
            "updated macOS binary is not a valid Mach-O executable".into(),
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn preflight_zip_entries(archive_path: &Path, require_mac_app_root: bool) -> Result<()> {
    let file = open_regular_nofollow(archive_path).context("failed to open update archive")?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| StageError::InvalidArchive(format!("invalid ZIP update archive: {e}")))?;
    preflight_zip_archive(&mut zip, require_mac_app_root)?;
    Ok(())
}

fn preflight_zip_archive(
    zip: &mut zip::ZipArchive<File>,
    require_mac_app_root: bool,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    if zip.is_empty() || zip.len() > MAX_ZIP_ENTRIES {
        return Err(StageError::InvalidArchive(format!(
            "unexpected ZIP entry count ({})",
            zip.len()
        ))
        .into());
    }
    let mut total_uncompressed = 0u64;
    let mut dir_paths: HashMap<String, PathBuf> = HashMap::new();
    let mut file_paths: HashSet<String> = HashSet::new();
    let mut symlink_map: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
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
                return Err(StageError::InvalidArchive(format!(
                    "unexpected top-level entry in macOS archive: {top}"
                ))
                .into());
            }
        }
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > MAX_EXTRACTED_BYTES {
            return Err(StageError::InvalidArchive(
                "extracted ZIP size exceeds 512 MiB limit".into(),
            )
            .into());
        }
        let is_dir = raw_name.ends_with('/') || entry.is_dir();
        if rel.as_os_str().is_empty() {
            if is_dir {
                continue;
            }
            return Err(StageError::InvalidArchive(format!(
                "empty non-directory ZIP entry path: {raw_name}"
            ))
            .into());
        }
        let folded_key = fold_rel_path_key(&rel);
        if entry.is_symlink() {
            if symlink_map.contains_key(&folded_key)
                || file_paths.contains(&folded_key)
                || dir_paths.contains_key(&folded_key)
            {
                return Err(StageError::InvalidArchive(format!(
                    "duplicate or colliding ZIP symlink path: {raw_name}"
                ))
                .into());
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
            let target_rel = validate_relative_symlink_target(&rel, &link_target)?;
            all_paths.push(rel.clone());
            symlink_map.insert(folded_key, (rel.clone(), target_rel.clone()));
            symlinks_ordered.push((rel, target_rel));
        } else if is_dir {
            if symlink_map.contains_key(&folded_key) || file_paths.contains(&folded_key) {
                return Err(StageError::InvalidArchive(format!(
                    "ZIP directory collides with file or symlink: {raw_name}"
                ))
                .into());
            }
            if let Some(existing) = dir_paths.get(&folded_key) {
                if existing != &rel {
                    return Err(StageError::InvalidArchive(format!(
                        "case-colliding ZIP directory path: {raw_name}"
                    ))
                    .into());
                }
            } else {
                all_paths.push(rel.clone());
                dir_paths.insert(folded_key, rel);
            }
        } else {
            if symlink_map.contains_key(&folded_key)
                || file_paths.contains(&folded_key)
                || dir_paths.contains_key(&folded_key)
            {
                return Err(StageError::InvalidArchive(format!(
                    "duplicate or colliding ZIP entry path: {raw_name}"
                ))
                .into());
            }
            all_paths.push(rel);
            file_paths.insert(folded_key);
        }
    }

    check_no_file_or_symlink_ancestors(&all_paths, &symlink_map, &file_paths)?;
    validate_symlink_chains(&symlink_map)?;
    Ok(symlinks_ordered)
}

fn stage_macos_zip(archive_path: &Path, extract_dir: &Path, cancel: &CancelToken) -> Result<()> {
    extract_zip_pure_rust_with_root_cancel(archive_path, extract_dir, true, cancel)?;
    let app_bundle = extract_dir.join("Iris.app");
    prepare_staged_macos_bundle(&app_bundle)
}

fn prepare_staged_macos_bundle(app_bundle: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        let _ = Command::new("/usr/bin/xattr")
            .arg("-crs")
            .arg(app_bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    verify_staged_macos_bundle(app_bundle)
}

fn verify_staged_macos_bundle(app_bundle: &Path) -> Result<()> {
    ensure_no_symlink_ancestors(app_bundle, Path::new("Contents/MacOS/iris"))?;
    let macos_bin = app_bundle.join("Contents/MacOS/iris");
    let macos_meta = fs::symlink_metadata(&macos_bin).map_err(|_| {
        StageError::InvalidArchive("update archive is missing Iris.app/Contents/MacOS/iris".into())
    })?;
    if !macos_meta.file_type().is_file() {
        return Err(StageError::InvalidArchive(
            "updated macOS executable must be a regular file".into(),
        )
        .into());
    }
    verify_macho_magic(&macos_bin)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if macos_bin.metadata()?.permissions().mode() & 0o111 == 0 {
            return Err(
                StageError::InvalidArchive("macOS update binary is not executable".into()).into(),
            );
        }
    }
    if cfg!(target_os = "macos") {
        let verify = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app_bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("failed to run codesign on updated app bundle")?;
        if !verify.success() {
            return Err(StageError::CodeSignatureInvalid.into());
        }
    }
    Ok(())
}

/// The location is part of the cache contract, including when a user has
/// left the app running for some time after a download finished.
fn verify_cached_macos_bundle(stage_dir: &Path, payload: &Path) -> Result<()> {
    let rel = Path::new("extracted/Iris.app");
    if stage_dir.is_symlink() || payload != stage_dir.join(rel) {
        return Err(StageError::InvalidArchive("unexpected staged app location".into()).into());
    }
    ensure_no_symlink_ancestors(stage_dir, rel)?;
    verify_staged_macos_bundle(payload)
}

fn verify_file_sha256_bounded(path: &Path, expected_sha256: &str, max_bytes: u64) -> Result<()> {
    let mut file = open_regular_nofollow(path).context("failed to open staged update file")?;
    let mut hasher = ShaContext::new(&SHA256);
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(StageError::ArchiveTooLarge.into());
        }
        hasher.update(&buf[..n]);
    }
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

fn verify_cached_windows_payload(
    kind: TargetAssetKind,
    stage_dir: &Path,
    payload: &Path,
    expected_payload_sha256: &str,
) -> Result<()> {
    let expected_sha = normalize_sha256_hex(expected_payload_sha256).ok_or_else(|| {
        StageError::InvalidArchive("staged Windows update missing valid SHA-256 digest".into())
    })?;
    if stage_dir.is_symlink() {
        return Err(StageError::InvalidArchive(
            "staged update directory must not be a symlink".into(),
        )
        .into());
    }
    match kind {
        TargetAssetKind::WindowsSetupExe => {
            let Some(file_name) = payload.file_name().and_then(|s| s.to_str()) else {
                return Err(StageError::InvalidArchive(
                    "unexpected staged Windows installer path".into(),
                )
                .into());
            };
            if payload.parent() != Some(stage_dir) || !is_safe_single_filename(file_name) {
                return Err(StageError::InvalidArchive(
                    "unexpected staged Windows installer location".into(),
                )
                .into());
            }
            let rel = Path::new(file_name);
            ensure_no_symlink_ancestors(stage_dir, rel)?;
            let meta = fs::symlink_metadata(payload).map_err(|_| {
                StageError::InvalidArchive("missing staged Windows installer".into())
            })?;
            if !meta.file_type().is_file() {
                return Err(StageError::InvalidArchive(
                    "staged Windows installer is not a regular file".into(),
                )
                .into());
            }
            if meta.len() > MAX_ARCHIVE_BYTES {
                return Err(StageError::ArchiveTooLarge.into());
            }
            verify_pe_executable_magic(payload)?;
            verify_file_sha256_bounded(payload, &expected_sha, MAX_ARCHIVE_BYTES)
        }
        TargetAssetKind::WindowsPortableZip | TargetAssetKind::WindowsDirDelta => {
            let rel = Path::new("extracted/Iris");
            if payload != stage_dir.join(rel) {
                return Err(StageError::InvalidArchive(
                    "unexpected staged Windows payload directory location".into(),
                )
                .into());
            }
            ensure_no_symlink_ancestors(stage_dir, rel)?;
            let meta = fs::symlink_metadata(payload).map_err(|_| {
                StageError::InvalidArchive("missing staged Windows payload directory".into())
            })?;
            if !meta.file_type().is_dir() {
                return Err(StageError::InvalidArchive(
                    "staged Windows payload path is not a directory".into(),
                )
                .into());
            }
            ensure_no_symlink_ancestors(payload, Path::new("iris.exe"))?;
            let exe = payload.join("iris.exe");
            let exe_meta = fs::symlink_metadata(&exe).map_err(|_| {
                StageError::InvalidArchive("staged Windows payload missing iris.exe".into())
            })?;
            if !exe_meta.file_type().is_file() {
                return Err(StageError::InvalidArchive(
                    "staged Windows iris.exe is not a regular file".into(),
                )
                .into());
            }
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
        TargetAssetKind::MacAppZip => Err(StageError::InvalidArchive(
            "macOS bundle passed to Windows payload verifier".into(),
        )
        .into()),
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
    let meta =
        fs::symlink_metadata(&path).context("missing delete-list.txt for staged Windows delta")?;
    if !meta.is_file() || meta.len() != expected.len() as u64 {
        return Err(StageError::InvalidArchive("invalid Windows delta delete list".into()).into());
    }
    verify_file_sha256_bounded(&path, &delete_list_sha256(&expected), meta.len())
}

impl StagedUpdate {
    /// Run on a background executor immediately before either a manual reveal
    /// or an automatic replacement. The swap helper still verifies its copy.
    pub fn verify_for_handoff(&self) -> Result<(), (UpdaterErrorKind, String)> {
        let result = match self.kind {
            TargetAssetKind::MacAppZip => {
                verify_cached_macos_bundle(&self.staging_dir, &self.payload_path)
            }
            TargetAssetKind::WindowsSetupExe | TargetAssetKind::WindowsPortableZip => {
                verify_cached_windows_payload(
                    self.kind,
                    &self.staging_dir,
                    &self.payload_path,
                    &self.payload_sha256,
                )
            }
            TargetAssetKind::WindowsDirDelta => {
                verify_delta_delete_list_file(&self.staging_dir, &self.deleted_rel_paths).and_then(
                    |()| {
                        verify_cached_windows_payload(
                            self.kind,
                            &self.staging_dir,
                            &self.payload_path,
                            &self.payload_sha256,
                        )
                    },
                )
            }
        };
        result.map_err(|err| (classify_download_error(&err), err.to_string()))
    }
}

fn stage_windows_portable_zip(
    archive_path: &Path,
    extract_dir: &Path,
    cancel: &CancelToken,
) -> Result<String> {
    extract_zip_pure_rust_cancel(archive_path, extract_dir, cancel)?;
    let nested_exe = extract_dir.join("Iris").join("iris.exe");
    if fs::symlink_metadata(&nested_exe).is_ok_and(|meta| meta.file_type().is_file()) {
        verify_pe_executable_magic(&nested_exe)?;
        return Ok("extracted/Iris".to_owned());
    }
    Err(StageError::InvalidArchive(
        "Iris/iris.exe not found inside Windows portable update archive".into(),
    )
    .into())
}

#[cfg(test)]
pub(super) fn extract_zip_pure_rust(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    extract_zip_pure_rust_with_root(archive_path, extract_dir, false)
}

#[cfg(test)]
fn extract_zip_pure_rust_with_root(
    archive_path: &Path,
    extract_dir: &Path,
    require_mac_app_root: bool,
) -> Result<()> {
    extract_zip_pure_rust_with_root_cancel(
        archive_path,
        extract_dir,
        require_mac_app_root,
        &CancelToken::new(),
    )
}

fn extract_zip_pure_rust_cancel(
    archive_path: &Path,
    extract_dir: &Path,
    cancel: &CancelToken,
) -> Result<()> {
    extract_zip_pure_rust_with_root_cancel(archive_path, extract_dir, false, cancel)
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
    let file = open_regular_nofollow(archive_path).context("failed to open ZIP archive")?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| StageError::InvalidArchive(format!("failed to parse ZIP archive: {e}")))?;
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
        if rel.as_os_str().is_empty() || rel.starts_with("__MACOSX") || entry.is_symlink() {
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
        loop {
            if cancel.is_cancelled() {
                return Err(StageError::Cancelled.into());
            }
            let n = entry.read(&mut copy_buf)?;
            if n == 0 {
                break;
            }
            written_total = written_total.saturating_add(n as u64);
            if written_total > MAX_EXTRACTED_BYTES {
                return Err(StageError::InvalidArchive(
                    "extracted ZIP size exceeds 512 MiB limit".into(),
                )
                .into());
            }
            out.write_all(&copy_buf[..n])?;
        }
        drop(out);
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let perm = mode & 0o777;
            if perm != 0 {
                let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(perm));
            }
        }
    }

    // Pass 2: create validated symlinks after all regular files and directories exist.
    for (rel, target_rel) in symlinks {
        if cancel.is_cancelled() {
            return Err(StageError::Cancelled.into());
        }
        if rel.as_os_str().is_empty() || rel.starts_with("__MACOSX") {
            continue;
        }
        ensure_no_symlink_ancestors(extract_dir, &rel)?;
        let dest = extract_dir.join(&rel);
        if fs::symlink_metadata(&dest).is_ok() {
            return Err(StageError::InvalidArchive(format!(
                "ZIP symlink destination already exists: {}",
                rel.display()
            ))
            .into());
        }
        #[cfg(unix)]
        {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            std::os::unix::fs::symlink(target_rel, &dest)?;
        }
        #[cfg(not(unix))]
        {
            let _ = target_rel;
            return Err(StageError::InvalidArchive(format!(
                "ZIP symlink entry not supported on this platform: {}",
                rel.display()
            ))
            .into());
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
    if rel.as_os_str().is_empty() {
        return None;
    }
    if marker.kind == TargetAssetKind::WindowsDirDelta {
        verify_delta_delete_list_file(stage_dir, &marker.deleted_rel_paths).ok()?;
    } else if !marker.deleted_rel_paths.is_empty() {
        return None;
    }
    let existing_payload = stage_dir.join(&rel);
    match expected_kind {
        TargetAssetKind::MacAppZip => {
            // The marker records the original download. Recheck the files we would actually install.
            verify_cached_macos_bundle(stage_dir, &existing_payload).ok()?;
        }
        TargetAssetKind::WindowsSetupExe | TargetAssetKind::WindowsDirDelta => {
            if marker.payload_sha256 != expected_sha {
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
        TargetAssetKind::WindowsPortableZip => {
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

fn is_safe_single_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.bytes().any(|b| b < 0x20 || b == 0x7f)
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
            spawn_macos_swap_helper(
                std::process::id(),
                app_bundle,
                &staged.payload_path,
                &staged.staging_dir,
                true,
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
) -> Result<()> {
    let mut cmd = macos_swap_command(
        wait_pid,
        target_app,
        staged_app,
        stage_dir,
        relaunch_open,
        MACOS_WAIT_TICKS,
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

pub(super) fn macos_swap_command(
    wait_pid: u32,
    target_app: &Path,
    staged_app: &Path,
    stage_dir: &Path,
    relaunch_open: bool,
    wait_ticks: u32,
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
        .arg(wait_ticks.to_string());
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

#[cfg(target_os = "windows")]
pub(super) fn spawn_windows_swap_helper_with_pid(
    mode: &str,
    app_dir: &Path,
    exe_path: &Path,
    staged: &StagedUpdate,
    wait_pid: u32,
    wait_ticks: u32,
) -> Result<(PathBuf, std::process::Child)> {
    use std::os::windows::process::CommandExt;
    // Do NOT combine CREATE_NO_WINDOW with DETACHED_PROCESS: Win32 ignores CREATE_NO_WINDOW
    // when DETACHED_PROCESS is set, and Windows PowerShell 5.1 exits silently with empty
    // output when started without a console host under DETACHED_PROCESS.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let mut cmd = windows_swap_command(mode, app_dir, exe_path, staged, wait_pid, wait_ticks)?;
    let log_path = set_swap_stdio(&mut cmd, &staged.staging_dir);
    let child = cmd
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|err| RelaunchError::SpawnWindowsHelperFailed(err.to_string()))?;
    Ok((log_path, child))
}

#[cfg(any(target_os = "windows", test))]
fn powershell_exe() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_swap_command(
    mode: &str,
    app_dir: &Path,
    exe_path: &Path,
    staged: &StagedUpdate,
    wait_pid: u32,
    wait_ticks: u32,
) -> Result<Command> {
    let list = delta_delete_list(&staged.deleted_rel_paths)?;
    let mut cmd = Command::new(powershell_exe());
    cmd.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-Command",
        WINDOWS_SWAP_PS1,
    ])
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
    use super::WINDOWS_SWAP_PS1;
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
    fn windows_portable_swap_script_uses_stage_parent_backup_and_literal_paths() {
        assert!(
            !WINDOWS_SWAP_PS1.contains("Split-Path -Parent $env:IRIS_UPD_DST"),
            "backup directory must not rely on install target's parent directory"
        );
        assert!(
            WINDOWS_SWAP_PS1.contains("Split-Path -Parent $env:IRIS_UPD_STAGE"),
            "backup directory must be placed under the writable staging parent"
        );
        assert!(
            !WINDOWS_SWAP_PS1.contains("Copy-Item"),
            "portable swap script must use literal .NET file copy rather than Copy-Item (-Path/-Destination)"
        );
        assert!(
            !WINDOWS_SWAP_PS1.contains("New-Item -ItemType Directory -Path"),
            "portable swap script must not pass wildcard-sensitive -Path to New-Item"
        );
        assert!(
            !WINDOWS_SWAP_PS1.contains("Start-Process"),
            "swap script must use literal .NET ProcessStartInfo rather than wildcard-sensitive Start-Process"
        );
        assert!(WINDOWS_SWAP_PS1.contains("[System.IO.File]::Copy"));
        assert!(WINDOWS_SWAP_PS1.contains("function Clear-UpdateCache"));
        assert!(WINDOWS_SWAP_PS1.contains("Clear-UpdateCache $backupRoot"));
        assert!(WINDOWS_SWAP_PS1.contains("[System.IO.Directory]::CreateDirectory"));
        assert!(WINDOWS_SWAP_PS1.contains("[System.IO.Directory]::Move"));
        assert!(WINDOWS_SWAP_PS1.contains("[System.IO.Directory]::EnumerateDirectories"));
        assert!(WINDOWS_SWAP_PS1.contains("System.Diagnostics.ProcessStartInfo"));
        assert!(WINDOWS_SWAP_PS1.contains("[System.Diagnostics.Process]::Start"));
        assert!(WINDOWS_SWAP_PS1.contains("Get-ChildItem -LiteralPath"));
        assert!(WINDOWS_SWAP_PS1.contains("Remove-Item -LiteralPath"));
        assert!(WINDOWS_SWAP_PS1.contains("$env:IRIS_UPD_MODE -eq 'dir_delta'"));
        assert!(WINDOWS_SWAP_PS1.contains("unins000.exe"));
        assert!(WINDOWS_SWAP_PS1.contains("DisplayVersion"));
        assert!(
            !WINDOWS_SWAP_PS1.contains('"'),
            "swap script passed via powershell.exe -Command must not contain literal double quotes"
        );
        assert!(WINDOWS_SWAP_PS1.contains("SHChangeNotify"));
        assert!(WINDOWS_SWAP_PS1.contains("SetLastWriteTimeUtc"));
        assert!(WINDOWS_SWAP_PS1.contains("ie4uinit.exe"));
        assert!(WINDOWS_SWAP_PS1.contains("User Pinned\\TaskBar\\Iris.lnk"));
        // [CORE-23]: unique nonce + abort-if-exists instead of deleting pre-existing backup on PID reuse.
        assert!(WINDOWS_SWAP_PS1.contains("[Guid]::NewGuid().ToString('N')"));
        assert!(WINDOWS_SWAP_PS1.contains("backup directory already exists"));
        // [CORE-24]: re-check Inno uninstaller basename after GetFullPath.
        assert!(WINDOWS_SWAP_PS1.contains("[System.IO.Path]::GetFileName($cand)"));
        // [CORE-6]: macOS swap script passes -crs to xattr (never follows symlinks).
        assert!(super::MACOS_SWAP_SCRIPT.contains("/usr/bin/xattr -crs "));
        assert!(!super::MACOS_SWAP_SCRIPT.contains("/usr/bin/xattr -cr "));
        assert!(super::MACOS_SWAP_SCRIPT.contains("clear_update_cache"));
    }

    #[test]
    fn extraction_stops_when_cancelled_after_download() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = super::extract_zip_pure_rust_cancel(
            Path::new("missing-update.zip"),
            Path::new("missing-update-extract"),
            &cancel,
        )
        .expect_err("cancelled extraction must stop before opening the archive");
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadCancelled
        );
    }

    #[test]
    fn transient_download_eof_retries_and_discards_partial_file() {
        let dir = std::env::temp_dir().join(format!(
            "iris-updater-download-retry-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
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
                if attempt == 0 {
                    stream
                        .write_all(&server_body[..server_body.len() / 2])
                        .unwrap();
                    // Dropping the stream advertises EOF before the declared
                    // Content-Length. The retry must discard this partial file.
                } else {
                    stream.write_all(&server_body).unwrap();
                }
            }
        });

        let part = dir.join("asset.zip.part");
        let cancel = CancelToken::new();
        let url = format!("http://{address}/asset.zip");
        super::stream_download_verified(
            &super::VerifiedDownload {
                raw_url: &url,
                part_path: &part,
                expected_sha256: &expected,
                declared_asset_size: Some(body.len() as u64),
                allow_loopback_http: true,
            },
            &cancel,
            &mut |_, _| {},
        )
        .expect("a transient truncated response must be retried");
        server.join().unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(std::fs::read(&part).unwrap(), body);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn download_open_stream_timeout_and_cancel_classify_strictly_without_post_deadline_retries() {
        use iris_base::rt::RetryPolicy;
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!(
            "iris-updater-download-strict-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("asset.zip.part");
        let sha = "a".repeat(64);

        // 1. Stalled open_stream past deadline classifies as DownloadTimeout and does NOT retry.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = Arc::clone(&attempts);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let Ok((_stream, _)) = listener.accept() else {
                return;
            };
            server_attempts.fetch_add(1, Ordering::SeqCst);
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });

        let url = format!("http://{addr}/slow.zip");
        let started = Instant::now();
        let err = super::stream_download_verified_with_policy(
            &super::VerifiedDownload {
                raw_url: &url,
                part_path: &part,
                expected_sha256: &sha,
                declared_asset_size: Some(16),
                allow_loopback_http: true,
            },
            &CancelToken::new(),
            RetryPolicy {
                max_attempts: 3,
                timeout: Duration::from_millis(80),
                backoff: Duration::from_millis(250),
            },
            &mut |_, _| {},
        )
        .expect_err("stalled headers must time out");
        let _ = release_tx.send(());
        server.join().unwrap();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadTimeout
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_millis(500));

        // 2. Cancelling while open_stream waits for headers classifies as DownloadCancelled.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancelToken::new();
        let cancel_bg = cancel.clone();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let Ok((_stream, _)) = listener.accept() else {
                return;
            };
            let _ = accepted_tx.send(());
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });
        let canceller = thread::spawn(move || {
            let _ = accepted_rx.recv_timeout(Duration::from_secs(5));
            cancel_bg.cancel();
        });
        let url = format!("http://{addr}/cancel.zip");
        let err = super::stream_download_verified_with_policy(
            &super::VerifiedDownload {
                raw_url: &url,
                part_path: &part,
                expected_sha256: &sha,
                declared_asset_size: Some(16),
                allow_loopback_http: true,
            },
            &cancel,
            RetryPolicy {
                max_attempts: 3,
                timeout: Duration::from_secs(5),
                backoff: Duration::from_millis(250),
            },
            &mut |_, _| {},
        )
        .expect_err("cancelled open_stream must fail with DownloadCancelled");
        let _ = done_tx.send(());
        canceller.join().unwrap();
        server.join().unwrap();
        assert_eq!(
            super::classify_download_error(&err),
            super::UpdaterErrorKind::DownloadCancelled
        );

        // 3. Untrusted URL and local disk errors are classified non-retryable.
        let started = Instant::now();
        let err = super::stream_download_verified_with_policy(
            &super::VerifiedDownload {
                raw_url: "https://evil.invalid/update.zip",
                part_path: &part,
                expected_sha256: &sha,
                declared_asset_size: Some(16),
                allow_loopback_http: false,
            },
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

        // 4. Non-retryable DownloadAttemptError checks (407 proxy, TLS InvalidData, local I/O).
        let proxy_407 = super::DownloadAttemptError::Transport(super::HttpRequestError::Proxy(
            iris_base::net::http_client::proxy::HttpConnectRejected { status: 407 },
        ));
        assert!(!proxy_407.retryable());
        let tls_bad = super::DownloadAttemptError::Transport(super::HttpRequestError::Io(
            iris_base::net::http_client::HttpPhase::TlsHandshake,
            std::io::ErrorKind::InvalidData,
        ));
        assert!(!tls_bad.retryable());
        let disk_full = super::DownloadAttemptError::NonRetryable(anyhow::anyhow!("ENOSPC"));
        assert!(!disk_full.retryable());
        assert!(!super::DownloadAttemptError::Stage(super::StageError::Timeout).retryable());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ready_marker_rejects_traversal_payload_and_unsafe_delete_paths() {
        let dir =
            std::env::temp_dir().join(format!("iris-updater-marker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sha = "a".repeat(64);
        let outside = dir.parent().unwrap().join("iris-outside-probe");
        let _ = std::fs::write(&outside, b"x");

        let bad_payload = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: sha.clone(),
            payload_sha256: sha.clone(),
            kind: super::TargetAssetKind::MacAppZip,
            payload_rel: "../iris-outside-probe".into(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&bad_payload).unwrap(),
        )
        .unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &sha,
                super::TargetAssetKind::MacAppZip,
                false
            )
            .is_none()
        );

        let payload_dir = dir.join("extracted/Iris");
        std::fs::create_dir_all(&payload_dir).unwrap();
        std::fs::write(payload_dir.join("iris.exe"), b"MZ-valid-pe").unwrap();
        let tree_sha = super::compute_dir_canonical_tree_sha256(&payload_dir).unwrap();

        let bad_delete = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: tree_sha.clone(),
            payload_sha256: tree_sha.clone(),
            kind: super::TargetAssetKind::WindowsDirDelta,
            payload_rel: "extracted/Iris".into(),
            used_delta: true,
            deleted_rel_paths: vec!["../../etc/passwd".into()],
        };
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&bad_delete).unwrap(),
        )
        .unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &tree_sha,
                super::TargetAssetKind::WindowsDirDelta,
                true
            )
            .is_none()
        );

        let valid_delta_with_delete = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: tree_sha.clone(),
            payload_sha256: tree_sha.clone(),
            kind: super::TargetAssetKind::WindowsDirDelta,
            payload_rel: "extracted/Iris".into(),
            used_delta: true,
            deleted_rel_paths: vec!["old.dll".into()],
        };
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&valid_delta_with_delete).unwrap(),
        )
        .unwrap();
        // Missing delete-list.txt must invalidate the WindowsDirDelta cache hit.
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &tree_sha,
                super::TargetAssetKind::WindowsDirDelta,
                true
            )
            .is_none()
        );
        std::fs::write(dir.join("delete-list.txt"), "old.dll\n").unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &tree_sha,
                super::TargetAssetKind::WindowsDirDelta,
                true
            )
            .is_some()
        );

        // Old schema missing payload_sha256 must fail closed as a cache miss.
        let legacy_json = serde_json::json!({
            "version": "1.0.0",
            "sha256": tree_sha,
            "kind": "windows_dir_delta",
            "payload_rel": "extracted/Iris",
            "used_delta": true,
            "deleted_rel_paths": ["old.dll"]
        });
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &tree_sha,
                super::TargetAssetKind::WindowsDirDelta,
                true
            )
            .is_none()
        );

        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_cached_payload_and_handoff_detect_tampering_across_all_kinds() {
        let dir = std::env::temp_dir().join(format!(
            "iris-updater-win-verify-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. WindowsSetupExe: valid PE + matching SHA-256 passes; tampered file fails both gates.
        let setup_bytes = b"MZ-installer-payload";
        let setup_path = dir.join("Iris-1.0.0-windows-x86_64-setup.exe");
        std::fs::write(&setup_path, setup_bytes).unwrap();
        let setup_sha =
            super::hex_encode(ring::digest::digest(&ring::digest::SHA256, setup_bytes).as_ref());
        let setup_marker = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: setup_sha.clone(),
            payload_sha256: setup_sha.clone(),
            kind: super::TargetAssetKind::WindowsSetupExe,
            payload_rel: "Iris-1.0.0-windows-x86_64-setup.exe".into(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&setup_marker).unwrap(),
        )
        .unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &setup_sha,
                super::TargetAssetKind::WindowsSetupExe,
                false
            )
            .is_some()
        );
        let staged_setup = super::StagedUpdate {
            version: "1.0.0".into(),
            kind: super::TargetAssetKind::WindowsSetupExe,
            staging_dir: dir.clone(),
            payload_path: setup_path.clone(),
            payload_sha256: setup_sha.clone(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        assert!(staged_setup.verify_for_handoff().is_ok());

        // Tamper installer bytes -> both cache hit and handoff verification reject.
        std::fs::write(&setup_path, b"MZ-tampered-payload!").unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &setup_sha,
                super::TargetAssetKind::WindowsSetupExe,
                false
            )
            .is_none()
        );
        assert_eq!(
            staged_setup.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::Sha256Mismatch
        );

        // 2. WindowsPortableZip: valid extracted tree passes; tampered iris.exe fails both gates.
        let portable_dir = dir.join("extracted/Iris");
        std::fs::create_dir_all(&portable_dir).unwrap();
        std::fs::write(portable_dir.join("iris.exe"), b"MZ-portable").unwrap();
        std::fs::write(portable_dir.join("mpv-2.dll"), b"dll-bytes").unwrap();
        let tree_sha = super::compute_dir_canonical_tree_sha256(&portable_dir).unwrap();
        let zip_sha = "c".repeat(64);
        let portable_marker = super::ReadyMarker {
            version: "1.0.0".into(),
            sha256: zip_sha.clone(),
            payload_sha256: tree_sha.clone(),
            kind: super::TargetAssetKind::WindowsPortableZip,
            payload_rel: "extracted/Iris".into(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        std::fs::write(
            dir.join("ready.json"),
            serde_json::to_vec(&portable_marker).unwrap(),
        )
        .unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &zip_sha,
                super::TargetAssetKind::WindowsPortableZip,
                false
            )
            .is_some()
        );
        let staged_portable = super::StagedUpdate {
            version: "1.0.0".into(),
            kind: super::TargetAssetKind::WindowsPortableZip,
            staging_dir: dir.clone(),
            payload_path: portable_dir.clone(),
            payload_sha256: tree_sha,
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        assert!(staged_portable.verify_for_handoff().is_ok());

        // Tamper mpv-2.dll -> both cache hit and handoff reject.
        std::fs::write(portable_dir.join("mpv-2.dll"), b"evil-dll!").unwrap();
        assert!(
            super::load_valid_ready_marker(
                &dir,
                "1.0.0",
                &zip_sha,
                super::TargetAssetKind::WindowsPortableZip,
                false
            )
            .is_none()
        );
        assert_eq!(
            staged_portable.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::Sha256Mismatch
        );

        // Corrupt iris.exe magic -> handoff rejects as InvalidArchive.
        std::fs::write(portable_dir.join("iris.exe"), b"NOT_PE").unwrap();
        assert_eq!(
            staged_portable.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::InvalidArchive
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn update_file_helpers_reject_symlink_targets() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "iris-updater-nofollow-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        let link = dir.join("payload");
        symlink(&outside, &link).unwrap();

        assert!(super::open_regular_nofollow(&link).is_err());
        assert!(super::create_new_regular_file(&link).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn extract_zip_pure_rust_caps_oversized_symlink_target() {
        let dir =
            std::env::temp_dir().join(format!("iris-updater-symlink-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("bomb.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let huge_target = "a/".repeat(3000);
            writer
                .add_symlink(
                    "Iris.app/link",
                    &huge_target,
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let err = super::extract_zip_pure_rust(&zip_path, &out_dir).unwrap_err();
        assert!(err.to_string().contains("4096"), "got: {err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
