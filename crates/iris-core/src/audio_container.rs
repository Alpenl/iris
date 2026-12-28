//! Bounded file headers shared by cover extraction and direct loudness scans.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

pub(crate) fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> Option<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(total)
}

pub(crate) fn read_exact_array<const N: usize, R: Read>(r: &mut R) -> Option<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

pub(crate) const MAX_ID3_TAGS: usize = 4;
pub(crate) const MAX_ID3_BYTES: u64 = 24 * 1024 * 1024;

pub(crate) struct Id3Tag {
    pub major: u8,
    pub flags: u8,
    /// Only frames, padding and the optional extended header.
    pub body: Range<u64>,
    /// First byte after the entire tag, including any v2.4 footer.
    pub end: u64,
}

pub(crate) fn decode_synchsafe_u32(b: [u8; 4]) -> Option<u32> {
    if (b[0] | b[1] | b[2] | b[3]) & 0x80 != 0 {
        return None;
    }
    Some(
        (u32::from(b[0]) << 21)
            | (u32::from(b[1]) << 14)
            | (u32::from(b[2]) << 7)
            | u32::from(b[3]),
    )
}

/// Absence ends a tag sequence. A malformed tag must never be treated as audio.
pub(crate) fn read_id3_tag<R: Read + Seek>(
    r: &mut R,
    pos: u64,
    limit: u64,
) -> io::Result<Option<Id3Tag>> {
    if limit.saturating_sub(pos) < 10 {
        return Ok(None);
    }
    r.seek(SeekFrom::Start(pos))?;
    let mut header = [0u8; 10];
    r.read_exact(&mut header)?;
    if &header[..3] != b"ID3" {
        return Ok(None);
    }
    let invalid = io::ErrorKind::InvalidData;
    let major = header[3];
    let flags = header[5];
    if !matches!(major, 2..=4) || header[4] == 0xff {
        return Err(invalid.into());
    }
    let size = decode_synchsafe_u32([header[6], header[7], header[8], header[9]]).ok_or(invalid)?;
    let has_footer = major == 4 && flags & 0x10 != 0;
    let body_start = pos + 10;
    let size = u64::from(size);
    let span = size + if has_footer { 10 } else { 0 };
    if span > limit - body_start {
        return Err(invalid.into());
    }
    let body = body_start..body_start + size;
    if has_footer {
        r.seek(SeekFrom::Start(body.end))?;
        let mut footer = [0u8; 10];
        r.read_exact(&mut footer)?;
        if &footer[..3] != b"3DI" || footer[3..] != header[3..] {
            return Err(invalid.into());
        }
    }
    Ok(Some(Id3Tag {
        major,
        flags,
        body,
        end: body_start + span,
    }))
}

/// Returns the box type and payload bounds, leaving the reader at the payload.
pub(crate) fn read_mp4_box_header<R: Read + Seek>(
    r: &mut R,
    pos: u64,
    range_end: u64,
) -> Option<([u8; 4], u64, u64)> {
    let available = range_end.checked_sub(pos)?;
    if available < 8 {
        return None;
    }
    r.seek(SeekFrom::Start(pos)).ok()?;
    let head = read_exact_array::<8, _>(r)?;
    let kind = head[4..].try_into().ok()?;
    let (header, size) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
        0 => (8, available),
        1 if available >= 16 => (16, u64::from_be_bytes(read_exact_array(r)?)),
        n => (8, u64::from(n)),
    };
    if size < header || size > available {
        return None;
    }
    Some((kind, pos + header, pos + size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, ErrorKind};

    #[test]
    fn partial_reads_retry_only_interruptions() {
        struct FailOnce(Option<ErrorKind>);
        impl Read for FailOnce {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                self.0.take().map_or(Ok(0), |e| Err(e.into()))
            }
        }
        let source = |kind| {
            b"a".as_slice()
                .chain(FailOnce(Some(kind)))
                .chain(b"bc".as_slice())
        };
        let mut buf = [0; 4];
        assert_eq!(
            read_up_to(&mut source(ErrorKind::Interrupted), &mut buf),
            Some(3)
        );
        assert_eq!(&buf, b"abc\0");
        assert_eq!(
            read_up_to(&mut source(ErrorKind::PermissionDenied), &mut buf),
            None
        );
    }

    #[test]
    fn mp4_boxes_respect_the_enclosing_range() {
        let mut data = b"12\0\0\0\x01moov".to_vec();
        data.extend_from_slice(&20u64.to_be_bytes());
        data.extend_from_slice(b"abcde");
        let mut file = Cursor::new(data);
        assert_eq!(
            read_mp4_box_header(&mut file, 2, 22),
            Some((*b"moov", 18, 22))
        );
        assert_eq!(file.position(), 18);
        for limit in 0..22 {
            assert!(read_mp4_box_header(&mut file, 2, limit).is_none());
        }
        for size in [0, 15, u64::MAX] {
            file.get_mut()[10..18].copy_from_slice(&size.to_be_bytes());
            assert!(read_mp4_box_header(&mut file, 2, 22).is_none());
        }
        file.get_mut()[5] = 0;
        assert_eq!(
            read_mp4_box_header(&mut file, 2, 22),
            Some((*b"moov", 10, 22))
        );
    }
}
