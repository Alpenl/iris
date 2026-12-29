//! Bound metadata before opening a local author's single-disk, non-ZIP64 ZIP.
//! The ZIP library then checks local headers, overlap, hidden and duplicate entries.

pub(super) fn count(bytes: &[u8], limit: usize) -> Option<usize> {
    let pos = bytes.len().checked_sub(22)?;
    let end = &bytes[pos..];
    let short = |i| usize::from(u16::from_le_bytes([end[i], end[i + 1]]));
    let long = |i| short(i) | (short(i + 2) << 16);
    let count = short(10);
    let size = long(12);
    if !end.starts_with(b"PK\x05\x06")
        || long(4) != 0
        || short(8) != count
        || !(1..=limit).contains(&count)
        || size > 4 << 20
        || long(16).checked_add(size)? != pos
        || short(20) != 0
        || (pos >= 20 && bytes[pos - 20..].starts_with(b"PK\x06\x07"))
    {
        return None;
    }
    // Validate record boundaries even if the declared count is smaller than
    // the actual directory. Do not allow decoder-specific trailing records.
    let mut entries = &bytes[long(16)..pos];
    for _ in 0..count {
        let header = entries.get(..46)?;
        if !header.starts_with(b"PK\x01\x02") || header[34..36] != [0, 0] {
            return None;
        }
        let size_at = |i| usize::from(u16::from_le_bytes([header[i], header[i + 1]]));
        entries = entries.get(46 + size_at(28) + size_at(30) + size_at(32)..)?;
    }
    entries.is_empty().then_some(count)
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn no_hidden_records_truncation_disk_change_or_unbounded_count() {
        let mut data = [0; 69];
        data[..4].copy_from_slice(b"PK\x01\x02");
        data[28] = 1;
        data[46] = b'a';
        data[47..51].copy_from_slice(b"PK\x05\x06");
        data[55] = 1;
        data[57] = 1;
        data[59] = 47;
        assert_eq!(count(&data, 1), Some(1));
        assert_eq!(count(&data, 0), None);
        for n in 0..data.len() {
            assert_eq!(count(&data[..n], 1), None);
        }
        for i in [0, 28, 30, 32, 34, 47, 51, 53, 55, 57, 59, 63, 67] {
            let mut changed = data;
            changed[i] ^= 1;
            assert_eq!(count(&changed, 1), None, "offset {i}");
        }
    }
}
