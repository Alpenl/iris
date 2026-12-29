//! Bound metadata before opening a ZIP and detect names hidden by decoder deduplication.

fn short(bytes: &[u8], pos: usize) -> usize {
    u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize
}

fn long(bytes: &[u8], pos: usize) -> usize {
    u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("fixed header")) as usize
}

/// Plugin archives fit on one disk without ZIP64. The caller also compares this count
/// to the number of entries exposed by the ZIP decoder.
pub(crate) fn entry_count(bytes: &[u8], limit: usize) -> Option<usize> {
    let floor = bytes.len().saturating_sub(22 + u16::MAX as usize);
    let offset = bytes[floor..]
        .windows(22)
        .enumerate()
        .rev()
        .find_map(|(pos, end)| {
            let pos = floor + pos;
            (end.starts_with(b"PK\x05\x06") && bytes.len() - pos == 22 + short(end, 20))
                .then_some(pos)
        })?;
    let end = &bytes[offset..];
    let count = short(end, 10);
    let size = long(end, 12);
    let start = long(end, 16);
    if long(end, 4) != 0
        || short(end, 8) != count
        || count == 0
        || count > limit
        || size > 4 << 20
        || start.checked_add(size)? != offset
        || (offset >= 20 && bytes[offset - 20..].starts_with(b"PK\x06\x07"))
    {
        return None;
    }
    let mut directory = &bytes[start..offset];
    for _ in 0..count {
        let header = directory.get(..46)?;
        let name_len = short(header, 28);
        let name = directory.get(46..46 + name_len)?;
        let local = bytes.get(long(header, 42)..start)?;
        if !header.starts_with(b"PK\x01\x02")
            || short(header, 34) != 0
            || short(header, 8) & 1 != 0
            || name.is_empty()
            || !local.starts_with(b"PK\x03\x04")
            || local.len() < 30
            || local[6..10] != header[8..12]
            || short(local, 26) != name_len
            || local.get(30..30 + name_len)? != name
            || (30 + name_len + short(local, 28)).checked_add(long(header, 20))? > local.len()
        {
            return None;
        }
        directory = directory.get(46 + name_len + short(header, 30) + short(header, 32)..)?;
    }
    directory.is_empty().then_some(count)
}

#[cfg(test)]
mod tests {
    use super::entry_count;

    // One stored, empty "a" file. This exercise precedes decoding by the ZIP crate.
    fn one_file() -> Vec<u8> {
        let mut data = vec![0; 100];
        data[..4].copy_from_slice(b"PK\x03\x04");
        data[4] = 20;
        data[26] = 1;
        data[30] = b'a';
        data[31..35].copy_from_slice(b"PK\x01\x02");
        data[35] = 20;
        data[37] = 20;
        data[59] = 1;
        data[77] = b'a';
        data[78..82].copy_from_slice(b"PK\x05\x06");
        data[86] = 1;
        data[88] = 1;
        data[90] = 47;
        data[94] = 31;
        data
    }

    #[test]
    fn bounded_directory_and_comment() {
        let mut data = one_file();
        assert_eq!(entry_count(&data, 1), Some(1));
        assert_eq!(entry_count(&data, 0), None);
        data[98] = 2;
        data.extend_from_slice(b"ok");
        assert_eq!(entry_count(&data, 1), Some(1));
        data.push(0);
        assert_eq!(entry_count(&data, 1), None);
    }

    #[test]
    fn rejects_truncation_and_inconsistent_metadata() {
        let data = one_file();
        for i in 0..data.len() {
            assert_eq!(entry_count(&data[..i], 1), None, "prefix {i}");
        }
        // Local and central names, flags, offsets, disk and entry counts must agree.
        for i in [
            0, 6, 26, 30, 31, 39, 59, 61, 63, 65, 73, 77, 82, 84, 86, 88, 90, 94,
        ] {
            let mut changed = data.clone();
            changed[i] ^= 1;
            assert_eq!(entry_count(&changed, 1), None, "offset {i}");
        }
    }
}
