//! Standalone dev probe, never linked into the host. Build worker.rs in a
//! fresh private OUT_DIR, then embed that exact artifact into this test.
#![cfg(target_os = "macos")]
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const WORKER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/plugin-worker"));
const MARK: &[u8] = include_bytes!("../plugin_ui/command.js");
const OFFLINE: &[u8] = include_bytes!("offline.js");
const SLOW: &[u8] = include_bytes!("slow.js");
const ACTION: &[u8] = br#"["bookmark.add"]"#;
// Same M0-6e development policy. Never retry without it.
const POLICY: &str = r#"(version 1)(deny default)(import "dyld-support.sb")
    (allow sysctl-read)
    (allow process-exec file-read* file-map-executable (literal (param "WORKER")))"#;

struct Fixture(PathBuf);
impl Fixture {
    fn create() -> Self {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let root = Path::new(env!("OUT_DIR"))
            .canonicalize()
            .unwrap()
            .join(format!(
                "script-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(root.join("probe"))
            .unwrap();
        file.write_all(WORKER).unwrap();
        fs::write(root.join("neighbor"), b"synthetic").unwrap();
        Self(root)
    }

    fn activate(&self, source: &[u8]) -> Running {
        let worker = self.0.join("probe");
        let (mut channel, child) = UnixStream::pair().unwrap();
        channel
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        channel
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let process = Command::new("/usr/bin/sandbox-exec")
            .env_clear()
            .env("HOME", &self.0)
            .env("TMPDIR", &self.0)
            .current_dir(&self.0)
            .arg("-D")
            .arg(format!("WORKER={}", worker.display()))
            .arg("-p")
            .arg(POLICY)
            .arg(worker)
            .stdin(Stdio::from(OwnedFd::from(child.try_clone().unwrap())))
            .stdout(Stdio::from(OwnedFd::from(child)))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let process = Guard(process);
        let mut probe = [0; 3];
        channel.read_exact(&mut probe).unwrap();
        assert_eq!(&probe, b"DDD");
        channel.write_all(source).unwrap();
        channel.shutdown(Shutdown::Write).unwrap();
        Running { process, channel }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(fs::read(self.0.join("neighbor")).unwrap(), b"synthetic");
        assert!(!self.0.join("denied").exists());
        fs::remove_file(self.0.join("probe")).unwrap();
        fs::remove_file(self.0.join("neighbor")).unwrap();
        fs::remove_dir(&self.0).unwrap();
    }
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

struct Running {
    process: Guard,
    channel: UnixStream,
}
impl Running {
    fn entered(&mut self) {
        let mut accepted = [0; 1];
        self.channel.read_exact(&mut accepted).unwrap();
        assert_eq!(&accepted, b"R");
    }

    fn finish(mut self, expected: i32) -> Vec<u8> {
        let mut out = Vec::new();
        (&mut self.channel).take(257).read_to_end(&mut out).unwrap();
        assert!(out.len() <= 256);
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(status) = self.process.0.try_wait().unwrap() {
                assert_eq!(status.code(), Some(expected));
                return out;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn cancel(mut self) {
        assert!(self.process.0.try_wait().unwrap().is_none());
        self.process.0.kill().unwrap();
        assert!(!self.process.0.wait().unwrap().success());
        let mut byte = [0; 1];
        assert_eq!(self.channel.read(&mut byte).unwrap(), 0);
    }
}

#[test]
fn local_single_file_and_computed_command_have_the_same_effect() {
    let fixture = Fixture::create();
    for js in [MARK, OFFLINE] {
        let mut call = fixture.activate(js);
        call.entered();
        assert_eq!(call.finish(0), ACTION);
    }
}

#[test]
fn unrecognized_or_oversized_scripts_and_excess_effects_are_rejected() {
    let fixture = Fixture::create();
    for bytes in [b"not a registered command".as_slice(), &[b' '; 4097]] {
        assert!(fixture.activate(bytes).finish(4).is_empty());
    }
    let mut invalid = fixture.activate(include_bytes!("blocked.js"));
    invalid.entered();
    assert!(invalid.finish(5).is_empty());
}

#[test]
fn infinite_script_meets_the_external_deadline_without_a_partial_effect() {
    let fixture = Fixture::create();
    let mut call = fixture.activate(SLOW);
    call.entered();
    call.channel
        .set_read_timeout(Some(Duration::from_millis(120)))
        .unwrap();
    let error = call.channel.read(&mut [0]).unwrap_err();
    assert!(matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ));
    call.cancel();
}

#[test]
fn cancelling_a_stuck_worker_does_not_interrupt_an_independent_instance() {
    let fixture = Fixture::create();
    let mut stuck = fixture.activate(SLOW);
    stuck.entered();
    let mut healthy = fixture.activate(OFFLINE);
    healthy.entered();
    assert_eq!(healthy.finish(0), ACTION);
    stuck.cancel();
}
