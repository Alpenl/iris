//! Size-bounded rotating file writer that preserves prior sessions and degrades gracefully on I/O errors.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(super) const DEFAULT_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const DEFAULT_MAX_BACKUPS: usize = 5;

/// File output for the current process. Counts failed operations, never their
/// contents or I/O error text. A later success does not recover dropped entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogWriteStatus {
    pub failures: u64,
    pub last_write_failed: bool,
}

struct RotatingState {
    file: Option<BufWriter<File>>,
    written: u64,
    flushed: u64,
    partial_line: bool,
}

/// Only probe the last byte on open or recovery. Never truncate a damaged
/// entry, which could contain the only diagnostics from a previous session.
fn open_append(
    path: &Path,
    previous: Option<&RotatingState>,
) -> io::Result<(BufWriter<File>, u64, bool)> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    let mut file = options
        .read(true)
        .open(path)
        .or_else(|_| options.read(false).open(path))?;
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut tail = [0];
    let partial_line = written > 0
        && match file
            .seek(SeekFrom::End(-1))
            .and_then(|_| file.read_exact(&mut tail))
        {
            Ok(()) => tail[0] != b'\n',
            // Append-only files remain usable. Growth during a failed write is
            // evidence of a short write even when the tail cannot be read.
            Err(_) => previous.is_some_and(|state| state.partial_line || written > state.flushed),
        };
    Ok((BufWriter::new(file), written, partial_line))
}

/// Thread-safe size-bounded rotating file sink (`name.ext` -> `name.1.ext` .. `name.N.ext`).
pub(super) struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    state: Mutex<RotatingState>,
    // The settings page must not wait on file I/O. Writers publish their
    // outcome while still holding the state lock, in actual write order.
    status: Mutex<LogWriteStatus>,
}

impl RotatingFile {
    pub(super) fn open(path: PathBuf, max_bytes: u64, max_backups: usize) -> io::Result<Self> {
        crate::fs_util::create_parent(&path)?;
        let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if existing_len >= max_bytes {
            rotate_backups(&path, max_backups);
        }
        let (file, written, partial_line) = open_append(&path, None)?;
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1024),
            max_backups,
            status: Mutex::default(),
            state: Mutex::new(RotatingState {
                file: Some(file),
                written,
                flushed: written,
                partial_line,
            }),
        })
    }

    pub(super) fn status(&self) -> LogWriteStatus {
        *self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record_result(&self, failed: bool) {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if failed {
            status.failures = status.failures.saturating_add(1);
        }
        status.last_write_failed = failed;
    }

    pub(super) fn write_bytes(&self, bytes: &[u8], flush: bool) {
        if bytes.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let retrying = state.file.is_none();
        // Flush on recovery so `last_write_failed` only clears once a real OS
        // write succeeds rather than when bytes only fit in the user-space buffer.
        let failed = self
            .write_locked(&mut state, bytes, flush || retrying)
            .is_err();
        if failed || retrying {
            self.record_result(failed);
        }
    }

    fn write_locked(&self, state: &mut RotatingState, bytes: &[u8], flush: bool) -> io::Result<()> {
        // Only put the handle back after success. On failure the next entry
        // reopens in append mode and refreshes the size after any partial write.
        let mut file = match state.file.take() {
            Some(file) => file,
            None => {
                let (file, written, partial_line) = open_append(&self.path, Some(state))?;
                state.written = written;
                state.flushed = written;
                state.partial_line = partial_line;
                file
            }
        };
        let separate = state.partial_line && bytes.ends_with(b"\n");
        let size = bytes.len().saturating_add(usize::from(separate)) as u64;
        if state.written > 0 && state.written.saturating_add(size) > self.max_bytes {
            file.flush()?;
            state.flushed = state.written;
            drop(file);
            let rotated = rotate_backups(&self.path, self.max_backups);
            let mut opts = OpenOptions::new();
            opts.create(true);
            if rotated {
                opts.truncate(true).write(true);
            } else {
                opts.append(true);
            }
            let raw = opts.open(&self.path)?;
            let next_len = if rotated {
                0
            } else {
                raw.metadata().map(|m| m.len()).unwrap_or(state.written)
            };
            file = BufWriter::new(raw);
            state.written = next_len;
            state.flushed = next_len;
        }
        if separate && state.written > 0 {
            file.write_all(b"\n")?;
            state.written = state.written.saturating_add(1);
        }
        file.write_all(bytes)?;
        state.written = state.written.saturating_add(bytes.len() as u64);
        if flush || separate {
            file.flush()?;
            state.flushed = state.written;
        } else {
            state.flushed = state.written.saturating_sub(file.buffer().len() as u64);
        }
        state.partial_line = false;
        state.file = Some(file);
        Ok(())
    }

    pub(super) fn flush(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = state.file.as_mut() {
            match file.flush() {
                Ok(()) => {
                    state.flushed = state.written;
                }
                Err(_) => {
                    state.file = None;
                    self.record_result(true);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn reopen_read_only(&self) {
        // Force write_all/flush to fail on every platform, regardless of directory permissions.
        self.state.lock().unwrap().file = Some(BufWriter::new(File::open(&self.path).unwrap()));
    }
}

pub(super) fn backup_path(base: &Path, index: usize) -> PathBuf {
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("iris");
    let ext = base.extension().and_then(|s| s.to_str());
    let file_name = match ext {
        Some(ext) if !ext.is_empty() => format!("{stem}.{index}.{ext}"),
        _ => format!("{stem}.{index}"),
    };
    base.with_file_name(file_name)
}

fn rotate_backups(base: &Path, max_backups: usize) -> bool {
    if max_backups == 0 {
        return match fs::remove_file(base) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(_) => false,
        };
    }
    let oldest = backup_path(base, max_backups);
    let _ = fs::remove_file(&oldest);
    for idx in (1..max_backups).rev() {
        let from = backup_path(base, idx);
        let to = backup_path(base, idx + 1);
        if from.exists() {
            let _ = fs::remove_file(&to);
            let _ = fs::rename(&from, &to);
        }
    }
    if base.exists() {
        let first = backup_path(base, 1);
        let _ = fs::remove_file(&first);
        fs::rename(base, &first).is_ok()
    } else {
        true
    }
}
