//! Narrow single-program TS subset. Each segment must start with its
//! own valid program tables. No hidden tracks or discontinuities.
use super::Result;
use iris_core::resource::ReadError::InvalidResponse as Invalid;

mod pes;
#[cfg(test)]
mod tests;

pub(super) const PACKET: usize = 188;

const CRC32_MPEG2: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc << 1) ^ if crc >> 31 == 0 { 0 } else { 0x04c1_1db7 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[derive(Default)]
pub(super) struct Transport {
    // At most 5 valid PIDs (PAT, SDT, PMT, video, audio); 8 inline slots avoid heap maps.
    counters: [(u16, u8); 8],
    counter_len: usize,
    pat: Vec<u8>,
    pmt: Vec<u8>,
}

impl Transport {
    #[inline]
    fn track_cc(&mut self, pid: u16, cc: u8) -> Option<u8> {
        for slot in &mut self.counters[..self.counter_len] {
            if slot.0 == pid {
                return Some(std::mem::replace(&mut slot.1, cc));
            }
        }
        if self.counter_len < self.counters.len() {
            self.counters[self.counter_len] = (pid, cc);
            self.counter_len += 1;
        }
        None
    }
}

#[derive(Default)]
struct Program {
    video: Option<u16>,
    audio: Option<u16>,
    clock: u16,
}

impl Transport {
    pub(super) fn segment(&mut self, bytes: &[u8], check: impl Fn() -> Result<()>) -> Result<()> {
        if bytes.is_empty() || !bytes.len().is_multiple_of(PACKET) {
            return Err(Invalid);
        }
        let (mut map, mut program, mut clock) = (None, None, false);
        let (mut video, mut audio) = (pes::Stream::default(), pes::Stream::default());
        for (index, packet) in bytes.as_chunks::<PACKET>().0.iter().enumerate() {
            if index.is_multiple_of(256) {
                check()?;
            }
            let (data, pcr) = payload(packet)?;
            let pid = word(packet, 1) & 0x1fff;
            let start = packet[1] & 0x40 != 0;
            if pid == 0x1fff {
                if start || pcr {
                    return Err(Invalid);
                }
                continue;
            }
            let cc = packet[3] & 15;
            if let Some(last) = self.track_cc(pid, cc)
                && cc != (last + u8::from(!data.is_empty())) & 15
            {
                return Err(Invalid);
            }
            if pcr {
                if program.as_ref().is_none_or(|p: &Program| pid != p.clock) {
                    return Err(Invalid);
                }
                clock = true;
            }
            if pid == 0 {
                let pat = section(data, start, 0)?;
                if pat.len() != 16 || word(pat, 8) == 0 {
                    return Err(Invalid);
                }
                unchanged(&mut self.pat, pat)?;
                map = Some((word(pat, 8), stream_pid(pat, 10)?));
            } else if pid == 0x11 {
                // Optional service description written by common TS muxers.
                section(data, start, 0x42)?;
            } else if let Some((number, table)) = map
                && pid == table
            {
                let pmt = section(data, start, 2)?;
                unchanged(&mut self.pmt, pmt)?;
                program = Some(Program::parse(pmt, number, table)?);
            } else {
                let program = program.as_ref().ok_or(Invalid)?;
                let is_video = Some(pid) == program.video;
                if !is_video && Some(pid) != program.audio {
                    return Err(Invalid);
                }
                if !data.is_empty() {
                    let stream = if is_video { &mut video } else { &mut audio };
                    stream.push(start, data, is_video)?;
                }
            }
        }
        let program = program.filter(|_| clock).ok_or(Invalid)?;
        if program.video.is_some() {
            video.finish(true)?;
        }
        if program.audio.is_some() {
            audio.finish(false)?;
        }
        check()
    }
}

fn word(data: &[u8], start: usize) -> u16 {
    u16::from_be_bytes([data[start], data[start + 1]])
}

fn payload(packet: &[u8]) -> Result<(&[u8], bool)> {
    if packet[0] != 0x47 || packet[1] & 0x80 != 0 || packet[3] & 0xc0 != 0 {
        return Err(Invalid);
    }
    let control = packet[3] & 0x30;
    if control == 0x10 {
        return Ok((&packet[4..], false));
    }
    let end = 5 + usize::from(packet[4]);
    if control == 0
        || end > PACKET
        || (end == PACKET) != (control == 0x20)
        || (end == PACKET && packet[1] & 0x40 != 0)
    {
        return Err(Invalid);
    }
    if end == 5 {
        return Ok((&packet[end..], false));
    }
    let flags = packet[5];
    let pcr = flags & 0x10 != 0;
    let padding = if pcr { 12 } else { 6 };
    if flags & !0x70 != 0
        || end < padding
        || (pcr && (packet[10] & 0x7e != 0x7e || word(packet, 10) & 0x1ff >= 300))
        || packet[padding..end].iter().any(|&b| b != 0xff)
    {
        return Err(Invalid);
    }
    Ok((&packet[end..], pcr))
}

fn section(payload: &[u8], start: bool, table: u8) -> Result<&[u8]> {
    if !start
        || payload.len() < 13
        || payload[0] != 0
        || payload[1] != table
        || payload[2] & 0xf0 != (if table == 0x42 { 0xf0 } else { 0xb0 })
        || payload[6] & 0xc1 != 0xc1
        || payload[7..9] != [0, 0]
    {
        return Err(Invalid);
    }
    let end = 4 + usize::from(word(payload, 2) & 0xfff);
    if !(13..=payload.len()).contains(&end) || payload[end..].iter().any(|&b| b != 0xff) {
        return Err(Invalid);
    }
    let data = &payload[1..end];
    let mut crc = u32::MAX;
    for &byte in data {
        crc = (crc << 8) ^ CRC32_MPEG2[((crc >> 24) as u8 ^ byte) as usize];
    }
    (crc == 0).then_some(data).ok_or(Invalid)
}

fn unchanged(previous: &mut Vec<u8>, current: &[u8]) -> Result<()> {
    if previous.is_empty() {
        previous.extend_from_slice(current);
        Ok(())
    } else {
        (previous == current).then_some(()).ok_or(Invalid)
    }
}

fn stream_pid(table: &[u8], offset: usize) -> Result<u16> {
    let raw = word(table, offset);
    (0xe020..0xffff)
        .contains(&raw)
        .then_some(raw & 0x1fff)
        .ok_or(Invalid)
}

impl Program {
    fn parse(data: &[u8], number: u16, table: u16) -> Result<Self> {
        // One or two streams, without program or ES descriptors.
        if !matches!(data.len(), 21 | 26) || word(data, 3) != number || word(data, 10) != 0xf000 {
            return Err(Invalid);
        }
        let mut program = Self {
            clock: stream_pid(data, 8)?,
            ..Self::default()
        };
        for entry in data[12..data.len() - 4].as_chunks::<5>().0 {
            let pid = stream_pid(entry, 1)?;
            if pid == table || word(entry, 3) != 0xf000 || program.contains(pid) {
                return Err(Invalid);
            }
            match entry[0] {
                0x1b if program.video.is_none() => program.video = Some(pid),
                0x0f if program.audio.is_none() => program.audio = Some(pid),
                _ => return Err(Invalid),
            }
        }
        if !program.contains(program.clock) {
            return Err(Invalid);
        }
        Ok(program)
    }

    fn contains(&self, pid: u16) -> bool {
        self.video == Some(pid) || self.audio == Some(pid)
    }
}
