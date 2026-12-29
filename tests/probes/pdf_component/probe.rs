//! Standalone macOS integration test for the platform adapter. PROGRAM is
//! compiled from worker.rs and embedded by the test build, never discovered
//! by searching PATH or by looking next to a document.
mod fixture;
#[path = "../../../apps/desktop/src/platform/pdf.rs"]
mod pdf;

use iris_app::{
    document::{DocumentError, DocumentView, PageTarget, PageText},
    resources::{ReadError, ReadPurpose, ReadSource, ResourceId},
};
use iris_base::rt::{CancelToken, Deadline};
use pdf::{ApprovedPdfHost, PdfEngine};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::fd::OwnedFd,
    os::unix::{fs::OpenOptionsExt, net::UnixStream},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

const PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/worker"));
// M0-6e's laboratory launcher, plus read access to the generated worker's
// own bundle manifest. Neither the user directory nor any document is visible.
const POLICY: &str = r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow process-exec file-read* file-map-executable (literal (param "WORKER")))
(allow file-read* (subpath (param "BUNDLE")))"#;

struct Sandbox {
    root: TempDir,
    fault: &'static str,
    revoke: CancelToken,
    child: AtomicU32,
}

impl Sandbox {
    fn fixture(fault: &'static str) -> (Arc<Self>, PdfEngine) {
        let root = tempdir().unwrap();
        let contents = root.path().join("Worker.app/Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::write(contents.join("Info.plist"), include_bytes!("Info.plist")).unwrap();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(contents.join("MacOS/Worker"))
            .unwrap();
        file.write_all(PROGRAM).unwrap();
        drop(file);
        fs::write(root.path().join("neighbor"), b"test marker").unwrap();
        let host = Arc::new(Self {
            root,
            fault,
            revoke: CancelToken::new(),
            child: AtomicU32::new(0),
        });
        let approved: Arc<dyn ApprovedPdfHost> = host.clone();
        (host, PdfEngine::from(approved))
    }

    fn assert_reaped(&self) {
        let child = self.child.swap(0, Ordering::AcqRel);
        assert_ne!(child, 0);
        unsafe extern "C" {
            fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        }
        let mut status = 0;
        // SAFETY: only this test's child PID is queried, nonblocking.
        let result = unsafe { waitpid(child as i32, &mut status, 1) };
        let error = io::Error::last_os_error();
        assert_eq!((result, error.raw_os_error()), (-1, Some(10))); // Darwin ECHILD
        assert_eq!(
            fs::read(self.root.path().join("neighbor")).unwrap(),
            b"test marker"
        );
        assert!(!self.root.path().join("denied").exists());
    }
}

impl ApprovedPdfHost for Sandbox {
    fn revocation(&self) -> &CancelToken {
        &self.revoke
    }

    fn launch(&self, channel: UnixStream, deadline: Deadline) -> io::Result<Child> {
        if self.revoke.is_cancelled() || deadline.is_expired() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let root = self.root.path().canonicalize()?;
        let bundle = root.join("Worker.app");
        let worker = bundle.join("Contents/MacOS/Worker");
        let mut launch = Command::new("/usr/bin/sandbox-exec");
        launch
            .env_clear()
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .current_dir(&root)
            .arg("-D")
            .arg(format!("WORKER={}", worker.display()))
            .arg("-D")
            .arg(format!("BUNDLE={}", bundle.display()))
            .arg("-p")
            .arg(POLICY)
            .arg(worker);
        if !self.fault.is_empty() {
            launch.arg(self.fault);
        }
        let child = launch
            .stdin(Stdio::from(OwnedFd::from(channel.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(channel)))
            .stderr(Stdio::null())
            .spawn()?;
        self.child.store(child.id(), Ordering::Release);
        Ok(child)
    }
}

fn source(bytes: Vec<u8>) -> (ReadSource, DocumentView) {
    let id = ResourceId {
        profile: 1,
        account: 2,
        source: 3,
        object: 4,
        revision: 5,
        representation: 6,
    };
    let size = bytes.len() as u64;
    let source = ReadSource::from_bytes(id, bytes.into());
    let view = open(&source, size);
    (source, view)
}

fn open(source: &ReadSource, size: u64) -> DocumentView {
    let grant = source
        .grant(
            ReadPurpose::Open,
            0..size,
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
    DocumentView::open(grant).unwrap()
}

fn show(engine: &PdfEngine, view: &mut DocumentView, number: u32) -> Result<(), DocumentError> {
    let request = view.request(PageTarget::Number(number))?;
    let result = engine.render(&request);
    view.commit(request.finish(result))
}

#[test]
fn two_views_render_their_own_text_pixels_and_rotation() {
    let data = fixture::sample(80);
    assert!(data.len() > iris_app::resources::MAX_READ_BYTES);
    let size = data.len() as u64;
    let (source, mut a) = source(data);
    let mut b = open(&source, size);
    let (host, engine) = Sandbox::fixture("");
    assert!(engine.available());
    for (view, number) in [(&mut a, 3), (&mut b, 80)] {
        show(&engine, view, number).unwrap();
        host.assert_reaped();
        let page = view.page().unwrap();
        assert_eq!(
            (page.page, page.count, page.width, page.height),
            (number, 80, 2048, 1024)
        );
        assert_eq!(page.text, PageText::Extracted(format!("Page {number}")));
        assert_eq!(&page.bgra[..4], &[0, 0, 255, 255]); // top left red
        assert_eq!(&page.bgra[page.bgra.len() - 4..], &[255, 0, 0, 255]); // bottom right blue
    }
    assert_eq!(a.page().unwrap().page, 3);
    show(&engine, &mut a, 2).unwrap();
    host.assert_reaped();
    let rotated = a.page().unwrap();
    assert_eq!((rotated.width, rotated.height), (1024, 2048));
    assert_eq!(&rotated.bgra[4092..4096], &[0, 0, 255, 255]);
    show(&engine, &mut a, 1).unwrap();
    host.assert_reaped();
    assert_eq!(a.page().unwrap().text, PageText::Unavailable);
    assert_eq!(b.page().unwrap().page, 80);
    host.revoke.cancel();
    assert!(!engine.available());
    assert_eq!(show(&engine, &mut a, 3), Err(DocumentError::Render));
    assert_eq!(host.child.load(Ordering::Acquire), 0);
    assert_eq!(a.page().unwrap().page, 1);
    source.revoke_all();
    assert!(a.page().is_none() && b.page().is_none());
}

#[test]
fn wrong_handshake_truncated_output_extra_data_and_invalid_pages_do_not_publish() {
    for (fault, number, expected) in [
        ("wrong-handshake", 1, DocumentError::InvalidResult),
        ("partial", 1, DocumentError::Render),
        ("extra", 1, DocumentError::InvalidResult),
        ("", 4, DocumentError::PageNumber),
    ] {
        let (_, mut view) = source(fixture::sample(3));
        let (host, engine) = Sandbox::fixture(fault);
        assert_eq!(show(&engine, &mut view, number), Err(expected));
        host.assert_reaped();
        assert!(view.page().is_none());
    }
    let (_, mut view) = source(b"%PDF-1.7\ntruncated".to_vec());
    let (host, engine) = Sandbox::fixture("");
    assert!(show(&engine, &mut view, 1).is_err());
    host.assert_reaped();
    assert!(view.page().is_none());
}

#[test]
fn withdrawing_either_permission_stops_a_blocked_child() {
    for (revoke_input, expected) in [
        (true, DocumentError::Read(ReadError::Revoked)),
        (false, DocumentError::Render),
    ] {
        let (source, mut view) = source(fixture::sample(1));
        let (host, engine) = Sandbox::fixture("stall");
        let started = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while host.child.load(Ordering::Acquire) == 0
                    && started.elapsed() < Duration::from_secs(2)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(200));
                if revoke_input {
                    source.revoke_all();
                } else {
                    host.revoke.cancel();
                }
            });
            assert_eq!(show(&engine, &mut view, 1), Err(expected));
        });
        host.assert_reaped();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(view.page().is_none());
    }
}

#[test]
fn deadline_reaps_a_stalled_process() {
    let (_, mut view) = source(fixture::sample(1));
    let (host, engine) = Sandbox::fixture("stall");
    let started = Instant::now();
    assert_eq!(show(&engine, &mut view, 1), Err(DocumentError::Render));
    host.assert_reaped();
    assert!((Duration::from_secs(11)..Duration::from_secs(15)).contains(&started.elapsed()));
    assert!(view.page().is_none());
}
