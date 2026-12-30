//! Admission to the local decoder is intentionally narrower than local file
//! support. Reject playlists, manifests, external data references and mixed
//! containers even when the source calls them audio or video.
use std::io::{Read, Seek, SeekFrom};

#[cfg(test)]
#[path = "format/tests.rs"]
mod tests;

pub(super) fn header(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && ((&bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE")
            || (&bytes[4..8] == b"ftyp"
                && matches!(
                    &bytes[8..12],
                    b"isom" | b"iso2" | b"mp41" | b"mp42" | b"M4A "
                )))
}

pub(super) fn supported(input: &mut (impl Read + Seek), size: u64) -> bool {
    inspect(input, size).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tracks {
    Video,
    Audio,
    Multiple,
}

pub(super) fn inspect(input: &mut (impl Read + Seek), size: u64) -> Option<Tracks> {
    if input.seek(SeekFrom::End(0)).ok()? != size {
        return None;
    }
    input.rewind().ok()?;
    let mut first = [0u8; 44];
    input.read_exact(&mut first).ok()?;
    if !header(&first) {
        return None;
    }
    if &first[..4] == b"RIFF" {
        // Canonical PCM only. No extra chunks, external cues or embedded art.
        let channels = u16::from_le_bytes(first[22..24].try_into().ok()?);
        let rate = u32::from_le_bytes(first[24..28].try_into().ok()?);
        let data = u32::from_le_bytes(first[40..44].try_into().ok()?);
        return (u64::from(u32::from_le_bytes(first[4..8].try_into().ok()?)) + 8 == size
            && &first[12..22] == b"fmt \x10\0\0\0\x01\0"
            && (1..=2).contains(&channels)
            && (8_000..=192_000).contains(&rate)
            && first[28..32] == (u32::from(channels) * 2 * rate).to_le_bytes()
            && first[32..34] == (channels * 2).to_le_bytes()
            && &first[34..40] == b"\x10\0data"
            && data > 0
            && data.is_multiple_of(u32::from(channels) * 2)
            && u64::from(data) + 44 == size)
            .then_some(Tracks::Audio);
    }

    // Skip the media payload without allocating it. One bounded movie index
    // is sufficient for an ordinary, non-fragmented MP4 in either order.
    let mut offset = 0;
    let mut data = false;
    let mut movie = None;
    for _ in 0..32 {
        input.seek(SeekFrom::Start(offset)).ok()?;
        let mut head = [0; 8];
        input.read_exact(&mut head).ok()?;
        let n = u32::from_be_bytes(head[..4].try_into().ok()?);
        let end = offset.checked_add(u64::from(n))?;
        if n < 8 || end > size {
            return None;
        }
        match &head[4..] {
            b"ftyp" if offset == 0 && (16..=256).contains(&n) && n.is_multiple_of(4) => {}
            b"mdat" if !data && n > 8 => data = true,
            b"free" | b"skip" => {}
            b"moov" if movie.is_none() && n <= 2 * 1024 * 1024 => {
                let mut index = vec![0; n as usize - 8];
                input.read_exact(&mut index).ok()?;
                movie = Some(check_movie(&index)?);
            }
            _ => return None,
        }
        offset = end;
        if offset == size {
            return movie.filter(|_| data);
        }
    }
    None
}

type Atom<'a> = (&'a [u8; 4], &'a [u8]);

fn atoms(mut bytes: &[u8]) -> Option<Vec<Atom<'_>>> {
    let mut parts = Vec::new();
    while !bytes.is_empty() {
        if parts.len() >= 64 {
            return None;
        }
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let kind = bytes.get(4..8)?.try_into().ok()?;
        parts.push((kind, bytes.get(8..size)?));
        bytes = bytes.get(size..)?;
    }
    Some(parts)
}

fn unique<'a>(parts: &[Atom<'a>], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let mut values = parts.iter().filter(|p| p.0 == tag);
    let value = values.next()?.1;
    values.next().is_none().then_some(value)
}

fn check_movie(index: &[u8]) -> Option<Tracks> {
    let mut tracks = 0;
    let mut kind = None;
    for (tag, body) in atoms(index)? {
        match tag {
            b"mvhd" | b"free" | b"udta" => {}
            b"trak" if tracks < 16 => {
                let track = atoms(body)?;
                if track
                    .iter()
                    .any(|p| !matches!(p.0, b"tkhd" | b"edts" | b"mdia"))
                {
                    return None;
                }
                let media = atoms(unique(&track, b"mdia")?)?;
                let handler = unique(&media, b"hdlr")?.get(8..12)?;
                let info = atoms(unique(&media, b"minf")?)?;
                // Exactly one version-0 dref with one self-contained URL
                // record (flag 1 and no location). Alias and URN are denied.
                if unique(&info, b"dinf")?
                    != b"\0\0\0\x1cdref\0\0\0\0\0\0\0\x01\0\0\0\x0curl \0\0\0\x01"
                {
                    return None;
                }
                let table = atoms(unique(&info, b"stbl")?)?;
                let descriptions = unique(&table, b"stsd")?.strip_prefix(b"\0\0\0\0\0\0\0\x01")?;
                let samples = atoms(descriptions)?;
                let [(codec, sample)] = samples.as_slice() else {
                    return None;
                };
                if !sample.starts_with(b"\0\0\0\0\0\0\0\x01")
                    || !matches!(
                        (handler, *codec),
                        (b"vide", b"avc1" | b"hvc1" | b"hev1") | (b"soun", b"mp4a")
                    )
                {
                    return None;
                }
                kind = Some(if tracks > 0 {
                    Tracks::Multiple
                } else if handler == b"vide" {
                    Tracks::Video
                } else {
                    Tracks::Audio
                });
                tracks += 1;
            }
            _ => return None,
        }
    }
    kind
}
