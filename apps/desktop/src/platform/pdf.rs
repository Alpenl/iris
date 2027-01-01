//! A host-approved offline PDF component, never an in-process parser.
//! Only the host can supply a verified, isolated launcher. A missing launcher,
//! a revoked installation or an unsupported platform disables this operation.
use iris_app::document::{DocumentError, PageRequest, RenderedPage};

#[path = "pdf/channel.rs"]
pub(crate) mod channel;
#[path = "pdf/host.rs"]
pub(crate) mod host;
#[path = "pdf/process.rs"]
pub(crate) mod process;
#[path = "pdf/record.rs"]
pub(crate) mod record;
#[path = "pdf/session.rs"]
mod session;

pub(crate) use host::discover_installed;
pub(crate) use record::MAX_INPUT_BYTES;

use channel::WorkerEndpoint;
use iris_base::rt::{CancelToken, Deadline};
use process::WorkerProcess;
use std::{io, sync::Arc};

/// The installation service owns verification, updates and process isolation.
/// The endpoint is anonymous, single-use and initially empty. The implementation
/// must verify a live grant, launch within the deadline, and deny child processes,
/// network and user files. No executable name comes from a viewer or a document.
pub(crate) trait ApprovedPdfHost: Send + Sync {
    /// Tied to one immutable, verified installation. Revoke on removal or upgrade.
    fn revocation(&self) -> &CancelToken;
    fn launch(&self, channel: WorkerEndpoint, deadline: Deadline) -> io::Result<WorkerProcess>;
}

#[derive(Clone, Default)]
pub(crate) struct PdfEngine {
    backend: Option<Arc<session::Backend>>,
}

impl From<Arc<dyn ApprovedPdfHost>> for PdfEngine {
    fn from(host: Arc<dyn ApprovedPdfHost>) -> Self {
        Self {
            backend: Some(Arc::new(session::Backend::new(host))),
        }
    }
}

impl PdfEngine {
    pub(crate) fn available(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.active())
    }

    /// A new document owns this child only. The installer can revoke every
    /// open window in one operation. Closing one window never retires a peer.
    pub(crate) fn window_token(&self) -> Option<CancelToken> {
        self.backend.as_ref()?.window_token()
    }

    /// Authorization must never follow a replacement installation, even if
    /// the original launcher has not yet finished shutting down.
    pub(crate) fn current_in(&self, installed: &Self) -> bool {
        self.backend
            .as_ref()
            .zip(installed.backend.as_ref())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b) && a.active())
    }

    /// Worker-only. Call only after an explicit whole-input approval.
    /// The caller must finish and commit the result through the original view.
    pub(crate) fn render(&self, request: &PageRequest) -> Result<RenderedPage, DocumentError> {
        if !self.available() {
            return Err(DocumentError::Render);
        }
        request.check()?;
        if !(1..=MAX_INPUT_BYTES).contains(&request.size()) {
            return Err(DocumentError::Size);
        }
        self.backend
            .as_ref()
            .ok_or(DocumentError::Render)?
            .render(request)
    }
}

#[cfg(test)]
#[path = "../../../../tests/probes/pdf_component/fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
pub(crate) fn stage_test_worker(stage_dir: &std::path::Path) -> Option<host::InstalledPdfHost> {
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
    use std::{fs, path::PathBuf};

    let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let mut cur = exe.parent()?;
            for _ in 0..5 {
                let candidate = cur.join(host::WORKER_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
                cur = cur.parent()?;
            }
            None
        })
        .filter(|p| p.is_file())?;
    let fake_exe = stage_dir.join(if cfg!(windows) { "iris.exe" } else { "iris" });
    let staged_worker = stage_dir.join(host::WORKER_NAME);
    fs::write(&fake_exe, b"host").unwrap();
    fs::copy(&worker_bin, &staged_worker).unwrap();
    let digest = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
    fs::write(
        stage_dir.join(host::DIGEST_NAME),
        format!("{digest}  {}\n", host::WORKER_NAME),
    )
    .unwrap();
    Some(host::verify_sibling(&fake_exe).expect("verified sibling pdf worker"))
}

#[cfg(test)]
pub(crate) fn test_pdf_engine_if_available() -> Option<(tempfile::TempDir, PdfEngine, CancelToken)>
{
    let stage = tempfile::tempdir().unwrap();
    let root = stage.path().canonicalize().unwrap();
    let Some(installed) = stage_test_worker(&root) else {
        assert!(
            std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
            "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker binary was not found"
        );
        return None;
    };
    let revoke = installed.revocation().clone();
    let engine = PdfEngine::from(Arc::new(installed) as Arc<dyn ApprovedPdfHost>);
    Some((stage, engine, revoke))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_unverified_host_is_activated_by_default() {
        fn worker_safe<T: Clone + Send + Sync + 'static>() {}
        worker_safe::<PdfEngine>();
        let empty = PdfEngine::default();
        assert!(!empty.available());
        assert!(!empty.current_in(&empty));
        assert!(empty.window_token().is_none());
    }

    #[test]
    fn window_leases_are_independent_and_never_follow_a_replacement() {
        struct Deny(CancelToken);
        impl ApprovedPdfHost for Deny {
            fn revocation(&self) -> &CancelToken {
                &self.0
            }
            fn launch(&self, _: WorkerEndpoint, _: Deadline) -> io::Result<WorkerProcess> {
                panic!("review must not launch a component");
            }
        }
        let first: Arc<dyn ApprovedPdfHost> = Arc::new(Deny(CancelToken::new()));
        let next: Arc<dyn ApprovedPdfHost> = Arc::new(Deny(CancelToken::new()));
        let engine = PdfEngine::from(first.clone());
        let replacement = PdfEngine::from(next);
        let left = engine.window_token().unwrap();
        let right = engine.clone().window_token().unwrap();
        assert!(!left.same_token(&right));
        assert!(engine.current_in(&engine.clone()));
        assert!(!engine.current_in(&replacement));
        left.cancel();
        assert!(!right.is_cancelled() && engine.available());
        first.revocation().cancel();
        assert!(right.is_cancelled());
        assert!(engine.window_token().is_none());
        assert!(!engine.current_in(&engine));
        assert!(replacement.available());
    }

    #[test]
    fn live_isolated_worker_renders_80_page_fixture_rotation_text_and_rejects_faults() {
        use iris_app::{
            document::{DocumentView, PageTarget, PageText},
            resources::{ReadPurpose, ReadSource, ResourceId},
        };
        use std::time::{Duration, Instant};

        // Only the macOS part below replaces files in the stage.
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
        let Some((stage, engine, revoke)) = test_pdf_engine_if_available() else {
            return;
        };
        assert!(engine.available());

        let data = fixture::sample(80);
        assert!(data.len() > iris_app::resources::MAX_READ_BYTES);
        let size = data.len() as u64;
        let id = ResourceId {
            profile: 1,
            account: 2,
            source: 3,
            object: 4,
            revision: 5,
            representation: 6,
        };
        let src = ReadSource::from_bytes(id, data.into());
        let open_view = |src: &ReadSource, size: u64| {
            let grant = src
                .grant(
                    ReadPurpose::Open,
                    0..size,
                    Instant::now() + Duration::from_secs(60),
                )
                .unwrap();
            DocumentView::open(grant).unwrap()
        };
        let show = |engine: &PdfEngine, view: &mut DocumentView, number: u32| {
            let req = view.request(PageTarget::Number(number))?;
            let res = engine.render(&req);
            view.commit(req.finish(res))
        };

        let mut a = open_view(&src, size);
        let mut b = open_view(&src, size);
        for (view, number) in [(&mut a, 3u32), (&mut b, 80u32)] {
            if let Err(err) = show(&engine, view, number) {
                // On minimal Linux hosts lacking libpoppler-glib.so.8, fail-closed is expected.
                #[cfg(target_os = "linux")]
                if err == DocumentError::Render
                    && std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none()
                {
                    return;
                }
                panic!("render page {number} failed unexpectedly: {err:?}");
            }
            let page = view.page().unwrap();
            assert_eq!(
                (page.page, page.count, page.width, page.height),
                (number, 80, 2048, 1024)
            );
            assert_eq!(page.text, PageText::Extracted(format!("Page {number}")));
            // Top-left red in BGRA = [0, 0, 255, 255]; bottom-right blue = [255, 0, 0, 255].
            assert_eq!(&page.bgra[..4], &[0, 0, 255, 255]);
            assert_eq!(&page.bgra[page.bgra.len() - 4..], &[255, 0, 0, 255]);
        }
        assert_eq!(a.page().unwrap().page, 3);

        // Page 2 has /Rotate 90 -> portrait 1024x2048.
        show(&engine, &mut a, 2).unwrap();
        let rotated = a.page().unwrap();
        assert_eq!((rotated.width, rotated.height), (1024, 2048));
        // Page 1 has no text -> PageText::Unavailable.
        show(&engine, &mut a, 1).unwrap();
        assert_eq!(a.page().unwrap().text, PageText::Unavailable);
        assert_eq!(b.page().unwrap().page, 80);

        // Invalid page number and truncated PDF fail cleanly with zero published page.
        let small = fixture::sample(3);
        let small_src = ReadSource::from_bytes(id, small.clone().into());
        let mut bad_page = open_view(&small_src, small.len() as u64);
        assert_eq!(
            show(&engine, &mut bad_page, 4),
            Err(DocumentError::PageNumber)
        );
        assert!(bad_page.page().is_none());

        let trunc = b"%PDF-1.7\ntruncated".to_vec();
        let trunc_src = ReadSource::from_bytes(id, trunc.clone().into());
        let mut trunc_view = open_view(&trunc_src, trunc.len() as u64);
        assert!(show(&engine, &mut trunc_view, 1).is_err());
        assert!(trunc_view.page().is_none());

        // Revoking installation invalidates engine immediately; revoking source clears views.
        revoke.cancel();
        assert!(!engine.available());
        assert_eq!(show(&engine, &mut a, 3), Err(DocumentError::Render));
        src.revoke_all();
        assert!(a.page().is_none() && b.page().is_none());

        // On macOS, verify packaged `.app` bundle layout (`Contents/MacOS/iris-pdf-worker`
        // + `Contents/Resources/iris-pdf-worker.sha256` + `Contents/Info.plist`) renders
        // cleanly under `sandbox-exec` BUNDLE_POLICY.
        #[cfg(target_os = "macos")]
        {
            use std::fs;
            let bundle_dir = tempfile::tempdir().unwrap();
            let app = bundle_dir.path().canonicalize().unwrap().join("Iris.app");
            let contents = app.join("Contents");
            let macos = contents.join("MacOS");
            let resources = contents.join("Resources");
            fs::create_dir_all(&macos).unwrap();
            fs::create_dir_all(&resources).unwrap();
            fs::write(
                contents.join("Info.plist"),
                br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>iris</string>
<key>CFBundleIdentifier</key><string>io.github.alpenl.iris.test</string>
<key>CFBundleName</key><string>Iris</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.0.67</string>
<key>CFBundleVersion</key><string>0.0.67</string>
</dict></plist>
"#,
            )
            .unwrap();
            let bundle_exe = macos.join("iris");
            fs::write(&bundle_exe, b"host").unwrap();
            fs::copy(
                stage.path().join(host::WORKER_NAME),
                macos.join(host::WORKER_NAME),
            )
            .unwrap();
            fs::copy(
                stage.path().join(host::DIGEST_NAME),
                resources.join(host::DIGEST_NAME),
            )
            .unwrap();

            let bundle_host =
                host::verify_sibling(&bundle_exe).expect("verified .app bundle worker");
            let bundle_engine = PdfEngine::from(Arc::new(bundle_host) as Arc<dyn ApprovedPdfHost>);
            let mut bundle_view = open_view(&small_src, small.len() as u64);
            show(&bundle_engine, &mut bundle_view, 2)
                .expect("packaged macOS .app bundle worker must render");
            assert_eq!(bundle_view.page().unwrap().count, 3);
        }
    }
}
