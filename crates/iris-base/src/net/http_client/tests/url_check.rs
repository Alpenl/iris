use crate::net::http_client::*;
use anyhow::Result;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

fn get(url: Url, scope: &NetworkScope) -> Result<HttpStream> {
    open_stream(
        Request {
            method: "GET",
            url,
            headers: &BTreeMap::new(),
            body: None,
            range: None,
        },
        scope,
        &HttpCancel::new(),
        None,
    )
}

#[test]
fn url_check_denial_is_typed_before_dns() {
    let url = Url::parse("https://unused.invalid/").unwrap();
    let scope = NetworkScope::new(url.clone()).with_url_check(|_| anyhow::bail!("blocked"));
    let error = get(url, &scope).err().unwrap();
    assert_eq!(
        error.downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Denied)
    );
    assert!(format!("{error:#}").contains("blocked"));
}

#[test]
fn url_check_initial_denial_does_not_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let scope = NetworkScope::new(url.clone()).with_url_check(|_| anyhow::bail!("blocked"));
    assert_eq!(
        get(url, &scope)
            .err()
            .unwrap()
            .downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Denied)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn url_check_runs_on_every_hop_and_denial_does_not_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}/start", listener.local_addr().unwrap())).unwrap();
    let server = listener.try_clone().unwrap();
    let worker = std::thread::spawn(move || {
        for path in ["/middle", "/blocked"] {
            let (mut socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert!(!line.is_empty());
            }
            write!(socket, "HTTP/1.1 302 Found\r\nLocation: {path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
    });
    let visited = Arc::new(Mutex::new(Vec::new()));
    let recorded = visited.clone();
    let scope = NetworkScope::new(url.clone()).with_url_check(move |url| {
        recorded.lock().unwrap().push(url.path().to_owned());
        if url.path() == "/blocked" {
            anyhow::bail!("blocked");
        }
        Ok(())
    });
    assert_eq!(
        get(url, &scope)
            .err()
            .unwrap()
            .downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Denied)
    );
    worker.join().unwrap();
    assert_eq!(*visited.lock().unwrap(), ["/start", "/middle", "/blocked"]);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
