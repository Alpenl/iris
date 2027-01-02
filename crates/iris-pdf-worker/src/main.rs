//! Standalone sandboxed offline PDF page worker (`iris-pdf-worker`).
//! Zero GPUI, libmpv, SQLite, or Wasmtime linkage. Seals OS isolation and
//! verifies denials BEFORE emitting `IRISPDF1` READY or reading PDF bytes.
mod protocol;
mod text;

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
use linux::Backend;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::Backend;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows::Backend;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct Backend;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl Backend {
    fn init_and_seal() -> Result<Self, u8> {
        Err(protocol::FAILED)
    }
    fn render(&self, _pdf: &[u8], _number: u32) -> Result<protocol::Frame, u8> {
        Err(protocol::FAILED)
    }
}

use protocol::{
    FAILED, MAX_CHUNK, MAX_INPUT_BYTES, MAX_PAGES, PAGE_NUMBER, READY, SIZE, decode, encode,
};
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

fn read_pdf_bounded(input: &mut impl Read, size: usize) -> Result<Vec<u8>, u8> {
    // Grow incrementally in bounded chunks so a spoofed 64 MiB header followed by
    // immediate EOF never forces a 64 MiB upfront allocation.
    let mut pdf = Vec::new();
    let mut rem = size;
    while rem > 0 {
        let step = rem.min(MAX_CHUNK);
        pdf.try_reserve(step).map_err(|_| SIZE)?;
        let start = pdf.len();
        pdf.resize(start + step, 0);
        input.read_exact(&mut pdf[start..]).map_err(|_| FAILED)?;
        rem -= step;
    }
    if input.read(&mut [0]).map_err(|_| FAILED)? != 0 {
        return Err(FAILED);
    }
    Ok(pdf)
}

fn run() -> Result<(), u8> {
    // Reject any unexpected command-line arguments: no fault backdoors or file paths.
    if std::env::args_os().nth(1).is_some() {
        return Err(7);
    }
    let backend = Backend::init_and_seal()?;

    let mut output = io::stdout().lock();
    output
        .write_all(&READY)
        .and_then(|()| output.flush())
        .map_err(|_| FAILED)?;

    let mut input = io::stdin().lock();
    let mut header = [[0u8; 4]; 2];
    input
        .read_exact(header.as_flattened_mut())
        .map_err(|_| FAILED)?;
    let [size, page] = decode(header);
    if !(1..=MAX_INPUT_BYTES).contains(&u64::from(size)) {
        return Err(SIZE);
    }
    if !(1..=MAX_PAGES).contains(&page) {
        return Err(PAGE_NUMBER);
    }
    let pdf = read_pdf_bounded(&mut input, size as usize)?;

    let frame = backend.render(&pdf, page)?;
    if frame.text.len() > MAX_CHUNK {
        return Err(FAILED);
    }
    let text_len = u32::try_from(frame.text.len()).map_err(|_| FAILED)?;
    let reply = encode([page, frame.count, frame.width, frame.height, text_len]);
    output.write_all(reply.as_flattened()).map_err(|_| FAILED)?;
    for bytes in [&frame.bgra, &frame.text] {
        for block in bytes.chunks(MAX_CHUNK) {
            output.write_all(block).map_err(|_| FAILED)?;
        }
    }
    output.flush().map_err(|_| FAILED)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}
