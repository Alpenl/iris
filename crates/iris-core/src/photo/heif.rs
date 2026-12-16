//! Seek through ISO BMFF boxes without loading the image or its `mdat`/`idat` container.

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use super::Mirror;
use super::containers::{ColourTag, Header, MAX_EXIF, MAX_ICC, ProbeGoal, add_mirror};
use super::exif;
use super::icc::{be16, be32};

const MAX_BOXES: usize = 4096;
const MAX_ITEM_TABLE: usize = 1 << 20;
const MAX_META_WINDOW: usize = 256 << 10;

/// Serves random reads inside a preloaded byte window (`meta` box) directly from RAM,
/// delegating out-of-window reads (e.g. EXIF extents inside `mdat`) to the underlying reader.
struct WindowReader<'a, R> {
    inner: &'a mut R,
    base: u64,
    data: Vec<u8>,
    pos: u64,
    inner_synced: bool,
}

impl<'a, R: Read + Seek> WindowReader<'a, R> {
    fn from_current(inner: &'a mut R, base: u64, max_len: usize) -> Self {
        let mut data = Vec::with_capacity(max_len.min(16 << 10));
        let mut buf = [0u8; 8192];
        while data.len() < max_len {
            let want = (max_len - data.len()).min(buf.len());
            match inner.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        Self {
            inner,
            base,
            data,
            pos: base,
            inner_synced: false,
        }
    }
}

impl<R: Read + Seek> Read for WindowReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if let Some(off) = self.pos.checked_sub(self.base)
            && let Ok(off) = usize::try_from(off)
            && off < self.data.len()
        {
            let n = out.len().min(self.data.len() - off);
            out[..n].copy_from_slice(&self.data[off..off + n]);
            self.pos += n as u64;
            self.inner_synced = false;
            return Ok(n);
        }
        if !self.inner_synced {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            self.inner_synced = true;
        }
        let n = self
            .inner
            .read(out)
            .inspect_err(|_| self.inner_synced = false)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for WindowReader<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match pos {
            SeekFrom::Start(p) => {
                self.pos = p;
                self.inner_synced = false;
                Ok(p)
            }
            SeekFrom::Current(delta) => {
                let next = self.pos.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "seek position overflow")
                })?;
                self.pos = next;
                self.inner_synced = false;
                Ok(next)
            }
            SeekFrom::End(delta) => {
                let next = self.inner.seek(SeekFrom::End(delta))?;
                self.pos = next;
                self.inner_synced = true;
                Ok(next)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Span {
    start: u64,
    end: u64,
}

impl Span {
    fn after(self, n: u64) -> Option<Self> {
        let start = self.start.checked_add(n)?;
        (start <= self.end).then_some(Self { start, ..self })
    }

    fn prefix<const N: usize>(self, r: &mut (impl Read + Seek)) -> Option<[u8; N]> {
        self.after(N as u64)?;
        r.seek(SeekFrom::Start(self.start)).ok()?;
        let mut bytes = [0; N];
        r.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn bytes(self, r: &mut (impl Read + Seek), limit: usize) -> Option<Vec<u8>> {
        let len = usize::try_from(self.end - self.start).ok()?;
        if len > limit {
            return None;
        }
        r.seek(SeekFrom::Start(self.start)).ok()?;
        let mut bytes = vec![0; len];
        r.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }
}

type Atom = ([u8; 4], Span);

fn next_atom(r: &mut (impl Read + Seek), rest: &mut Span) -> Option<Atom> {
    let h = rest.prefix::<8>(r)?;
    let (head, size) = match be32(&h) {
        0 => (8, rest.end - rest.start),
        1 => (16, u64::from_be_bytes(rest.after(8)?.prefix::<8>(r)?)),
        n => (8, u64::from(n)),
    };
    if size < head {
        return None;
    }
    let start = rest.start + head;
    let kind: [u8; 4] = h[4..].try_into().ok()?;
    // A prefix may end inside a container. Its complete child boxes are still usable.
    // Leaf spans must always fit, including colour profiles and EXIF extents.
    let size = if matches!(&kind, b"meta" | b"iprp" | b"ipco" | b"iinf" | b"iref") {
        size.min(rest.end - rest.start)
    } else {
        size
    };
    *rest = rest.after(size)?;
    Some((
        kind,
        Span {
            start,
            end: rest.start,
        },
    ))
}

fn children(r: &mut (impl Read + Seek), mut span: Span) -> Vec<Atom> {
    std::iter::from_fn(|| next_atom(r, &mut span))
        .take(MAX_BOXES)
        .collect()
}

fn find(atoms: &[Atom], kind: &[u8; 4]) -> Option<Span> {
    atoms.iter().find(|(k, _)| k == kind).map(|(_, span)| *span)
}

/// A sequence can advertise still-image compatibility as well as avis
/// or msf1. Require the complete brand list in the buffered prefix.
pub(super) fn still_avif_brand(prefix: &[u8]) -> bool {
    if prefix.get(4..12) != Some(b"ftypavif") {
        return false;
    }
    let Some(brands) = prefix.get(16..be32(prefix) as usize) else {
        return false;
    };
    let (brands, tail) = brands.as_chunks::<4>();
    tail.is_empty() && !brands.is_empty() && !brands.iter().any(|b| matches!(b, b"avis" | b"msf1"))
}

pub(super) fn probe<R: Read + Seek>(r: &mut R, h: &mut Header, goal: ProbeGoal) -> Option<()> {
    let end = r.seek(SeekFrom::End(0)).ok()?;
    r.seek(SeekFrom::Start(0)).ok()?;
    // Do not eagerly preload `meta` here: callers include `probe_remote`'s sparse HTTP
    // Range reader (where preloading unread `meta`/`idat` bytes wastes Range requests)
    // and `probe_bytes`'s in-memory `Cursor`.
    probe_inner(r, end, h, goal, false)
}

/// Probes local-file HEIF/AVIF starting from offset 0 when the caller already knows
/// `file_len` (preserving `BufReader`'s initial prefix and preloading `meta` into RAM).
pub(super) fn probe_with_len<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    h: &mut Header,
    goal: ProbeGoal,
) -> Option<()> {
    probe_inner(r, file_len, h, goal, true)
}

fn probe_meta(
    r: &mut (impl Read + Seek),
    file: Span,
    body: Span,
    h: &mut Header,
    goal: ProbeGoal,
) -> Option<()> {
    let meta = children(r, body.after(4)?);
    let primary = find(&meta, b"pitm").and_then(|span| match span.prefix::<1>(r)?[0] {
        0 => Some(u32::from(be16(&span.after(4)?.prefix::<2>(r)?))),
        1 => Some(be32(&span.after(4)?.prefix::<4>(r)?)),
        _ => None,
    });
    if goal != ProbeGoal::CaptureTimeOnly
        && let Some(iprp) = find(&meta, b"iprp")
    {
        properties(r, iprp, primary, h, goal == ProbeGoal::OrientationOnly);
    }
    if goal != ProbeGoal::OrientationOnly
        && let Some(data) = exif_item(r, file, &meta, primary)
        && let Some(offset) = data.get(..4).map(be32)
        && let Some(tiff) = data.get(4..).and_then(|b| b.get(offset as usize..))
    {
        exif::tiff(&mut Cursor::new(tiff), h, goal.exif_mode());
    }
    Some(())
}

fn probe_inner<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    h: &mut Header,
    goal: ProbeGoal,
    preload_meta: bool,
) -> Option<()> {
    let file = Span {
        start: 0,
        end: file_len,
    };
    let mut pos = 0u64;
    for _ in 0..MAX_BOXES {
        if file_len.saturating_sub(pos) < 8 {
            return None;
        }
        let mut head_bytes = [0u8; 8];
        r.read_exact(&mut head_bytes).ok()?;
        let (head, raw_size) = match be32(&head_bytes) {
            0 => (8u64, file_len - pos),
            1 => {
                if file_len.saturating_sub(pos) < 16 {
                    return None;
                }
                let mut ext = [0u8; 8];
                r.read_exact(&mut ext).ok()?;
                (16u64, u64::from_be_bytes(ext))
            }
            n => (8u64, u64::from(n)),
        };
        if raw_size < head {
            return None;
        }
        let kind: [u8; 4] = head_bytes[4..].try_into().ok()?;
        let avail = file_len - pos;
        let size = if &kind == b"meta" {
            raw_size.min(avail)
        } else if raw_size > avail {
            return None;
        } else {
            raw_size
        };
        let body = Span {
            start: pos + head,
            end: pos + size,
        };
        pos += size;
        if &kind != b"meta" {
            let skip = body.end - body.start;
            if skip > 0 {
                let skip_i64 = i64::try_from(skip).ok()?;
                r.seek(SeekFrom::Current(skip_i64)).ok()?;
            }
            continue;
        }
        if preload_meta {
            let window_cap = usize::try_from(body.end - body.start)
                .unwrap_or(MAX_META_WINDOW)
                .min(MAX_META_WINDOW);
            let mut wr = WindowReader::from_current(r, body.start, window_cap);
            return probe_meta(&mut wr, file, body, h, goal);
        }
        return probe_meta(r, file, body, h, goal);
    }
    None
}

fn properties(
    r: &mut (impl Read + Seek),
    iprp: Span,
    primary: Option<u32>,
    h: &mut Header,
    orientation_only: bool,
) -> Option<()> {
    if iprp.end - iprp.start > 16 << 20 {
        return None;
    }
    let boxes = children(r, iprp);
    let props = children(r, find(&boxes, b"ipco")?);
    let has_ipma = boxes.iter().any(|(k, _)| k == b"ipma");
    let target_id = primary.or_else(|| {
        boxes
            .iter()
            .filter(|(k, _)| k == b"ipma")
            .find_map(|(_, span)| {
                span.bytes(r, MAX_ITEM_TABLE)
                    .and_then(|d| first_ipma_item(&d))
            })
    });
    if let Some(id) = target_id
        && has_ipma
    {
        for (_, span) in boxes.iter().filter(|(k, _)| k == b"ipma") {
            if let Some(data) = span.bytes(r, MAX_ITEM_TABLE)
                && let Some(indices) = property_indices(&data, id)
            {
                for i in indices {
                    if let Some(atom) = i.checked_sub(1).and_then(|i| props.get(i)) {
                        // A thumbnail can have an AV1 configuration of its own.
                        // Only trust the explicitly identified primary item.
                        if !orientation_only && primary.is_some() && &atom.0 == b"av1C" {
                            h.primary_av1 = matches!(atom.1.prefix::<4>(r), Some([0x81, ..]));
                        }
                        property(r, *atom, h, true, orientation_only);
                    }
                }
            }
        }
    } else if !has_ipma {
        for atom in props {
            property(r, atom, h, false, orientation_only);
        }
    }
    Some(())
}

fn property(
    r: &mut (impl Read + Seek),
    (kind, body): Atom,
    h: &mut Header,
    associated: bool,
    orientation_only: bool,
) -> Option<()> {
    match &kind {
        b"colr" if !orientation_only => match &body.prefix::<4>(r)? {
            b"prof" | b"rICC" if !matches!(h.colour, Some(ColourTag::Icc(_))) => {
                h.colour = Some(ColourTag::Icc(body.after(4)?.bytes(r, MAX_ICC)?));
            }
            b"nclx" if h.colour.is_none() => {
                let values = body.after(4)?.prefix::<4>(r)?;
                h.colour = Some(ColourTag::Nclx {
                    primaries: be16(&values),
                    transfer: be16(&values[2..]),
                });
            }
            _ => {}
        },
        b"ispe" if !orientation_only && (associated || h.size.is_none()) => {
            let size = body.after(4)?.prefix::<8>(r)?;
            h.size = Some((be32(&size), be32(&size[4..])));
        }
        b"irot" => {
            h.rotate_cw = (h.rotate_cw + 360 - 90 * u16::from(body.prefix::<1>(r)?[0] & 3)) % 360
        }
        b"imir" => add_mirror(
            h,
            if body.prefix::<1>(r)?[0] & 1 == 0 {
                Mirror::Vertical
            } else {
                Mirror::Horizontal
            },
        ),
        _ => {}
    }
    Some(())
}

fn number(buf: &mut &[u8], width: usize) -> Option<u64> {
    let (raw, tail) = buf.split_at_checked(width)?;
    let mut word = [0; 8];
    word.get_mut(8usize.checked_sub(width)?..)?
        .copy_from_slice(raw);
    *buf = tail;
    Some(u64::from_be_bytes(word))
}

fn first_ipma_item(mut buf: &[u8]) -> Option<u32> {
    let flags = number(&mut buf, 4)?;
    let version = flags >> 24;
    if version > 1 || number(&mut buf, 4)? == 0 {
        return None;
    }
    number(&mut buf, if version == 0 { 2 } else { 4 }).map(|v| v as u32)
}

fn property_indices(mut buf: &[u8], id: u32) -> Option<Vec<usize>> {
    let flags = number(&mut buf, 4)?;
    let version = flags >> 24;
    if version > 1 {
        return None;
    }
    let wide = flags & 1 != 0;
    let width = if wide { 2 } else { 1 };
    let mut matched = Vec::new();
    for _ in 0..number(&mut buf, 4)?.min(MAX_BOXES as u64) {
        let item = number(&mut buf, if version == 0 { 2 } else { 4 })?;
        let count = number(&mut buf, 1)? as usize;
        if item == u64::from(id) {
            for _ in 0..count {
                matched
                    .push((number(&mut buf, width)? as usize) & if wide { 0x7fff } else { 0x7f });
            }
        } else {
            buf = buf.get(count * width..)?;
        }
    }
    (!matched.is_empty()).then_some(matched)
}

fn exif_item(
    r: &mut (impl Read + Seek),
    file: Span,
    meta: &[Atom],
    primary: Option<u32>,
) -> Option<Vec<u8>> {
    let iinf = find(meta, b"iinf")?;
    let version = iinf.prefix::<1>(r)?[0];
    let (count, mut rest) = if version == 0 {
        (
            usize::from(be16(&iinf.after(4)?.prefix::<2>(r)?)),
            iinf.after(6)?,
        )
    } else {
        (
            be32(&iinf.after(4)?.prefix::<4>(r)?) as usize,
            iinf.after(8)?,
        )
    };
    let mut ids = Vec::new();
    for _ in 0..count.min(MAX_BOXES) {
        let Some((kind, info)) = next_atom(r, &mut rest) else {
            break;
        };
        if &kind != b"infe" {
            continue;
        }
        // v2 and v3 explicitly name the item type, with 16- or 32-bit IDs.
        let Some([v]) = info.prefix::<1>(r) else {
            continue;
        };
        let id_width = match v {
            2 => 2,
            3 => 4,
            _ => continue,
        };
        let Some(fields) = info.after(4) else {
            continue;
        };
        if fields.after(id_width).and_then(|span| span.prefix::<6>(r)) == Some(*b"\0\0Exif") {
            let id = if id_width == 2 {
                fields.prefix::<2>(r).map(|raw| u32::from(be16(&raw)))
            } else {
                fields.prefix::<4>(r).map(|raw| be32(&raw))
            };
            ids.extend(id);
        }
    }
    if ids.is_empty() {
        return None;
    }
    ids.sort_unstable();
    let id = if let (Some(primary), Some(iref)) = (primary, find(meta, b"iref")) {
        referenced_exif(r, iref, primary, &ids)?
    } else if let [only] = ids[..] {
        only
    } else {
        return None;
    };
    let loc = find(meta, b"iloc")?.bytes(r, MAX_ITEM_TABLE)?;
    read_extents(r, &loc, id, file, find(meta, b"idat"))
}

fn referenced_exif(
    r: &mut (impl Read + Seek),
    iref: Span,
    primary: u32,
    ids: &[u32],
) -> Option<u32> {
    let width = match iref.prefix::<1>(r)?[0] {
        0 => 2,
        1 => 4,
        _ => return None,
    };
    let mut rest = iref.after(4)?;
    for _ in 0..MAX_BOXES {
        let (kind, span) = next_atom(r, &mut rest)?;
        if &kind != b"cdsc" {
            continue;
        }
        let data = span.bytes(r, (MAX_BOXES + 1) * width + 2)?;
        let mut buf = data.as_slice();
        let from = number(&mut buf, width)? as u32;
        if ids.binary_search(&from).is_err() {
            continue;
        }
        for _ in 0..number(&mut buf, 2)?.min(MAX_BOXES as u64) {
            if number(&mut buf, width)? == u64::from(primary) {
                return Some(from);
            }
        }
    }
    None
}

fn read_extents(
    r: &mut (impl Read + Seek),
    mut buf: &[u8],
    id: u32,
    file: Span,
    idat: Option<Span>,
) -> Option<Vec<u8>> {
    let version = number(&mut buf, 4)? >> 24;
    if version > 2 {
        return None;
    }
    let widths = number(&mut buf, 2)? as usize;
    let offset = widths >> 12;
    let length = (widths >> 8) & 15;
    let base = (widths >> 4) & 15;
    let index = if version == 0 { 0 } else { widths & 15 };
    if [offset, length, base, index]
        .iter()
        .any(|&w| !matches!(w, 0 | 4 | 8))
    {
        return None;
    }
    let id_width = if version == 2 { 4 } else { 2 };
    for _ in 0..number(&mut buf, id_width)?.min(MAX_BOXES as u64) {
        let item = number(&mut buf, id_width)?;
        let method = if version == 0 {
            0
        } else {
            number(&mut buf, 2)? & 15
        };
        let reference = number(&mut buf, 2)?;
        let base_offset = number(&mut buf, base)?;
        let count = number(&mut buf, 2)? as usize;
        if item != u64::from(id) {
            buf = buf.get(count * (index + offset + length)..)?;
            continue;
        }
        if reference != 0 || count > MAX_BOXES {
            return None;
        }
        let source = match method {
            0 => file,
            1 => idat?,
            _ => return None,
        };
        let source = source.after(base_offset)?;
        let mut out = Vec::new();
        for _ in 0..count {
            number(&mut buf, index)?;
            let extent = source.after(number(&mut buf, offset)?)?;
            let n = number(&mut buf, length)?;
            let n = if n == 0 { extent.end - extent.start } else { n };
            extent.after(n)?;
            let n = usize::try_from(n).ok()?;
            if n > MAX_EXIF - out.len() {
                return None;
            }
            let old = out.len();
            out.resize(old + n, 0);
            r.seek(SeekFrom::Start(extent.start)).ok()?;
            r.read_exact(&mut out[old..]).ok()?;
        }
        return Some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn window_reader_resyncs_inner_after_in_window_read() {
        let bytes: Vec<u8> = (0u8..=255).collect();
        let mut cursor = Cursor::new(bytes.as_slice());
        cursor.seek(SeekFrom::Start(64)).unwrap();
        let mut wr = WindowReader::from_current(&mut cursor, 64, 64);

        // Case 1: read immediately before window (sets inner_synced = true at 64),
        // then read across the cached window [64..128), then read past the window without seeking.
        wr.seek(SeekFrom::Start(50)).unwrap();
        let mut before = [0u8; 14];
        wr.read_exact(&mut before).unwrap();
        assert_eq!(before, bytes[50..64]);

        let mut inside = [0u8; 64];
        wr.read_exact(&mut inside).unwrap();
        assert_eq!(inside, bytes[64..128]);

        let mut after = [0u8; 16];
        wr.read_exact(&mut after).unwrap();
        assert_eq!(after, bytes[128..144]);

        // Case 2: SeekFrom::End lands at 64 (sets inner_synced = true), followed by
        // an in-window read and an out-of-window read with no intervening seek.
        wr.seek(SeekFrom::End(-192)).unwrap();
        let mut inside2 = [0u8; 64];
        wr.read_exact(&mut inside2).unwrap();
        assert_eq!(inside2, bytes[64..128]);

        let mut after2 = [0u8; 16];
        wr.read_exact(&mut after2).unwrap();
        assert_eq!(after2, bytes[128..144]);
    }

    #[test]
    fn probe_does_not_eagerly_prefetch_unread_meta_bytes() {
        struct CountingCursor<'a> {
            inner: Cursor<&'a [u8]>,
            bytes_read: usize,
        }
        impl Read for CountingCursor<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.bytes_read += n;
                Ok(n)
            }
        }
        impl Seek for CountingCursor<'_> {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.inner.seek(pos)
            }
        }

        // Minimal HEIF with `ispe` (4000x3000) + `irot` (90° CW) followed by a 200 KiB
        // unreferenced `idat` payload inside `meta` (e.g. embedded thumbnail bytes).
        let ftyp = iso_box(b"ftyp", b"mif1\0\0\0\0mif1heic");
        let pitm = iso_box(b"pitm", &[0, 0, 0, 0, 0, 1]);
        let mut ispe_body = vec![0u8; 12];
        ispe_body[4..8].copy_from_slice(&4000u32.to_be_bytes());
        ispe_body[8..12].copy_from_slice(&3000u32.to_be_bytes());
        let ispe = iso_box(b"ispe", &ispe_body);
        // irot angle=3 -> 270° CCW = 90° CW
        let irot = iso_box(b"irot", &[3]);
        let mut ipco_body = Vec::new();
        ipco_body.extend_from_slice(&ispe);
        ipco_body.extend_from_slice(&irot);
        let ipco = iso_box(b"ipco", &ipco_body);
        // ipma v0: 1 item (id=1), 2 associations -> prop 1 (ispe), prop 2 (irot)
        let ipma = iso_box(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 1, 2]);
        let mut iprp_body = Vec::new();
        iprp_body.extend_from_slice(&ipco);
        iprp_body.extend_from_slice(&ipma);
        let iprp = iso_box(b"iprp", &iprp_body);
        let huge_idat = iso_box(b"idat", &vec![0xAAu8; 200 * 1024]);

        let mut meta_body = vec![0u8; 4]; // FullBox version + flags
        meta_body.extend_from_slice(&pitm);
        meta_body.extend_from_slice(&iprp);
        meta_body.extend_from_slice(&huge_idat);
        let meta = iso_box(b"meta", &meta_body);

        let mut file = Vec::new();
        file.extend_from_slice(&ftyp);
        file.extend_from_slice(&meta);

        // `probe()` (used by remote sparse Range reader and `probe_bytes`) must NOT
        // preload the 200 KiB unread `idat` bytes.
        let mut counting = CountingCursor {
            inner: Cursor::new(&file),
            bytes_read: 0,
        };
        let mut h = Header::default();
        assert!(probe(&mut counting, &mut h, ProbeGoal::Full).is_some());
        assert_eq!(h.size, Some((4000, 3000)));
        assert_eq!(h.rotate_cw, 90);
        assert!(
            counting.bytes_read < 4096,
            "probe() eagerly read {} bytes instead of skipping unread 200 KiB idat",
            counting.bytes_read
        );

        // Local-file `probe_with_len()` still decodes identically via `WindowReader`.
        let mut h_local = Header::default();
        let mut local_cursor = Cursor::new(file.as_slice());
        assert!(
            probe_with_len(
                &mut local_cursor,
                file.len() as u64,
                &mut h_local,
                ProbeGoal::Full
            )
            .is_some()
        );
        assert_eq!(h_local.size, Some((4000, 3000)));
        assert_eq!(h_local.rotate_cw, 90);
    }
}
