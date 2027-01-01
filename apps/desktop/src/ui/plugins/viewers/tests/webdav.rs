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

fn chunked(bytes: &[u8], total: usize, etag: &str) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"{etag}\"\r\nContent-Range: bytes 0-{}/{total}\r\nTransfer-Encoding: chunked\r\nCache-Control: private, max-age=60\r\n\r\n",
        bytes.len() - 1
    )
    .into_bytes();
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
        assert_eq!(
            input::extension(Path::new(&title)).as_deref(),
            Some("future")
        );
        let selection = Origin::Authorized(source, title)
            .prepare(self.key.0, view)?
            .bind(
                Scope::normal(self.key.0, window, view, 0),
                expires,
                &CancelToken::new(),
            )?;
        assert!(selection.local().is_none() && selection.input.identity().account == 0);
        Candidates::collect(self.center, self.key, selection)
    }

    fn review(&mut self, directory: &mut Directory, window: u64) -> Candidates {
        let mut list = self.collect(directory, window).unwrap();
        assert_eq!(list.offers.len(), 1);
        assert_eq!(list.offers[0].viewer().unwrap().prefix_len(), 6);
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
        assert!(self.center.inspect(|_, s| s.is_empty()).unwrap());
        self.center.take_runner().shutdown().unwrap();
        self.server.quiet();
    }

    fn windows_and_page_turns(&mut self) {
        let mut left = self.server.browse(self.key.0, CONTENT.len() as u64);
        let mut right = self.server.browse(self.key.0, CONTENT.len() as u64);
        let (a, b) = (self.review(&mut left, 41), self.review(&mut right, 42));
        assert_ne!(
            a.selection.input.identity().source,
            b.selection.input.identity().source
        );
        assert!(
            a.selection.input.scope() != b.selection.input.scope()
                && !a
                    .selection
                    .input
                    .token()
                    .same_token(b.selection.input.token())
        );

        let (one, first) = self.ready(&a, None);
        let (two, second) = self.ready(&b, None);
        assert_eq!(self.center.inspect(|_, s| s.len()), Some(2));
        assert!(self.finish(&b, &two, first).is_err());
        self.release(&one);
        assert!(b.current(self.center, self.key).is_some());
        drop(right);
        assert!(
            b.current(self.center, self.key).is_none()
                && self.finish(&b, &two, second).is_err()
                && b.start(self.center, self.key, None).is_err()
        );
        self.release(&two);
        assert!(a.current(self.center, self.key).is_some());
        self.drain();

        let mut locator = Action::Open.locator(None).unwrap();
        for (pos, val, action, next) in [
            ("line-1", "first", Action::NextPage, "line-2"),
            ("line-2", "second", Action::PreviousPage, "line-1"),
        ] {
            let (lease, ready) = self.ready(&a, locator);
            let page = self.finish(&a, &lease, ready).unwrap();
            let (_, sel, _) = a.current(self.center, self.key).unwrap();
            assert_eq!(
                presentation::page_text(sel.id(), sel.version(), &page).unwrap(),
                format!("example.viewer 0.0.1 · 位置 {pos}\nTwo lines\n\n{val}")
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

        let mut block = vec![b'x'; CHUNK_LIMIT];
        block[..6].copy_from_slice(b"first\n");
        for (body, total) in [
            (&b"FIRST\nsecond"[..], CONTENT.len()),
            (&block, CHUNK_LIMIT + 1),
        ] {
            let mut source = self.server.browse(self.key.0, total as u64);
            let list = self.review(&mut source, 44);
            assert_eq!(
                list.offers[0]
                    .viewer()
                    .unwrap()
                    .matches(list.selection.extension.as_deref(), body),
                total > CHUNK_LIMIT
            );
            let (range, wire) = (format!("0-{}", body.len() - 1), chunked(body, total, "v1"));
            let (lease, receipt) = self.request(&list, None, &range, &wire, || {});
            assert!(
                self.finish(&list, &lease, receipt.unwrap()).is_err()
                    && list.current(self.center, self.key).is_some()
            );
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
            assert!(
                !list.selection.input.current()
                    && list.current(self.center, self.key).is_none()
                    && list.start(self.center, self.key, None).is_err()
            );
            self.release(&lease);
            source.assert_listed();
            self.drain();
        }
    }

    fn cancellation(&mut self) {
        let mut source = self.server.browse(self.key.0, CONTENT.len() as u64);
        let list = self.review(&mut source, 46);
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

        let (lease, receipt) = self.request(&list, None, RANGE, &[], move || drop(source));
        assert!(
            matches!(receipt, Err(ErrorCode::Cancelled))
                && list.current(self.center, self.key).is_none()
                && list.start(self.center, self.key, None).is_err()
        );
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
    use super::super::execution::tests::{install_cards_viewer, run_viewer_display};
    use crate::{
        platform::pdf::{fixture as pdf_fixture, host},
        ui::{
            plugins::catalog::Change,
            sources::{
                TestMemoryVault, assert_auth_required,
                auth_loopback::{AuthWebDavServer, ServerAuthMode},
                listed_session,
            },
        },
    };
    use iris_app::{
        document::{DocumentError, DocumentView, PageTarget, PageText},
        resources::ReadPurpose,
    };
    use iris_plugin_host::{Capability, webdav::WebDavAuth};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf80 = pdf_fixture::sample(80);
    let server = AuthWebDavServer::start(
        ServerAuthMode::DigestSha256,
        &[("alice", "alice-pw-80"), ("bob", "bob-pw-80")],
        &[
            ("manual80.pdf", &pdf80, "\"p80\""),
            ("deck.cards", b"CARDS1\nQuantum\nRelativity\n", "\"c80\""),
            ("opaque-deck", b"CARDS1\nExtensionless Card\n", "\"o80\""),
        ],
    );
    assert_auth_required(&server.dav_url(), None, KEY.0);

    let vault = Arc::new(TestMemoryVault::default());
    let mut session = listed_session(
        &server.dav_url(),
        WebDavAuth::digest("alice", "alice-pw-80").unwrap(),
        KEY.0,
        vault.clone(),
    );
    assert_eq!(session.rows().len(), 3);

    let trust = LocalTrust::default();
    let pdf_store = install_pdf_v1(&root, &trust).unwrap();
    let _cards_store = install_cards_viewer(&root, &trust);
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);

    let pdf_stage = crate::platform::pdf::test_pdf_engine_if_available();
    let engine = pdf_stage.as_ref().map(|(_, e, _)| e.clone());

    for (row, expected) in [(1usize, "Quantum"), (2usize, "Extensionless Card")] {
        let file = session.open(row).unwrap();
        let (_list, lease, page) = run_viewer_display(
            &mut center,
            KEY,
            Origin::Authorized(file.source, file.title),
            290 + row as u64,
            file.expires,
            |offers| {
                offers
                    .iter()
                    .position(|o| o.owner().id() == "vendor.cards-deck")
            },
        )
        .unwrap();
        let text = presentation::page_text("vendor.cards-deck", "0.0.1", &page).unwrap();
        assert!(text.contains(expected) && !text.contains("alice-pw-80"));
        assert!(center.release_activation(&lease.id));
    }

    let open_row_pdf = |c: &mut PluginCenter, s: &mut crate::ui::sources::TestWebDavSession, w| {
        let f = s.open(0).unwrap();
        assert_eq!(f.source.identity().account, s.account());
        open_pdf_via_viewer(c, Origin::Authorized(f.source, f.title), w)
    };
    let (lease_a, src_a, size_a, exp_a) = open_row_pdf(&mut center, &mut session, 301).unwrap();
    let (lease_b, src_b, size_b, exp_b) = open_row_pdf(&mut center, &mut session, 302).unwrap();
    assert!(center.viewer_lease_current(&lease_a) && center.viewer_lease_current(&lease_b));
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
            for (w, n) in [(&win1, 3), (&win2, 80)] {
                let p = w.page().unwrap();
                assert_eq!(
                    (p.page, &p.text),
                    (n, &PageText::Extracted(format!("Page {n}")))
                );
            }
        }
    }

    session.revoke();
    let reqs_after_disconnect = server.request_count();
    for win in [&mut win1, &mut win2] {
        assert!(win.page().is_none());
        assert_eq!(
            win.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
    }
    assert_eq!(server.request_count(), reqs_after_disconnect);
    assert!(center.release_viewer_lease(&lease_a) && center.release_viewer_lease(&lease_b));

    let mut bob = listed_session(
        &server.dav_url(),
        WebDavAuth::digest("bob", "bob-pw-80").unwrap(),
        KEY.0,
        vault,
    );
    let (bob_lease, bob_src, _, _) = open_row_pdf(&mut center, &mut bob, 303).unwrap();
    assert!(center.viewer_lease_current(&bob_lease));
    let snap = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&bob_lease.owner),
    );
    assert!(
        center.apply(
            ProfileMode::Normal,
            &snap,
            Change::Revoke(Capability::ReadSelectedResource)
        ) && !center.viewer_lease_current(&bob_lease)
    );
    bob_src.revoke_all();
    center.release_viewer_lease(&bob_lease);

    pdf_store
        .uninstall(&pdf_store.selected("vendor.pdf-reader").unwrap().unwrap())
        .unwrap();
    scan(&mut center, &root);
    assert_eq!(open_row_pdf(&mut center, &mut bob, 304).err(), Some(EMPTY));
    center.take_runner().shutdown().unwrap();
}
