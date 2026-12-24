//! Seekable, byte- and request-limited input for the same parsers used on local files.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use iris_base::net::http_client::{self, HttpCancel};
use iris_base::rt::CancelToken;

use super::containers::{PhotoFormat, ProbeGoal};
use super::{
    CaptureTime, FileVersion, Photo, detect_photo_format, finish_header, run_probe,
    run_probe_with_goal,
};

const PREFIX: usize = 256 << 10;
const READ_AHEAD: usize = 32 << 10;
const MAX_RANGE: usize = 1 << 20;
const MAX_BYTES: usize = 5 << 20;
const MAX_REQUESTS: usize = 16;
const SNIFF_BYTES: usize = 64;

type Reply = anyhow::Result<(Vec<u8>, Option<u64>)>;

struct Sparse<'a, F> {
    fetch: F,
    cancel: &'a HttpCancel,
    windows: Vec<(u64, Vec<u8>)>,
    pos: u64,
    end: u64,
    remaining_bytes: usize,
    remaining_requests: usize,
}

impl<'a, F: FnMut(u64, usize) -> Reply> Sparse<'a, F> {
    fn open(mut fetch: F, cancel: &'a HttpCancel) -> Option<Self> {
        if cancel.is_cancelled() {
            return None;
        }
        let (prefix, total) = fetch(0, PREFIX).ok()?;
        let end = total.unwrap_or(prefix.len() as u64);
        if prefix.is_empty() || prefix.len() as u64 > end.min(PREFIX as u64) {
            return None;
        }
        Some(Self {
            fetch,
            cancel,
            pos: 0,
            end,
            remaining_bytes: MAX_BYTES - prefix.len(),
            // An ignored range is a single bounded, self-contained prefix.
            remaining_requests: if total.is_some() { MAX_REQUESTS - 1 } else { 0 },
            windows: vec![(0, prefix)],
        })
    }

    fn window(&mut self, wanted: usize) -> io::Result<&[u8]> {
        let mut next = self.end;
        let mut hit = None;
        for (i, (start, bytes)) in self.windows.iter().enumerate() {
            if let Some(off) = self.pos.checked_sub(*start) {
                if off < bytes.len() as u64 {
                    hit = Some((i, off as usize));
                    break;
                }
            } else {
                next = next.min(*start);
            }
        }
        if let Some((i, off)) = hit {
            return Ok(&self.windows[i].1[off..]);
        }
        let len = wanted
            .clamp(READ_AHEAD, MAX_RANGE)
            .min(self.remaining_bytes) as u64;
        let len = len.min(next - self.pos) as usize;
        if self.remaining_requests == 0 || len == 0 {
            return Err(io::Error::other("photo metadata budget exhausted"));
        }
        self.remaining_requests -= 1;
        match (self.fetch)(self.pos, len) {
            Ok((bytes, Some(total)))
                if total == self.end && !bytes.is_empty() && bytes.len() <= len =>
            {
                self.remaining_bytes -= bytes.len();
                self.windows.push((self.pos, bytes));
                Ok(&self.windows.last().unwrap().1)
            }
            _ => {
                // Stop issuing requests, but leave previously received metadata readable.
                self.remaining_requests = 0;
                Err(io::Error::other("photo metadata range unavailable"))
            }
        }
    }
}

impl<F: FnMut(u64, usize) -> Reply> Read for Sparse<'_, F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("photo probe cancelled"));
        }
        if out.is_empty() || self.pos >= self.end {
            return Ok(0);
        }
        let bytes = self.window(out.len())?;
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<F> Seek for Sparse<'_, F> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.end.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid metadata offset"))?;
        Ok(self.pos)
    }
}

/// Bounded local reader that borrows the caller's reusable prefix buffer for the first 32 KiB
/// and falls back to bounded seek+read windows (same 16-range / 5 MiB caps as `Sparse`) for
/// tail EXIF blocks (e.g. WebP/HEIF/TIFF with late IFDs).
struct LocalSparse<'a> {
    file: File,
    prefix: &'a [u8],
    extra_windows: Vec<(u64, Vec<u8>)>,
    cancel: &'a CancelToken,
    pos: u64,
    end: u64,
    remaining_bytes: usize,
    remaining_requests: usize,
}

impl LocalSparse<'_> {
    fn window(&mut self, wanted: usize) -> io::Result<&[u8]> {
        if self.pos < self.prefix.len() as u64 {
            return Ok(&self.prefix[self.pos as usize..]);
        }
        let mut next = self.end;
        let mut hit = None;
        for (i, (start, bytes)) in self.extra_windows.iter().enumerate() {
            if let Some(off) = self.pos.checked_sub(*start) {
                if off < bytes.len() as u64 {
                    hit = Some((i, off as usize));
                    break;
                }
            } else {
                next = next.min(*start);
            }
        }
        if let Some((i, off)) = hit {
            return Ok(&self.extra_windows[i].1[off..]);
        }
        let len = wanted
            .clamp(READ_AHEAD, MAX_RANGE)
            .min(self.remaining_bytes) as u64;
        let len = len.min(next - self.pos) as usize;
        if self.remaining_requests == 0 || len == 0 {
            return Err(io::Error::other("photo metadata budget exhausted"));
        }
        self.remaining_requests -= 1;
        self.file.seek(SeekFrom::Start(self.pos))?;
        let mut bytes = vec![0; len];
        if self.file.read_exact(&mut bytes).is_err() {
            self.remaining_requests = 0;
            return Err(io::Error::other("photo metadata range unavailable"));
        }
        self.remaining_bytes -= bytes.len();
        self.extra_windows.push((self.pos, bytes));
        Ok(&self.extra_windows.last().unwrap().1)
    }
}

impl Read for LocalSparse<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("photo probe cancelled"));
        }
        if out.is_empty() || self.pos >= self.end {
            return Ok(0);
        }
        let bytes = self.window(out.len())?;
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for LocalSparse<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.end.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid metadata offset"))?;
        Ok(self.pos)
    }
}

/// Background directory sort only. Use the same bounded parser as remote
/// headers (16 ranges, 5 MiB total), but start with just 32 KiB. The version
/// identifies the open file, so a later path replacement can be rejected.
pub fn probe_capture_time(path: &Path, cancel: &CancelToken) -> Option<(CaptureTime, FileVersion)> {
    let mut scratch = Vec::new();
    probe_capture_time_with_buf(path, cancel, &mut scratch, false)
}

/// Fast-path EXIF capture-time probe for background directory sorts.
///
/// Reuses `scratch` for the initial 32 KiB prefix read, skips ICC decompression and non-date EXIF
/// tags, and honors `skip_network_check` when the caller has already verified the parent folder
/// is local (avoiding a per-file `statfs`/`GetDriveTypeW` syscall).
pub fn probe_capture_time_with_buf(
    path: &Path,
    cancel: &CancelToken,
    scratch: &mut Vec<u8>,
    skip_network_check: bool,
) -> Option<(CaptureTime, FileVersion)> {
    if cancel.is_cancelled()
        || (!skip_network_check && crate::library::is_slow_network_path(path))
        || !path.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let version = FileVersion::from_file(&file, &meta)?;
    let end = meta.len();
    let prefix_len = (READ_AHEAD as u64).min(end) as usize;
    if prefix_len == 0 {
        return None;
    }
    scratch.resize(prefix_len, 0);
    file.read_exact(scratch).ok()?;
    let fmt = detect_photo_format(scratch, None)?;
    if matches!(fmt, PhotoFormat::Gif | PhotoFormat::Bmp) {
        return None;
    }
    let mut input = LocalSparse {
        file,
        prefix: scratch.as_slice(),
        extra_windows: Vec::new(),
        cancel,
        pos: 0,
        end,
        remaining_bytes: MAX_BYTES.saturating_sub(prefix_len),
        remaining_requests: MAX_REQUESTS - 1,
    };
    Some((
        run_probe_with_goal(&mut input, fmt, ProbeGoal::CaptureTimeOnly).capture_time?,
        version,
    ))
}

/// Probes remote headers with at most 16 range reads totalling 5 MiB. A server that
/// ignores Range contributes only its initial 256 KiB. Unavailable fields stay unset.
pub fn probe_remote(
    url: &str,
    headers: &BTreeMap<String, String>,
    name_hint: Option<&str>,
    cancel: &HttpCancel,
) -> Photo {
    let Some(mut input) = Sparse::open(
        |start, len| http_client::fetch_range(url, headers, start, len, cancel),
        cancel,
    ) else {
        return Photo::default();
    };
    let mut head = [0; 12];
    let mut len = 0;
    while len < head.len() {
        match input.read(&mut head[len..]) {
            Ok(n) if n > 0 => len += n,
            _ => break,
        }
    }
    input.pos = 0;
    let Some(fmt) = detect_photo_format(&head[..len], name_hint) else {
        return Photo::default();
    };
    finish_header(run_probe(&mut input, fmt), fmt)
}

/// Detects a supported image from the response prefix without trusting the URL
/// path. Used for direct links such as extensionless image-host `/png` endpoints,
/// where a URL-only classification would otherwise default to video.
pub fn sniff_remote_photo(
    url: &str,
    headers: &BTreeMap<String, String>,
    cancel: &HttpCancel,
) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    let Ok((bytes, _)) = http_client::fetch_range(url, headers, 0, SNIFF_BYTES, cancel) else {
        return false;
    };
    detect_photo_format(&bytes, None).is_some()
}

#[cfg(test)]
#[path = "fixtures.rs"]
mod tests;
