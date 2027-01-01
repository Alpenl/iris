//! Only complete PES units with H.264 Annex B or AAC ADTS framing.
//! A structural gate, not a decoder or evidence of a rendered frame.
use super::{Invalid, Result};
use iris_core::resource::ReadError::LimitExceeded;

#[derive(Default)]
pub(super) struct Stream {
    bytes: Vec<u8>,
    first_verified: bool,
}

impl Stream {
    pub(super) fn push(&mut self, start: bool, data: &[u8], video: bool) -> Result<()> {
        if start && !self.bytes.is_empty() {
            self.finish(video)?;
            self.bytes.clear();
        }
        if self.bytes.is_empty() && !start {
            return Err(Invalid);
        }
        // At most one incomplete access unit per elementary stream.
        if self.bytes.len() + data.len() > 1024 * 1024 {
            return Err(LimitExceeded);
        }
        self.bytes.extend_from_slice(data);
        Ok(())
    }

    pub(super) fn finish(&mut self, video: bool) -> Result<()> {
        let pes = self.bytes.as_slice();
        if pes.len() < 14
            || pes[..3] != [0, 0, 1]
            || pes[6] & 0xf0 != 0x80
            || if video {
                pes[3] & 0xf0 != 0xe0
            } else {
                pes[3] & 0xe0 != 0xc0
            }
        {
            return Err(Invalid);
        }
        let length = u16::from_be_bytes([pes[4], pes[5]]) as usize;
        if !(video && length == 0) && length + 6 != pes.len() {
            return Err(Invalid);
        }
        let header = usize::from(pes[8]) + 9;
        if header >= pes.len() {
            return Err(Invalid);
        }
        match (pes[7], pes[8]) {
            (0x80, 5) if timestamp(&pes[9..], 0x20) => (),
            (0xc0, 10) if timestamp(&pes[9..], 0x30) && timestamp(&pes[14..], 0x10) => (),
            _ => return Err(Invalid),
        }
        if video {
            annex_b(&pes[header..], !self.first_verified)?;
        } else {
            adts(&pes[header..])?;
        }
        self.first_verified = true;
        Ok(())
    }
}

fn timestamp(data: &[u8], tag: u8) -> bool {
    data[0] & 0xf1 == (tag | 1) && data[2] & 1 == 1 && data[4] & 1 == 1
}

fn annex_b(bytes: &[u8], first: bool) -> Result<()> {
    if !bytes.starts_with(&[0, 0, 1]) && !bytes.starts_with(&[0, 0, 0, 1]) {
        return Err(Invalid);
    }
    let (mut sps, mut pps, mut picture, mut i) = (false, false, false, 2usize);
    while i < bytes.len() {
        let b = bytes[i];
        if b > 1 {
            i += 3;
            continue;
        }
        if b != 1 || bytes[i - 1] != 0 || bytes[i - 2] != 0 {
            i += 1;
            continue;
        }
        let nal = bytes
            .get(i + 1..)
            .filter(|n| n.len() >= 2 && n[0] & 0x80 == 0)
            .ok_or(Invalid)?;
        match nal[0] & 0x1f {
            7 if nal.len() >= 5 => sps = true,
            8 => pps = true,
            5 if !first || (sps && pps) => picture = true,
            1 if !first => picture = true,
            6 | 9 | 12 => (),
            _ => return Err(Invalid),
        }
        i += 3;
    }
    picture.then_some(()).ok_or(Invalid)
}

fn adts(mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        if data.len() < 7 || data[0] != 0xff || data[1] & 0xf6 != 0xf0 || (data[2] >> 2) & 15 > 12 {
            return Err(Invalid);
        }
        let size =
            usize::from(u16::from_be_bytes([data[3] & 3, data[4]])) * 8 + usize::from(data[5] >> 5);
        let header = if data[1] & 1 == 1 { 7 } else { 9 };
        if size <= header || size > data.len() {
            return Err(Invalid);
        }
        data = &data[size..];
    }
    Ok(())
}
