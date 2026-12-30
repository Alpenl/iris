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
