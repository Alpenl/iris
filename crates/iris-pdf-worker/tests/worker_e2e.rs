//! End-to-end tests for the standalone `iris-pdf-worker` binary (`CARGO_BIN_EXE_iris-pdf-worker`).
//! Verifies strict CLI rejection, sandboxed self-verification, 80-page fixture rendering,
//! rotation, text extraction, invalid page number, and truncated PDF rejection.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "../../../tests/probes/pdf_component/fixture.rs"]
mod fixture;

use std::process::{Command, Stdio};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{
    io::{Read, Write},
    path::Path,
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
const READY: [u8; 8] = *b"IRISPDF1";
const WORKER: &str = env!("CARGO_BIN_EXE_iris-pdf-worker");

#[test]
fn rejects_unexpected_command_line_arguments_before_handshake() {
    let output = Command::new(WORKER)
        .arg("--unexpected")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn unconfined_launch_refuses_to_emit_ready() {
    let output = Command::new(WORKER).stdin(Stdio::null()).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn spawn_isolated(worker: &Path) -> Command {
    #[cfg(target_os = "macos")]
    {
        const POLICY: &str = r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow process-exec file-read* file-map-executable (literal (param "WORKER")))
(allow file-read-metadata (literal (param "DIR")))"#;
        let canonical = worker.canonicalize().unwrap();
        let dir = canonical.parent().unwrap();
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.env_clear()
            .current_dir("/")
            .arg("-D")
            .arg(format!("WORKER={}", canonical.display()))
            .arg("-D")
            .arg(format!("DIR={}", dir.display()))
            .arg("-p")
            .arg(POLICY)
            .arg(&canonical);
        cmd
    }
    #[cfg(target_os = "linux")]
    {
        // Linux worker self-seals with Landlock + PR_SET_NO_NEW_PRIVS + seccomp-bpf + rlimit.
        let mut cmd = Command::new(worker);
        cmd.env_clear().current_dir("/");
        cmd
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct RenderedFrame {
    count: u32,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    text: String,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn send_raw_request(req: Vec<u8>) -> Result<Vec<u8>, Option<i32>> {
    let mut child = spawn_isolated(Path::new(WORKER))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut ready = [0u8; 8];
    if stdout.read_exact(&mut ready).is_err() {
        return Err(child.wait().unwrap().code());
    }
    assert_eq!(ready, READY);

    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&req);
        drop(stdin);
    });
    let mut reply = Vec::new();
    stdout.read_to_end(&mut reply).unwrap();
    writer.join().unwrap();
    let status = child.wait().unwrap();
    if !status.success() {
        return Err(status.code());
    }
    Ok(reply)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_page(pdf: &[u8], page: u32) -> Result<RenderedFrame, Option<i32>> {
    let mut req = Vec::with_capacity(8 + pdf.len());
    req.extend_from_slice(&(pdf.len() as u32).to_le_bytes());
    req.extend_from_slice(&page.to_le_bytes());
    req.extend_from_slice(pdf);
    let reply = send_raw_request(req)?;
    assert!(reply.len() >= 20);
    let number = u32::from_le_bytes(reply[0..4].try_into().unwrap());
    let count = u32::from_le_bytes(reply[4..8].try_into().unwrap());
    let width = u32::from_le_bytes(reply[8..12].try_into().unwrap());
    let height = u32::from_le_bytes(reply[12..16].try_into().unwrap());
    let text_len = u32::from_le_bytes(reply[16..20].try_into().unwrap()) as usize;
    assert_eq!(number, page);
    let px_len = width as usize * height as usize * 4;
    assert_eq!(reply.len(), 20 + px_len + text_len);
    Ok(RenderedFrame {
        count,
        width,
        height,
        bgra: reply[20..20 + px_len].to_vec(),
        text: String::from_utf8(reply[20 + px_len..].to_vec()).unwrap(),
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn isolated_worker_renders_80_page_fixture_rotation_text_and_rejects_bad_inputs() {
    let sample = fixture::sample(80);
    let page3 = match run_page(&sample, 3) {
        Ok(res) => res,
        Err(Some(40)) if cfg!(target_os = "linux") => {
            // Minimal Linux host without libpoppler-glib.so.8 fails closed cleanly with exit 40.
            assert!(
                std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
                "IRIS_REQUIRE_PDF_WORKER set but libpoppler-glib.so.8 was missing (exit 40)"
            );
            return;
        }
        Err(code) => panic!("unexpected worker failure: exit {code:?}"),
    };
    assert_eq!((page3.count, page3.width, page3.height), (80, 2048, 1024));
    assert_eq!(page3.text.trim(), "Page 3");
    assert_eq!(&page3.bgra[..4], &[0, 0, 255, 255]); // top-left red (BGRA)
    assert_eq!(&page3.bgra[page3.bgra.len() - 4..], &[255, 0, 0, 255]); // bottom-right blue (BGRA)

    let page80 = run_page(&sample, 80).unwrap();
    assert_eq!(
        (page80.count, page80.width, page80.height),
        (80, 2048, 1024)
    );
    assert_eq!(page80.text.trim(), "Page 80");

    // Page 2 has /Rotate 90 -> portrait 1024x2048.
    let page2 = run_page(&sample, 2).unwrap();
    assert_eq!((page2.width, page2.height), (1024, 2048));

    // Page 1 has no text.
    assert!(run_page(&sample, 1).unwrap().text.trim().is_empty());

    // Out-of-range page exits with PAGE_NUMBER (4).
    assert_eq!(run_page(&fixture::sample(3), 4).err(), Some(Some(4)));

    // Truncated PDF fails cleanly without producing a page.
    assert!(run_page(b"%PDF-1.7\ntruncated", 1).is_err());

    // Spoofed 64 MiB length header followed by immediate EOF fails cleanly with FAILED (1).
    let mut spoofed = Vec::with_capacity(8);
    spoofed.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
    spoofed.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(send_raw_request(spoofed).err(), Some(Some(1)));
}
