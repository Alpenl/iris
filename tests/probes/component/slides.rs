//! Independent M3-2f experiment. Only static text and solid rectangles in a
//! bounded, macro-free OOXML presentation. No installation or desktop entry.
mod admission;
#[path = "../../../crates/iris-plugin-host/src/install/archive/directory.rs"]
mod directory;
#[path = "../pdf_component/fixture.rs"]
pub mod pdf;
mod presentation;

use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read, Write},
    process::ExitCode,
};
use zip::{CompressionMethod, ZipArchive};

const INPUT: usize = 256 << 10;
const EXPANDED: usize = 384 << 10;
const PART: usize = 64 << 10;
const BLOCK: usize = 512;
const OUTPUT: usize = 64 << 10;

fn archive(bytes: &[u8]) -> Option<BTreeMap<String, String>> {
    let count = directory::entry_count(bytes, 24)?;
    let mut package = ZipArchive::new(Cursor::new(bytes)).ok()?;
    if package.len() != count || package.offset() != 0 || !package.comment().is_empty() {
        return None;
    }
    let mut parts = BTreeMap::new();
    let mut budget = EXPANDED;
    for index in 0..count {
        let entry = package.by_index(index).ok()?;
        let name = std::str::from_utf8(entry.name_raw()).ok()?.to_owned();
        let len = usize::try_from(entry.size()).ok()?;
        if !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) || entry
            .unix_mode()
            .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || !(1..=PART).contains(&len)
            || !name.is_ascii()
            || name.len() > 96
            || name.split('/').any(|s| matches!(s, "" | "." | ".."))
            || name.contains([':', '\\', '%'])
        {
            return None;
        }
        budget = budget.checked_sub(len)?;
        let mut data = Vec::with_capacity(len);
        entry.take((len + 1) as u64).read_to_end(&mut data).ok()?;
        if data.len() != len || parts.insert(name, String::from_utf8(data).ok()?).is_some() {
            return None;
        }
    }
    Some(parts)
}

fn receive() -> io::Result<Vec<u8>> {
    let mut reader = io::stdin().lock();
    let mut writer = io::stdout().lock();
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let size = u32::from_le_bytes(header) as usize;
    if !(1..=INPUT).contains(&size) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut data = vec![0; size];
    // One credit authorizes one block. The host rechecks the original
    // identity, component generation and remaining time at every credit.
    for (index, part) in data.chunks_mut(BLOCK).enumerate() {
        writer.write_all(&((index * BLOCK) as u32).to_le_bytes())?;
        writer.flush()?;
        reader.read_exact(part)?;
    }
    if reader.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(data)
}

fn main() -> io::Result<ExitCode> {
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        return Ok(ExitCode::from(2));
    };
    if !matches!(mode.as_str(), "control" | "slides" | "partial" | "blocked") {
        return Ok(ExitCode::from(2));
    }
    if !admission::granted(&mode, args)? {
        return Ok(ExitCode::SUCCESS);
    }
    let Ok(data) = receive() else {
        return Ok(ExitCode::from(3));
    };
    let Some(pages) = archive(&data).and_then(presentation::convert) else {
        return Ok(ExitCode::from(4));
    };
    if pages.len() > OUTPUT {
        return Ok(ExitCode::from(5));
    }
    let mut writer = io::stdout().lock();
    if mode == "partial" {
        writer.write_all(&pages[..pages.len() / 2])?;
        writer.flush()?;
        return Ok(ExitCode::from(17));
    }
    if mode == "blocked" {
        std::thread::sleep(std::time::Duration::from_secs(30));
        return Ok(ExitCode::from(18));
    }
    writer.write_all(&pages)?;
    writer.flush()?;
    Ok(ExitCode::SUCCESS)
}
