//! Isolated PDF probe worker. Compile separately from the desktop.
//! On macOS, renders pages via PDFKit and exercises fixed fault modes.
//! On Linux/Windows, exercises the fixed fault modes while normal rendering
//! uses the production `iris-pdf-worker` executable.
#[cfg(target_os = "macos")]
mod native;
#[path = "../../../apps/desktop/src/platform/pdf/record.rs"]
mod record;

use record::{MAX_CHUNK, MAX_INPUT_BYTES, MAX_PAGES, PAGE_NUMBER, READY, SIZE};
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

const FAILED: u8 = 1;

#[cfg(target_os = "macos")]
fn restricted() -> Result<(), u8> {
    use std::fs::File;
    #[repr(C)]
    struct Limits {
        soft: u64,
        hard: u64,
    }
    unsafe extern "C" {
        fn getrlimit(resource: i32, limits: *mut Limits) -> i32;
        fn setrlimit(resource: i32, limits: *const Limits) -> i32;
    }
    // Darwin RLIMIT_CPU, FSIZE, CORE, and NOFILE. The host checks actual
    // resident size separately; Darwin's address-space limit is not portable.
    for (resource, value) in [(0, 6), (1, 0), (4, 0), (8, 64)] {
        let mut limits = Limits { soft: 0, hard: 0 };
        // SAFETY: getrlimit initializes both rlim_t values on success.
        if unsafe { getrlimit(resource, &mut limits) } != 0 {
            return Err(30 + resource as u8);
        }
        limits.soft = limits.soft.min(value);
        limits.hard = limits.hard.min(value);
        // SAFETY: setrlimit copies the two rlim_t values before returning.
        if unsafe { setrlimit(resource, &limits) } != 0 {
            return Err(20 + resource as u8);
        }
    }
    // The probe owns this empty scratch directory and a readable neighbor.
    // A denied launch must stop BEFORE accepting any document bytes.
    fn denied<T>(result: io::Result<T>) -> bool {
        result.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
    }
    if !denied(File::open("neighbor")) {
        return Err(10);
    }
    if !denied(File::create_new("denied")) {
        return Err(11);
    }
    if !denied(std::net::TcpListener::bind(("127.0.0.1", 0))) {
        return Err(12);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn restricted() -> Result<(), u8> {
    Ok(())
}

fn run() -> Result<(), u8> {
    let mut args = std::env::args_os().skip(1);
    let fault = args.next().unwrap_or_default();
    if args.next().is_some() {
        return Err(7);
    }
    restricted()?;
    let mut output = io::stdout().lock();
    if fault == "wrong-handshake" {
        return output.write_all(b"UNKNOWN!").map_err(|_| FAILED);
    }
    output
        .write_all(&READY)
        .and_then(|()| output.flush())
        .map_err(|_| FAILED)?;
    let mut input = io::stdin().lock();
    let mut header = [[0; 4]; 2];
    input
        .read_exact(header.as_flattened_mut())
        .map_err(|_| FAILED)?;
    let [size, page] = record::decode(header);
    if !(1..=MAX_INPUT_BYTES).contains(&u64::from(size)) {
        return Err(SIZE);
    }
    if !(1..=MAX_PAGES).contains(&page) {
        return Err(PAGE_NUMBER);
    }
    let mut pdf = vec![0; size as usize];
    for block in pdf.chunks_mut(MAX_CHUNK) {
        input.read_exact(block).map_err(|_| FAILED)?;
    }
    if input.read(&mut [0]).map_err(|_| FAILED)? != 0 {
        return Err(FAILED);
    }
    match fault.to_str() {
        Some("") => {}
        Some("stall") => {
            std::thread::sleep(std::time::Duration::from_secs(30));
            return Err(8);
        }
        Some("partial") => {
            output.write_all(&[0; 8]).map_err(|_| FAILED)?;
            return Err(17);
        }
        Some("extra") => {
            output
                .write_all(record::encode([page, page, 1, 1, 0]).as_flattened())
                .map_err(|_| FAILED)?;
            return output.write_all(&[255; 5]).map_err(|_| FAILED);
        }
        _ => return Err(7),
    }
    #[cfg(target_os = "macos")]
    {
        let frame = native::render(&pdf, page)?;
        let header = record::encode([
            page,
            frame.count,
            frame.width,
            frame.height,
            frame.text.len() as u32,
        ]);
        output
            .write_all(header.as_flattened())
            .map_err(|_| FAILED)?;
        for bytes in [&frame.bgra, &frame.text] {
            for block in bytes.chunks(MAX_CHUNK) {
                output.write_all(block).map_err(|_| FAILED)?;
            }
        }
        output.flush().map_err(|_| FAILED)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (&pdf, page);
        Err(7)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}
