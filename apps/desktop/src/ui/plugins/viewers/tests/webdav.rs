//! Runs inside the ignored viewer installation exercises, after the
//! detached signature, package digest and disabled-by-default state pass.
//! No synthetic runner, extra trust root or ambient source grant.
pub(super) mod leaf;

use super::*;
use crate::ui::{
    plugins::catalog::Lease,
    sources::viewer_probe::{Directory, Server},
};
use futures::executor::block_on;
use iris_plugin_host::runner::{CHUNK_LIMIT, ErrorCode, Ready};
use std::sync::mpsc::sync_channel;

const CONTENT: &[u8] = b"first\nsecond";
const RANGE: &str = "0-11";
type Receipt = std::result::Result<Ready, ErrorCode>;

/// The HTTP chunks split both the magic and the guest's record boundary.
/// A cacheable response must still be read again for a new page decision.
fn chunked(bytes: &[u8], total: usize, etag: &str) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"{etag}\"\r\nContent-Range: bytes 0-{}/{total}\r\nTransfer-Encoding: chunked\r\nCache-Control: private, max-age=60\r\n\r\n",
        bytes.len()-1
    ).into_bytes();
    for chunk in [&bytes[..2], &bytes[2..5], &bytes[5..8], &bytes[8..]] {
        wire.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        wire.extend_from_slice(chunk);
        wire.extend_from_slice(b"\r\n");
    }
    wire.extend_from_slice(b"0\r\n\r\n");
    wire
}

struct Exercise<'a> {
    center: &'a mut PluginCenter,
    key: Profile,
    server: Server,
}

impl Exercise<'_> {
    fn collect(&mut self, directory: &mut Directory, window: u64) -> Result<Candidates> {
        let (source, title, expires) = directory.select();
        let view = self.center.reserve_viewer(self.key).unwrap();
        let ext = input::extension(Path::new(&title));
        assert_eq!(ext.as_deref(), Some("future"));
        let selection = Origin::Authorized(source, title)
            .prepare(self.key.0, view)?
            .bind(
                Scope::normal(self.key.0, window, view, 0),
                expires,
                &CancelToken::new(),
            )?;
        assert!(selection.local().is_none());
        assert_eq!(selection.input.identity().account, 0);
        Candidates::collect(self.center, self.key, selection)
    }

    fn review(&mut self, directory: &mut Directory, window: u64) -> Candidates {
        let mut list = self.collect(directory, window).unwrap();
        assert_eq!(list.offers.len(), 1);
        assert_eq!(list.offers[0].viewer().unwrap().prefix_len(), 6);
        // Discovery and package review confer no authority to read bytes.
        assert!(list.start(self.center, self.key, None).is_err());
        check_package(
            list.current(self.center, self.key).unwrap(),
            list.selection.local(),
            list.selection.input.token(),
        )
        .unwrap();
        list.checked = true;
        self.server.quiet();
        list
    }

    fn request(
        &mut self,
        list: &Candidates,
        locator: Option<String>,
        range: &str,
        wire: &[u8],
        on_request: impl FnOnce() + Send,
    ) -> (Lease, Receipt) {
        self.server.exchange(range, wire, on_request, || {
            let (lease, pending) = list.start(self.center, self.key, locator).unwrap();
            (lease, block_on(pending.recv()))
        })
    }

    fn ready(&mut self, list: &Candidates, locator: Option<String>) -> (Lease, Ready) {
        let wire = chunked(CONTENT, CONTENT.len(), "v1");
        let (lease, receipt) = self.request(list, locator, RANGE, &wire, || {});
        (lease, receipt.unwrap())
    }

    fn finish(&mut self, list: &Candidates, lease: &Lease, ready: Ready) -> Result<ViewerResult> {
        self.center.finish_viewer(
            self.key,
            lease,
            &list.offers[0],
            &list.selection.input,
            ready,
        )
    }

    fn release(&mut self, lease: &Lease) {
        assert!(self.center.release_activation(&lease.id));
    }

    fn drain(&mut self) {
        assert!(
            self.center
                .inspect(|_, sessions| sessions.is_empty())
                .unwrap()
        );
        self.center.take_runner().shutdown().unwrap();
        self.server.quiet();
    }

    fn windows_and_page_turns(&mut self) {
        let mut left = self.server.browse(self.key.0, CONTENT.len() as u64);
        let mut right = self.server.browse(self.key.0, CONTENT.len() as u64);
        let a = self.review(&mut left, 41);
        let b = self.review(&mut right, 42);
        assert_ne!(
            a.selection.input.identity().source,
            b.selection.input.identity().source
        );
        assert!(a.selection.input.scope() != b.selection.input.scope());
        assert!(
            !a.selection
                .input
                .token()
                .same_token(b.selection.input.token())
        );

        // Two completed invocations remain outstanding at the same time.
        // A valid reply for one selection cannot be mounted in the other.
        let (one, first) = self.ready(&a, None);
        let (two, second) = self.ready(&b, None);
        assert_eq!(self.center.inspect(|_, sessions| sessions.len()), Some(2));
        assert!(self.finish(&b, &two, first).is_err());
        self.release(&one);
        assert!(b.current(self.center, self.key).is_some());
        drop(right);
        assert!(b.current(self.center, self.key).is_none());
        assert!(self.finish(&b, &two, second).is_err());
        assert!(b.start(self.center, self.key, None).is_err());
        self.release(&two);
        assert!(a.current(self.center, self.key).is_some());
        self.drain();

        // The original window can still display and navigate. Each action
        // requires one new exact GET, including when max-age permits reuse.
        let mut locator = Action::Open.locator(None).unwrap();
        for (position, value, action, next) in [
            ("line-1", "first", Action::NextPage, "line-2"),
            ("line-2", "second", Action::PreviousPage, "line-1"),
        ] {
            let (lease, ready) = self.ready(&a, locator);
            let page = self.finish(&a, &lease, ready).unwrap();
            let (_, selected, _) = a.current(self.center, self.key).unwrap();
            let text = presentation::page_text(selected.id(), selected.version(), &page).unwrap();
            assert_eq!(
                text,
                format!("example.viewer 0.0.1 · 位置 {position}\nTwo lines\n\n{value}")
            );
            locator = action.locator(Some(&page)).unwrap();
            assert_eq!(locator.as_deref(), Some(next));
            self.release(&lease);
        }
        left.assert_listed();
        self.drain();
    }

    fn bad_content(&mut self) {
        let mut short = self.server.browse(self.key.0, 5);
        assert_eq!(self.collect(&mut short, 43).err(), Some(EMPTY));
        short.assert_listed();
        self.server.quiet();

        // The real SDK example needs the whole item and accepts at most
        // 256 bytes. A larger item gets exactly one bounded initial range;
        // neither the unseen tail nor the neighboring PDF can be requested.
        let mut block = vec![b'x'; CHUNK_LIMIT];
        block[..6].copy_from_slice(b"first\n");
        for (body, total) in [
            (&b"FIRST\nsecond"[..], CONTENT.len()),
            (block.as_slice(), CHUNK_LIMIT + 1),
        ] {
            let mut source = self.server.browse(self.key.0, total as u64);
            let list = self.review(&mut source, 44);
            let spec = list.offers[0].viewer().unwrap();
            assert_eq!(
                spec.matches(list.selection.extension.as_deref(), body),
                total > CHUNK_LIMIT
            );
            let range = format!("0-{}", body.len() - 1);
            let wire = chunked(body, total, "v1");
            let (lease, receipt) = self.request(&list, None, &range, &wire, || {});
            // A format refusal is a completed operation, not a broken
            // transport or a revoked source. No display page may issue.
            assert!(self.finish(&list, &lease, receipt.unwrap()).is_err());
            assert!(list.current(self.center, self.key).is_some());
            self.release(&lease);
            source.assert_listed();
        }
        self.drain();
    }

    fn changed_version(&mut self) {
        let shifted = concat!(
            "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\n",
            "Content-Range: bytes 1-12/13\r\nContent-Length: 12\r\n\r\nfirst\nsecond"
        );
        for wire in [
            chunked(CONTENT, CONTENT.len(), "v2"),
            b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: 12\r\n\r\nfirst\nsecond".to_vec(),
            shifted.as_bytes().to_vec(),
        ] {
            let mut source = self.server.browse(self.key.0, CONTENT.len() as u64);
            let list = self.review(&mut source, 45);
            let (lease, ready) = self.ready(&list, None);
            let page = self.finish(&list, &lease, ready).unwrap();
            let next = Action::NextPage.locator(Some(&page)).unwrap();
            assert_eq!(next.as_deref(), Some("line-2"));
            self.release(&lease);

            let (lease, receipt) = self.request(&list, next, RANGE, &wire, || {});
            assert!(matches!(
                receipt,
                Err(ErrorCode::Cancelled | ErrorCode::StaleHandle | ErrorCode::IoError)
            ));
            assert!(!list.selection.input.current());
            assert!(list.current(self.center, self.key).is_none());
            assert!(list.start(self.center, self.key, None).is_err());
            self.release(&lease);
            source.assert_listed();
            self.drain();
        }
    }

    fn cancellation(&mut self) {
        let mut source = self.server.browse(self.key.0, CONTENT.len() as u64);
        let list = self.review(&mut source, 46);
        // A page cancellation interrupts its blocked read only. The server
        // has received the GET but does not send a single response byte.
        let (send, token) = sync_channel::<CancelToken>(1);
        let (lease, receipt) = self.server.exchange(
            RANGE,
            &[],
            move || {
                token.recv_timeout(Duration::from_secs(5)).unwrap().cancel();
            },
            || {
                let (lease, pending) = list.start(self.center, self.key, None).unwrap();
                send.send(pending.cancel_token()).unwrap();
                (lease, block_on(pending.recv()))
            },
        );
        assert!(matches!(receipt, Err(ErrorCode::Cancelled)));
        self.release(&lease);
        assert!(list.current(self.center, self.key).is_some());
        let (lease, ready) = self.ready(&list, None);
        assert!(self.finish(&list, &lease, ready).is_ok());
        self.release(&lease);

        // Disconnecting the browser cancels the entire selection and
        // precludes another invocation, even if the package remains valid.
        let (lease, receipt) = self.request(&list, None, RANGE, &[], move || drop(source));
        assert!(matches!(receipt, Err(ErrorCode::Cancelled)));
        assert!(list.current(self.center, self.key).is_none());
        assert!(list.start(self.center, self.key, None).is_err());
        self.release(&lease);
        self.drain();
    }
}

pub(super) fn exercise(center: &mut PluginCenter, key: Profile) {
    let mut test = Exercise {
        center,
        key,
        server: Server::loopback(),
    };
    test.windows_and_page_turns();
    test.bad_content();
    test.changed_version();
    test.cancellation();
}

#[test]
fn authenticated_webdav_pdf_viewer_plugin_dual_window_pages_3_and_80_and_lifecycle() {
    use super::super::execution::tests::{EphemeralVault, install_cards_viewer};
    use crate::{
        platform::pdf::{ApprovedPdfHost, PdfEngine, fixture as pdf_fixture, host},
        ui::{
            plugins::catalog::Change,
            sources::{
                TestWebDavReview,
                auth_loopback::{AuthWebDavServer, ServerAuthMode},
            },
        },
    };
    use iris_app::{
        document::{DocumentError, DocumentView, PageTarget, PageText},
        resources::ReadPurpose,
    };
    use iris_base::fs_util::new_file::content_sha256;
    use iris_plugin_host::{
        Capability,
        webdav::{Error as WebDavError, WebDavAuth},
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf80 = pdf_fixture::sample(80);
    let cards = b"CARDS1\nQuantum\nRelativity\n";
    let opaque_cards = b"CARDS1\nExtensionless Card\n";

    let server = AuthWebDavServer::start(
        ServerAuthMode::DigestSha256,
        &[("alice", "alice-pw-80"), ("bob", "bob-pw-80")],
        &[
            ("manual80.pdf", &pdf80, "\"p80\""),
            ("deck.cards", cards, "\"c80\""),
            ("opaque-deck", opaque_cards, "\"o80\""),
        ],
    );

    // 1. Anonymous rejected with 401 -> AuthRequired.
    let anon = TestWebDavReview::new(&server.dav_url())
        .unwrap()
        .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
        .unwrap();
    assert_eq!(
        anon.request(anon.folder().clone()).unwrap().run().err(),
        Some(WebDavError::AuthRequired)
    );
    drop(anon);

    // 2. Authenticated Digest session lists .pdf, .cards, and extensionless with zero suffix filtering.
    let vault = Arc::new(EphemeralVault::default());
    let mut session = TestWebDavReview::with_auth(
        &server.dav_url(),
        WebDavAuth::digest("alice", "alice-pw-80").unwrap(),
    )
    .unwrap()
    .approve_with_vault(KEY.0, vault.clone())
    .unwrap();
    let listing = session
        .request(session.folder().clone())
        .unwrap()
        .run()
        .unwrap();
    session.receive(listing).unwrap();
    assert_eq!(session.rows().len(), 3);

    // 3. Install verified third-party Wasm PDF viewer ("vendor.pdf-reader") + `.cards` viewer.
    let trust = LocalTrust::default();
    let pdf_store = install_pdf_viewer(
        &root,
        &trust,
        "0.0.1",
        PDF_VIEWER_V1,
        PDF_VIEWER_V1_SHA,
        &PDF_VIEWER_V1_SIG,
    )
    .unwrap();
    let _cards_store = install_cards_viewer(&root, &trust);
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &root);

    // Optional live iris-pdf-worker verification (required when IRIS_REQUIRE_PDF_WORKER=1).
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
        });
    let engine = worker_bin.filter(|p| p.is_file()).map(|worker| {
        let stage = root.join("pdf-stage-auth");
        fs::create_dir(&stage).unwrap();
        let fake_exe = stage.join(if cfg!(windows) { "iris.exe" } else { "iris" });
        let staged_worker = stage.join(host::WORKER_NAME);
        fs::write(&fake_exe, b"host").unwrap();
        fs::copy(&worker, &staged_worker).unwrap();
        let digest = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
        fs::write(
            stage.join(host::DIGEST_NAME),
            format!("{digest}  {}\n", host::WORKER_NAME),
        )
        .unwrap();
        let installed = host::verify_sibling(&fake_exe).unwrap();
        PdfEngine::from(Arc::new(installed) as Arc<dyn ApprovedPdfHost>)
    });
    if engine.is_none() {
        assert!(
            std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
            "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker binary missing"
        );
    }

    // 4. Dual-window reading of the same authenticated WebDAV PDF (pages 3 & 80) through
    //    the verified installed Wasm PDF viewer plugin (with both PDF & `.cards` viewers
    //    co-installed), plus opening `.cards` and extensionless `opaque-deck`.
    let open_auth_pdf = |center: &mut PluginCenter, origin: Origin, window: u64| {
        let view = center.reserve_viewer(KEY).ok_or(CHANGED)?;
        let expires = Instant::now() + Duration::from_secs(60);
        let selection = origin.prepare(KEY.0, view)?.bind(
            Scope::normal(KEY.0, window, view, 0),
            expires,
            &CancelToken::new(),
        )?;
        let mut list = Candidates::collect(center, KEY, selection)?;
        let idx = list
            .offers
            .iter()
            .position(|offer| {
                offer
                    .viewer()
                    .is_some_and(|spec| spec.matches(None, b"%PDF-"))
            })
            .ok_or(EMPTY)?;
        list.row = idx;
        check_package(
            list.current(center, KEY).ok_or(CHANGED)?,
            None,
            list.selection.input.token(),
        )?;
        list.checked = true;
        let (lease, pending) = list.start(center, KEY, None)?;
        let ready = futures::executor::block_on(pending.recv()).map_err(|_| CHANGED)?;
        let displayed = match center.finish_viewer(
            KEY,
            &lease,
            &list.offers[list.row],
            &list.selection.input,
            ready,
        ) {
            Ok(page) => page,
            Err(err) => {
                center.release_activation(&lease.id);
                return Err(err);
            }
        };
        assert!(matches!(displayed, ViewerResult::Display { .. }));
        let plugin_lease = center.take_pdf_lease(KEY, &lease, &list.offers[list.row])?;
        let size = list.selection.input.size();
        let deadline = list.selection.input.expires().min(plugin_lease.expires);
        let source = list.selection.take_authorized_source().ok_or(CHANGED)?;
        Ok::<_, &'static str>((plugin_lease, source, size, deadline))
    };

    // Open `.cards` and extensionless `opaque-deck` via the co-installed `.cards` viewer.
    for (row, expected) in [(1usize, "Quantum"), (2usize, "Extensionless Card")] {
        let file = session.open(row).unwrap();
        let view = center.reserve_viewer(KEY).unwrap();
        let selection = Origin::Authorized(file.source, file.title)
            .prepare(KEY.0, view)
            .unwrap()
            .bind(
                Scope::normal(KEY.0, 290 + row as u64, view, 0),
                file.expires,
                &CancelToken::new(),
            )
            .unwrap();
        let mut list = Candidates::collect(&center, KEY, selection).unwrap();
        let idx = list
            .offers
            .iter()
            .position(|offer| offer.owner().id() == "vendor.cards-deck")
            .unwrap();
        list.row = idx;
        check_package(
            list.current(&center, KEY).unwrap(),
            None,
            list.selection.input.token(),
        )
        .unwrap();
        list.checked = true;
        let (lease, pending) = list.start(&mut center, KEY, None).unwrap();
        let ready = futures::executor::block_on(pending.recv()).unwrap();
        let page = center
            .finish_viewer(
                KEY,
                &lease,
                &list.offers[list.row],
                &list.selection.input,
                ready,
            )
            .unwrap();
        let text = presentation::page_text("vendor.cards-deck", "0.0.1", &page).unwrap();
        assert!(text.contains(expected), "got: {text}");
        assert!(!text.contains("alice-pw-80"));
        assert!(center.release_activation(&lease.id));
    }

    let pdf_a = session.open(0).unwrap();
    let pdf_b = session.open(0).unwrap();
    assert_eq!(pdf_a.source.identity().account, session.account());
    assert_eq!(pdf_b.source.identity().account, session.account());
    let (lease_a, src_a, size_a, exp_a) = open_auth_pdf(
        &mut center,
        Origin::Authorized(pdf_a.source, pdf_a.title),
        301,
    )
    .unwrap();
    let (lease_b, src_b, size_b, exp_b) = open_auth_pdf(
        &mut center,
        Origin::Authorized(pdf_b.source, pdf_b.title),
        302,
    )
    .unwrap();
    assert!(center.viewer_lease_current(&lease_a));
    assert!(center.viewer_lease_current(&lease_b));
    let mut win1 =
        DocumentView::open(src_a.grant(ReadPurpose::Open, 0..size_a, exp_a).unwrap()).unwrap();
    let mut win2 =
        DocumentView::open(src_b.grant(ReadPurpose::Open, 0..size_b, exp_b).unwrap()).unwrap();

    if let Some(engine) = &engine {
        let render_page = |view: &mut DocumentView, page: u32| {
            let req = view.request(PageTarget::Number(page))?;
            let res = engine.render(&req);
            view.commit(req.finish(res))
        };
        if let Err(err) = render_page(&mut win1, 3) {
            if !(err == DocumentError::Render && host::allow_missing_system_pdf_backend_in_tests())
            {
                panic!("authenticated WebDAV PDF page 3 failed: {err:?}");
            }
        } else {
            render_page(&mut win2, 80).unwrap();
            assert_eq!(win1.page().unwrap().page, 3);
            assert_eq!(
                win1.page().unwrap().text,
                PageText::Extracted("Page 3".into())
            );
            assert_eq!(win2.page().unwrap().page, 80);
            assert_eq!(
                win2.page().unwrap().text,
                PageText::Extracted("Page 80".into())
            );
        }
    }

    // 5. Disconnect authenticated WebDAV session -> BOTH windows immediately close/revoke,
    //    with zero further requests hitting the server.
    session.revoke();
    let reqs_after_disconnect = server.request_count();
    assert!(win1.page().is_none() && win2.page().is_none());
    assert_eq!(
        win1.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
    assert_eq!(
        win2.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
    assert_eq!(server.request_count(), reqs_after_disconnect);
    assert!(center.release_viewer_lease(&lease_a));
    assert!(center.release_viewer_lease(&lease_b));

    // 6. Account switch to `bob` + plugin disable / permission revoke / uninstall immediately
    //    terminates authenticated WebDAV PDF leases.
    let mut bob = TestWebDavReview::with_auth(
        &server.dav_url(),
        WebDavAuth::digest("bob", "bob-pw-80").unwrap(),
    )
    .unwrap()
    .approve_with_vault(KEY.0, vault)
    .unwrap();
    let bob_listing = bob.request(bob.folder().clone()).unwrap().run().unwrap();
    bob.receive(bob_listing).unwrap();
    let bob_pdf = bob.open(0).unwrap();
    let (bob_lease, bob_src, _, _) = open_auth_pdf(
        &mut center,
        Origin::Authorized(bob_pdf.source, bob_pdf.title),
        303,
    )
    .unwrap();
    assert!(center.viewer_lease_current(&bob_lease));
    let snap = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&bob_lease.owner),
    );
    assert!(center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::ReadSelectedResource)
    ));
    assert!(!center.viewer_lease_current(&bob_lease));
    bob_src.revoke_all();
    center.release_viewer_lease(&bob_lease);

    let selected = pdf_store.selected("vendor.pdf-reader").unwrap().unwrap();
    pdf_store.uninstall(&selected).unwrap();
    scan(&mut center, &root);
    let blocked_pdf = bob.open(0).unwrap();
    assert_eq!(
        open_auth_pdf(
            &mut center,
            Origin::Authorized(blocked_pdf.source, blocked_pdf.title),
            304,
        )
        .err(),
        Some(EMPTY)
    );
    center.take_runner().shutdown().unwrap();
}
