//! Test-only bridge inside ui::sources. The caller gets the one decision
//! normally passed to authorized_viewers, never the browser's session or URL.
use super::{
    Review, Session,
    session::tests::{exchange, exchange_series, listener},
};
use iris_app::resources::ReadSource;
use std::{
    io::{BufRead, BufReader, ErrorKind, Read},
    net::TcpListener,
    sync::mpsc::sync_channel,
    time::{Duration, Instant},
};

const ITEM: &str = "item.future";
const NEIGHBOR: &str = "neighbor.pdf";

pub(in crate::ui) struct Server(TcpListener);
pub(in crate::ui) struct Directory(Session);

impl Server {
    pub fn loopback() -> Self {
        Self(listener().0)
    }

    /// Separate grants to the same origin deliberately use distinct browser
    /// sessions. No DNS, external host, credentials or ambient profile data.
    pub fn browse(&self, profile: u64, size: u64) -> Directory {
        let url = format!("http://{}/dav", self.0.local_addr().unwrap());
        let mut session = Review::new(&url).unwrap().approve(profile).unwrap();
        let row = |name: &str| {
            format!(
                r#"<response><href>/dav/{name}</href><propstat><prop>
            <getcontentlength>{size}</getcontentlength><getetag>"v1"</getetag>
            </prop><status>HTTP/1.1 200 OK</status></propstat></response>"#
            )
        };
        let xml = format!(
            r#"<multistatus xmlns="DAV:">{}{}</multistatus>"#,
            row(ITEM),
            row(NEIGHBOR)
        );
        let reply = format!(
            "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
            xml.len()
        );
        let request = session.request(session.folder().clone()).unwrap();
        let listing = exchange(&self.0, "", &reply, || request.run()).unwrap();
        session.receive(listing).unwrap();
        let directory = Directory(session);
        directory.assert_listed();
        directory
    }

    pub fn quiet(&self) {
        assert_eq!(self.0.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    /// A cancelled ticket can be delivered before the I/O worker finishes.
    /// Withhold all response bytes and require the *client* to close its
    /// connection. Neither a cancelled ticket alone nor server EOF suffices.
    fn stalled(&self, range: &str, expires: Instant, cancel: impl FnOnce()) {
        let socket = loop {
            match self.0.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < expires, "expected an authorized GET");
                    std::thread::park_timeout(Duration::from_millis(1));
                }
                Err(error) => panic!("loopback failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        let mut reader = BufReader::new((&socket).take(4097));
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            let remaining = expires.checked_duration_since(Instant::now()).unwrap();
            socket
                .set_read_timeout(Some(remaining.min(Duration::from_secs(2))))
                .unwrap();
            assert!(reader.read_line(&mut headers).unwrap() > 0 && headers.len() < 4096);
        }
        assert!(headers.starts_with(&format!("GET /dav/{ITEM} HTTP/1.1\r\n")));
        assert!(headers.contains(&format!("\r\nRange: bytes={range}\r\n")));
        assert!(headers.contains("\r\nIf-Match: \"v1\"\r\n"));
        let lower = headers.to_ascii_lowercase();
        assert!(!lower.contains("authorization:") && !lower.contains("cookie:"));
        cancel();
        let remaining = expires.checked_duration_since(Instant::now()).unwrap();
        socket.set_read_timeout(Some(remaining)).unwrap();
        match reader.read(&mut [0]) {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) => {}
            result => panic!("cancelled HTTP reader did not disconnect: {result:?}"),
        }
        assert!(Instant::now() < expires);
    }

    /// Arm the strict range exchange before the non-Send UI owner starts
    /// its runner. Empty replies exercise cancellation with a silent peer.
    pub fn exchange<T>(
        &self,
        range: &str,
        reply: &[u8],
        on_request: impl FnOnce() + Send,
        run: impl FnOnce() -> T,
    ) -> T {
        let (armed, start) = sync_channel(1);
        let (done, finish) = sync_channel(1);
        std::thread::scope(move |scope| {
            let transport = scope.spawn(move || {
                if reply.is_empty() {
                    self.quiet();
                    let expires = Instant::now() + Duration::from_secs(5);
                    armed.send(()).unwrap();
                    self.stalled(range, expires, on_request);
                    finish
                        .recv_timeout(expires.saturating_duration_since(Instant::now()))
                        .unwrap();
                    assert!(Instant::now() < expires);
                    self.quiet();
                } else {
                    exchange_series(&self.0, &[(ITEM, range, reply)], on_request, move || {
                        armed.send(()).unwrap();
                        finish.recv_timeout(Duration::from_secs(10)).unwrap();
                    });
                }
            });
            start.recv_timeout(Duration::from_secs(5)).unwrap();
            let result = run();
            done.send(()).unwrap();
            transport.join().unwrap();
            result
        })
    }
}

impl Directory {
    pub fn assert_listed(&self) {
        assert_eq!(self.0.rows().len(), 2);
        assert_eq!(self.0.rows()[0].name, ITEM);
        assert_eq!(self.0.rows()[1].name, NEIGHBOR);
    }

    pub fn select(&mut self) -> (ReadSource, String, Instant) {
        self.assert_listed();
        let file = self.0.open(0).unwrap();
        (file.source, file.title, file.expires)
    }
}
