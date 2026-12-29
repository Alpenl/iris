//! The decoder may collapse duplicate names or search outside a selected
//! range. Inspect the bounded ZIP32 directory first, without visiting bodies.
use iris_base::text::has_control_or_bidi;
use iris_core::resource::ReadError::{
    self, Denied, InvalidResponse as Invalid, LimitExceeded as Limit,
};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, ReadError>;

pub(super) const END: usize = 22;
pub(super) const LOCAL: usize = 30;
pub const MAX_ENTRY_BYTES: usize = 32 << 20;
const MAX_ENTRIES: usize = 4096;
const MAX_DIRECTORY: usize = 4 << 20;
const MAX_EXPANDED: u64 = 1 << 30;
const MAX_EXTRA: usize = 4096;
const DESCRIPTOR: u16 = 8;

// These helpers only receive fixed-length records checked by the caller.
fn short(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn long(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        data[offset..offset + 4]
            .try_into()
            .expect("fixed ZIP record"),
    )
}

/// A regular file in central-directory order. Its name is display metadata,
/// never a filesystem path. Selection uses the index in this exact archive.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub compressed_size: u64,
    pub(super) header: u64,
    pub(super) crc: u32,
    method: u16,
    flags: u16,
    end: u64,
}

pub(super) struct Directory {
    pub start: u64,
    pub length: usize,
    count: usize,
}

pub(super) struct Layout {
    pub metadata: usize,
    pub data: u64,
    pub descriptor: usize,
}

fn validate_name(raw: &[u8]) -> Result<&str> {
    let name = std::str::from_utf8(raw).map_err(|_| Invalid)?;
    if name.len() > 1024 {
        return Err(Limit);
    }
    if name.contains(['\\', ':']) || has_control_or_bidi(name) {
        return Err(Denied);
    }
    let path = name.strip_suffix('/').unwrap_or(name);
    for (depth, part) in path.split('/').enumerate() {
        if depth >= 32 {
            return Err(Limit);
        }
        if part.is_empty() || part.ends_with(['.', ' ']) {
            return Err(Denied);
        }
    }
    Ok(name)
}

// Reject extensions which can reinterpret the approved name, size or codec.
// Unrelated metadata such as timestamps remains opaque.
fn extras(mut data: &[u8]) -> Result<()> {
    if data.len() > MAX_EXTRA {
        return Err(Limit);
    }
    while !data.is_empty() {
        let field = data.get(..4).ok_or(Invalid)?;
        match short(field, 0) {
            0x0001 | 0x0014..=0x0019 | 0x7075 | 0x9901 => return Err(Denied),
            _ => {}
        }
        data = data
            .get(4 + usize::from(short(field, 2))..)
            .ok_or(Invalid)?;
    }
    Ok(())
}

impl Directory {
    pub fn locate(tail: &[u8], size: u64) -> Result<Self> {
        if size > u64::from(u32::MAX) {
            return Err(Limit);
        }
        let mut records = tail.windows(END).enumerate().filter(|(pos, bytes)| {
            bytes.starts_with(b"PK\x05\x06")
                && pos + END + usize::from(short(bytes, 20)) == tail.len()
        });
        let (pos, record) = records.next().ok_or(Invalid)?;
        let offset = size.checked_sub((tail.len() - pos) as u64).ok_or(Invalid)?;
        let count = usize::from(short(record, 10));
        let length = long(record, 12) as usize;
        let start = u64::from(long(record, 16));
        if count > MAX_ENTRIES || length > MAX_DIRECTORY {
            return Err(Limit);
        }
        if records.next().is_some()
            || long(record, 4) != 0
            || usize::from(short(record, 8)) != count
            || count == 0
            || length < count * 47
            || start < (count * (LOCAL + 1)) as u64
            || start + length as u64 != offset
        {
            return Err(Invalid);
        }
        Ok(Self {
            start,
            length,
            count,
        })
    }

    pub fn parse(&self, mut data: &[u8], check: impl Fn() -> Result<()>) -> Result<Vec<Entry>> {
        if data.len() != self.length {
            return Err(Invalid);
        }
        let mut expanded = 0;
        let mut paths = BTreeMap::new();
        let mut entries = Vec::with_capacity(self.count);
        for _ in 0..self.count {
            check()?;
            let record = data.get(..46).ok_or(Invalid)?;
            if !record.starts_with(b"PK\x01\x02") || short(record, 34) != 0 {
                return Err(Invalid);
            }
            let name_end = 46 + usize::from(short(record, 28));
            let extra_end = name_end + usize::from(short(record, 30));
            let name = validate_name(data.get(46..name_end).ok_or(Invalid)?)?;
            extras(data.get(name_end..extra_end).ok_or(Invalid)?)?;
            data = data
                .get(extra_end + usize::from(short(record, 32))..)
                .ok_or(Invalid)?;
            let is_dir = name.ends_with('/');
            let attributes = long(record, 38);
            let kind = (attributes >> 16) & 0o170000;
            if (kind != 0 && kind != if is_dir { 0o040000 } else { 0o100000 })
                || attributes & 8 != 0
                || (!is_dir && attributes & 16 != 0)
            {
                return Err(Denied);
            }
            let key = name.trim_end_matches('/').to_lowercase();
            if paths.insert(key, is_dir).is_some() {
                return Err(Denied);
            }
            let flags = short(record, 8);
            let method = short(record, 10);
            // Only UTF-8, data descriptors and the two DEFLATE level bits.
            if flags & !0x080e != 0 || !matches!(method, 0 | 8) || (method == 0 && flags & 6 != 0) {
                return Err(Denied);
            }
            let compressed_size = u64::from(long(record, 20));
            let size = u64::from(long(record, 24));
            expanded += size;
            if size > MAX_ENTRY_BYTES as u64
                || compressed_size > MAX_ENTRY_BYTES as u64
                || expanded > MAX_EXPANDED
                || size > compressed_size * 256
            {
                return Err(Limit);
            }
            if (method == 0 && size != compressed_size)
                || (method == 8 && compressed_size == 0)
                || (is_dir && size != 0)
            {
                return Err(Invalid);
            }
            entries.push(Entry {
                name: name.to_owned(),
                size,
                compressed_size,
                header: u64::from(long(record, 42)),
                crc: long(record, 16),
                method,
                flags,
                end: self.start,
            });
        }
        if !data.is_empty() {
            return Err(Invalid);
        }
        // Directory records are optional. An ordinary file cannot shadow a
        // directory, even if the directory is implied and listed first.
        for name in paths.keys() {
            check()?;
            for (i, _) in name.match_indices('/') {
                if paths.get(&name[..i]) == Some(&false) {
                    return Err(Denied);
                }
            }
        }
        // Bound each member by the next local header, independently of the
        // order in which the central directory lists them.
        let mut order = (0..entries.len()).collect::<Vec<_>>();
        order.sort_unstable_by_key(|&i| entries[i].header);
        let mut end = self.start;
        for i in order.into_iter().rev() {
            let entry = &mut entries[i];
            let min = entry.header
                + LOCAL as u64
                + entry.name.len() as u64
                + entry.compressed_size
                + if entry.flags & DESCRIPTOR != 0 { 12 } else { 0 };
            if min > end || end - min > MAX_EXTRA as u64 + 4 {
                return Err(Invalid);
            }
            entry.end = end;
            end = entry.header;
        }
        if end != 0 {
            return Err(Invalid);
        }
        entries.retain(|entry| !entry.name.ends_with('/'));
        check()?;
        Ok(entries)
    }
}

impl Entry {
    pub(super) fn layout(&self, header: &[u8]) -> Result<Layout> {
        if header.len() != LOCAL
            || !header.starts_with(b"PK\x03\x04")
            || short(header, 6) != self.flags
            || short(header, 8) != self.method
            || usize::from(short(header, 26)) != self.name.len()
        {
            return Err(Invalid);
        }
        let descriptor = self.flags & DESCRIPTOR != 0;
        for (offset, expected) in [
            (14, u64::from(self.crc)),
            (18, self.compressed_size),
            (22, self.size),
        ] {
            let actual = u64::from(long(header, offset));
            if actual != expected && !(descriptor && actual == 0) {
                return Err(Invalid);
            }
        }
        let extra = usize::from(short(header, 28));
        if extra > MAX_EXTRA {
            return Err(Limit);
        }
        let metadata = self.name.len() + extra;
        let data = self.header + LOCAL as u64 + metadata as u64;
        let trailing = self
            .end
            .checked_sub(data + self.compressed_size)
            .ok_or(Invalid)?;
        if !matches!((descriptor, trailing), (false, 0) | (true, 12 | 16)) {
            return Err(Invalid);
        }
        Ok(Layout {
            metadata,
            data,
            descriptor: trailing as usize,
        })
    }

    pub(super) fn validate_metadata(&self, bytes: &[u8]) -> Result<()> {
        extras(bytes.strip_prefix(self.name.as_bytes()).ok_or(Invalid)?)
    }

    pub(super) fn validate_descriptor(&self, bytes: &[u8]) -> Result<()> {
        let descriptor = match bytes.len() {
            12 => bytes,
            16 => bytes.strip_prefix(b"PK\x07\x08").ok_or(Invalid)?,
            _ => return Err(Invalid),
        };
        if long(descriptor, 0) != self.crc
            || u64::from(long(descriptor, 4)) != self.compressed_size
            || u64::from(long(descriptor, 8)) != self.size
        {
            return Err(Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent fixed ZIP32 directory for stored one-byte members. There
    // are deliberately no bodies or local headers in the supplied buffer.
    fn make(names: &[&str]) -> (Directory, Vec<u8>) {
        let mut bytes = Vec::new();
        let mut offset = 0u32;
        for name in names {
            let mut header = [0; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            header[20] = 1;
            header[24] = 1;
            header[28] = name.len() as u8;
            header[42..46].copy_from_slice(&offset.to_le_bytes());
            offset += (LOCAL + name.len() + 1) as u32;
            bytes.extend_from_slice(&header);
            bytes.extend_from_slice(name.as_bytes());
        }
        (
            Directory {
                start: offset as u64,
                length: bytes.len(),
                count: names.len(),
            },
            bytes,
        )
    }

    #[test]
    fn no_misleading_names_aliases_or_file_directory_collisions() {
        for invalid in [
            "a/../b",
            "/absolute",
            "C:/x",
            r"a\b",
            "a//b",
            "./a",
            "..",
            "a/./b",
            "line\nbreak",
            "a\u{202e}x",
            "a\0b",
            "x. ",
            "part:stream",
        ] {
            let (dir, bytes) = make(&[invalid]);
            assert_eq!(
                dir.parse(&bytes, || Ok(())).err(),
                Some(Denied),
                "{invalid:?}"
            );
        }
        for names in [["a", "a"], ["A", "a"], ["a", "a/b"], ["a/b", "A"]] {
            let (dir, bytes) = make(&names);
            assert_eq!(dir.parse(&bytes, || Ok(())).err(), Some(Denied));
        }
        let (dir, bytes) = make(&["章/002.png", "章/001.png"]);
        let entries = dir.parse(&bytes, || Ok(())).unwrap();
        assert_eq!(entries[0].name, "章/002.png");
        assert_eq!(entries[1].name, "章/001.png");
        let visits = std::cell::Cell::new(0);
        assert_eq!(
            dir.parse(&bytes, || {
                visits.set(visits.get() + 1);
                if visits.get() == 2 {
                    Err(ReadError::Revoked)
                } else {
                    Ok(())
                }
            })
            .err(),
            Some(ReadError::Revoked)
        );
    }

    #[test]
    fn refuses_overlap_encryption_links_unsupported_codecs_and_false_sizes() {
        let (dir, bytes) = make(&["a", "b"]);
        for (offset, value) in [
            (8, 1),
            (10, 99),
            (20, 2),
            (34, 1),
            (41, 0xa0),
            (47 + 42, 0),
            (28, 254),
        ] {
            let mut broken = bytes.clone();
            broken[offset] = value;
            assert!(dir.parse(&broken, || Ok(())).is_err(), "offset {offset}");
        }
        for too_large in [257, MAX_ENTRY_BYTES as u32 + 1] {
            let mut broken = bytes.clone();
            broken[10] = 8;
            broken[24..28].copy_from_slice(&too_large.to_le_bytes());
            assert_eq!(dir.parse(&broken, || Ok(())).err(), Some(Limit));
        }
        for len in 0..bytes.len() {
            assert!(dir.parse(&bytes[..len], || Ok(())).is_err());
        }
    }

    #[test]
    fn footer_rejects_multidisk_trailing_bytes_contradictory_counts_and_large_directories() {
        let mut footer = [0; END];
        footer[..4].copy_from_slice(b"PK\x05\x06");
        footer[8] = 1;
        footer[10] = 1;
        footer[12] = 47;
        footer[16] = 32;
        assert!(Directory::locate(&footer, 101).is_ok());
        for pos in [4, 6, 8, 10, 12, 16, 20] {
            let mut broken = footer;
            broken[pos] += 1;
            assert!(Directory::locate(&broken, 101).is_err());
        }
        assert!(Directory::locate(&footer, 102).is_err());
        let mut comment = footer.to_vec();
        comment[20] = 2;
        comment.extend_from_slice(b"ok");
        assert!(Directory::locate(&comment, 103).is_ok());
        footer[15] = 1;
        assert_eq!(Directory::locate(&footer, 101).err(), Some(Limit));
        footer[15] = 0;
        footer[11] = 17;
        assert_eq!(Directory::locate(&footer, 101).err(), Some(Limit));
    }

    #[test]
    fn selected_local_header_and_data_descriptor_are_bound_to_the_same_entry() {
        let (mut dir, mut bytes) = make(&["a"]);
        dir.start += 16;
        bytes[8] = 8;
        let entry = dir.parse(&bytes, || Ok(())).unwrap().remove(0);
        let mut local = [0; LOCAL];
        local[..4].copy_from_slice(b"PK\x03\x04");
        local[6] = 8;
        local[26] = 1;
        let layout = entry.layout(&local).unwrap();
        assert_eq!(
            (layout.metadata, layout.data, layout.descriptor),
            (1, 31, 16)
        );
        assert_eq!(entry.validate_metadata(b"b"), Err(Invalid));
        assert_eq!(entry.validate_metadata(b"a\x01\x00\x00\x00"), Err(Denied));
        for i in [0, 6, 8, 14, 18, 22, 26, 28] {
            let mut changed = local;
            changed[i] = 2;
            assert!(entry.layout(&changed).is_err());
        }
        let mut descriptor = [0; 16];
        descriptor[..4].copy_from_slice(b"PK\x07\x08");
        descriptor[8] = 1;
        descriptor[12] = 1;
        assert_eq!(entry.validate_descriptor(&descriptor), Ok(()));
        assert_eq!(entry.validate_descriptor(&descriptor[4..]), Ok(()));
        for i in [0, 4, 8, 12] {
            let mut changed = descriptor;
            changed[i] ^= 1;
            assert_eq!(entry.validate_descriptor(&changed), Err(Invalid));
        }
    }
}
