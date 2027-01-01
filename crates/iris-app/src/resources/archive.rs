//! Bounded read-only ZIP/CBZ. Call from a managed I/O worker. The archive
//! owns exactly one grant, not a path, source credential or extraction root.
mod directory;
#[cfg(test)]
mod tests;

use super::{Data, MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose};
use directory::{Directory, END, LOCAL};
pub use directory::{Entry, MAX_ENTRY_BYTES};
use std::{
    cell::Cell,
    io::{self, Cursor, Read},
    ops::Range,
};
use zip::{ZipReadOptions, read::read_zipfile_from_stream_with_options};

type Result<T> = std::result::Result<T, ReadError>;
const INVALID: ReadError = ReadError::InvalidResponse;

/// Directory and member offsets belong to this exact representation. A
/// reopened selection, even with the same public ID, needs its own directory.
pub struct Archive {
    reader: ReadHandle,
    entries: Vec<Entry>,
}

impl Archive {
    pub(super) fn size(&self) -> u64 {
        self.reader.size()
    }

    pub(super) fn permits_offline_playback(&self) -> bool {
        self.reader.is_open_full()
            && self.reader.identity().account == 0
            && !matches!(self.reader.source.data, Data::Http(_))
    }

    /// Never fall back to a download. Even on small remote archives, fetch
    /// just the fixed trailer followed by exact central-directory ranges.
    pub fn open(reader: ReadHandle) -> Result<Self> {
        reader.check()?;
        if !matches!(reader.purpose(), ReadPurpose::Open | ReadPurpose::Preview)
            || reader.range() != (0..reader.size())
        {
            return Err(ReadError::Denied);
        }
        let size = reader.size();
        if size > u64::from(u32::MAX) {
            return Err(ReadError::LimitExceeded);
        }
        // One minimum local record and one minimum central record.
        if size < (LOCAL + 1 + 47 + END) as u64 {
            return Err(INVALID);
        }
        let mut tail = reader.read_at(size - END as u64, END)?;
        if !tail.starts_with(b"PK\x05\x06") && !matches!(reader.source.data, Data::Http(_)) {
            // Local comments can be inspected in a bounded suffix. Never
            // hunt for them in remote payloads or retry a rejected range.
            let suffix = (size as usize - LOCAL).min(END + u16::MAX as usize);
            tail = reader.read_at(size - suffix as u64, suffix)?;
        }
        let directory = Directory::locate(&tail, size)?;
        let mut bytes = Vec::with_capacity(directory.length);
        while bytes.len() < directory.length {
            let count = (directory.length - bytes.len()).min(MAX_READ_BYTES);
            let block = reader.read_at(directory.start + bytes.len() as u64, count)?;
            bytes.extend_from_slice(&block);
        }
        let entries = directory.parse(&bytes, || reader.check())?;
        reader.check_revision()?;
        Ok(Self { reader, entries })
    }

    /// In-memory cancellation and expiry only. Safe to check before presenting
    /// a worker's result. Use check() on the worker to also recheck local data.
    pub fn is_active(&self) -> bool {
        self.reader.check().is_ok()
    }

    pub fn check(&self) -> Result<()> {
        self.reader.check_revision()
    }

    pub fn cancel(&self) {
        self.reader.revoke();
    }

    /// Regular files in directory order, including unknown types. No path
    /// resolution, recursive archive mounting or implicit content filtering.
    pub fn entries(&self) -> Result<&[Entry]> {
        self.check()?;
        Ok(&self.entries)
    }

    /// Read one entry by its index in entries(). The caller's output limit
    /// can only narrow the hard limit on packed and expanded sizes.
    pub fn read(&self, index: usize, limit: usize) -> Result<Vec<u8>> {
        self.check()?;
        let entry = self.entries.get(index).ok_or(ReadError::InvalidRange)?;
        if entry.size > limit as u64 {
            return Err(ReadError::LimitExceeded);
        }
        let mut header = self.reader.read_at(entry.header, LOCAL)?;
        let layout = entry.layout(&header)?;
        let metadata = self
            .reader
            .read_at(entry.header + LOCAL as u64, layout.metadata)?;
        entry.validate_metadata(&metadata)?;
        header.extend_from_slice(&metadata);
        let end = layout.data + entry.compressed_size;
        if layout.descriptor != 0 {
            entry.validate_descriptor(&self.reader.read_at(end, layout.descriptor)?)?;
        }
        let stopped = Cell::new(false);
        let mut input = Member {
            reader: &self.reader,
            remaining: layout.data..end,
            block: Cursor::new(header),
            failure: None,
            stopped: &stopped,
        };
        let options = ZipReadOptions::new()
            .override_compressed_size(entry.compressed_size)
            .override_uncompressed_size(entry.size)
            .override_crc(entry.crc);
        let mut file = read_zipfile_from_stream_with_options(&mut input, options)
            .ok()
            .flatten()
            .ok_or(INVALID)?;
        let result = if file.name_raw() != entry.name.as_bytes()
            || file.encrypted()
            || !file.is_file()
            || file.size() != entry.size
            || file.compressed_size() != entry.compressed_size
            || file.crc32() != entry.crc
        {
            Err(INVALID)
        } else {
            self.decode(&mut file, entry.size as usize)
        };
        // A streaming ZipFile ordinarily drains unread compressed input in
        // Drop so it can reach a following file. There is no following file
        // in this authorization. In particular, never fetch after a failure.
        stopped.set(true);
        drop(file);
        if let Some(error) = input.failure {
            return Err(error);
        }
        self.check()?;
        let bytes = result?;
        (input.remaining.is_empty() && input.block.position() == input.block.get_ref().len() as u64)
            .then_some(bytes)
            .ok_or(INVALID)
    }

    fn decode(&self, file: &mut impl Read, size: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; size];
        for chunk in bytes.chunks_mut(64 << 10) {
            self.reader.check()?;
            file.read_exact(chunk).map_err(|_| INVALID)?;
        }
        (file.read(&mut [0]).map_err(|_| INVALID)? == 0)
            .then_some(bytes)
            .ok_or(INVALID)
    }
}

/// Feed one verified header and only its bounded payload to the streaming
/// decoder. A small decoder read must not cause a separate HTTP transaction.
struct Member<'a> {
    reader: &'a ReadHandle,
    remaining: Range<u64>,
    block: Cursor<Vec<u8>>,
    failure: Option<ReadError>,
    stopped: &'a Cell<bool>,
}

impl Read for Member<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.stopped.get() || out.is_empty() {
            return Ok(0);
        }
        let mut next = || -> Result<usize> {
            self.reader.check()?;
            if self.block.position() == self.block.get_ref().len() as u64
                && !self.remaining.is_empty()
            {
                let size =
                    ((self.remaining.end - self.remaining.start) as usize).min(MAX_READ_BYTES);
                self.block = Cursor::new(self.reader.read_at(self.remaining.start, size)?);
                self.remaining.start += size as u64;
            }
            self.block.read(out).map_err(|_| INVALID)
        };
        next().map_err(|err| {
            self.failure = Some(err);
            self.stopped.set(true);
            io::Error::other(err)
        })
    }
}
