use super::super::*;
use crate::{
    actor::{Executor, IoOutcome, TaskContext},
    instance::Blob,
    ledger::{Ledger, Resource},
};
use iris_api::v2::{Capability, ErrorCode, Generation, Id, NetworkDeclaration, Role, task::Task};
use iris_base::net::http_client::HttpCancel;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

fn headers(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0; 1];
    while !bytes.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut buf).unwrap();
        bytes.push(buf[0]);
        assert!(bytes.len() < 65536);
    }
    String::from_utf8(bytes).unwrap()
}
fn server(
    responses: Vec<&'static [u8]>,
) -> (String, mpsc::Receiver<String>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/start", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        for response in responses {
            let end = Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    stream.set_nonblocking(false).unwrap();
                    break stream;
                }
                assert!(Instant::now() < end, "request never arrived");
                std::thread::sleep(Duration::from_millis(5));
            };
            tx.send(headers(&mut stream)).unwrap();
            stream.write_all(response).unwrap();
        }
    });
    (url, rx, thread)
}
fn setup(url: &str) -> (NetworkGrant, NetworkExecutor, Id, Ledger) {
    let ledger = Ledger::default();
    let grant = NetworkGrant::new(
        "http-tests".into(),
        BTreeSet::from([Capability::NetHttp]),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let origin = grant
        .confirm_origin(url, TransportKind::Http, &["127.0.0.1".parse().unwrap()])
        .unwrap();
    let executor = NetworkExecutor::new(grant.clone(), ledger.clone(), BTreeSet::new()).unwrap();
    (grant, executor, origin, ledger)
}
fn context(ledger: &Ledger) -> TaskContext {
    TaskContext {
        instance_id: Id(1),
        window: None,
        owner: "http-tests".into(),
        role: Role::Control,
        generation: Generation::default(),
        cancel: HttpCancel::default(),
        ledger: ledger.clone(),
    }
}
fn start(url: &str, origin: Id, follow_redirects: bool, stream_body: bool) -> Task {
    Task::HttpStart {
        method: if stream_body { "POST" } else { "GET" }.into(),
        url: url.into(),
        headers: Vec::new(),
        body_handle: None,
        stream_body,
        follow_redirects,
        timeout_ms: Some(2000),
        origin_grant: Some(origin),
    }
}
fn execute(
    executor: &NetworkExecutor,
    task: Task,
    ledger: &Ledger,
) -> Result<IoOutcome, ErrorCode> {
    run(executor.prepare(task, &BTreeMap::new(), context(ledger))?)
}
fn run(operation: crate::actor::Operation) -> Result<IoOutcome, ErrorCode> {
    let mut outcome = receive(operation)?;
    outcome.acknowledge();
    Ok(outcome)
}
fn receive(operation: crate::actor::Operation) -> Result<IoOutcome, ErrorCode> {
    let pool = crate::pool::IoPool::new()?;
    let (tx, rx) = mpsc::sync_channel(1);
    operation.dispatch(
        &pool,
        Role::Control,
        "test",
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    )?;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| ErrorCode::Timeout)?
}
fn handle(outcome: &IoOutcome) -> Id {
    serde_json::from_value(outcome.value["stream_handle"].clone()).unwrap()
}

#[test]
fn discarded_http_opens_reclaim_handles_and_quota_before_retry() {
    let (url, rx, server) = server(vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata";
        16
    ]);
    let (_grant, executor, origin, ledger) = setup(&url);
    let baseline = ledger.used(None, Resource::HostBytes);
    for attempt in 0..16 {
        let context = context(&ledger);
        let cancel = context.cancel.clone();
        let opened = receive(
            executor
                .prepare(start(&url, origin, false, false), &BTreeMap::new(), context)
                .unwrap(),
        )
        .unwrap();
        let id = handle(&opened);
        assert_eq!(ledger.used(None, Resource::ControlHttp), 1);
        // Both request cancellation and an abandoned delivery must reclaim it.
        if attempt % 2 == 0 {
            cancel.cancel();
        }
        drop(opened);
        for resource in [Resource::Http, Resource::ControlHttp, Resource::Handle] {
            assert_eq!(ledger.used(None, resource), 0);
        }
        assert_eq!(ledger.used(None, Resource::HostBytes), baseline);
        assert_eq!(executor.close(id.0), Err(ErrorCode::StaleHandle));
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    server.join().unwrap();
}

#[test]
fn repeated_headers_bounded_reads_and_http_errors_are_preserved() {
    let (url,rx,thread)=server(vec![b"HTTP/1.1 403 Forbidden\r\nContent-Length: 6\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: b=2; Path=/\r\n\r\nabcdef"]);
    let (_grant, executor, origin, ledger) = setup(&url);
    let opened = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(opened.value["status"], 403);
    assert_eq!(
        opened.value["headers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h[0] == "set-cookie")
            .count(),
        2
    );
    let handle = handle(&opened);
    drop(opened);
    let first = execute(&executor, Task::HttpRead { handle, len: 4 }, &ledger).unwrap();
    assert_eq!(first.blob.as_ref().unwrap().bytes, b"abcd");
    assert!(matches!(
        executor.prepare(
            Task::HttpRead { handle, len: 4 },
            &BTreeMap::new(),
            context(&ledger)
        ),
        Err(ErrorCode::BadState)
    ));
    drop(first); // terminal delivery releases the per-handle operation slot
    let second = execute(&executor, Task::HttpRead { handle, len: 4 }, &ledger).unwrap();
    assert_eq!(second.blob.as_ref().unwrap().bytes, b"ef");
    drop(second);
    assert_eq!(
        execute(&executor, Task::HttpRead { handle, len: 4 }, &ledger)
            .unwrap()
            .value["eof"],
        true
    );
    executor.close(handle.0).unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
    assert!(rx.recv().unwrap().starts_with("GET /start HTTP/1.1\r\n"));
    thread.join().unwrap();
}

#[test]
fn redirect_cookies_remain_origin_bound_and_plaintext_auth_needs_confirmation() {
    let (url,rx,thread)=server(vec![b"HTTP/1.1 302 Found\r\nLocation: /end\r\nSet-Cookie: a=1; Path=/\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]);
    let (grant, executor, origin, ledger) = setup(&url);
    grant.confirm_insecure_auth(origin).unwrap();
    let result = execute(&executor, start(&url, origin, true, false), &ledger).unwrap();
    assert_eq!(result.value["status"], 200);
    assert!(!rx.recv().unwrap().contains("Cookie:"));
    assert!(rx.recv().unwrap().contains("Cookie: a=1\r\n"));
    executor.stop();
    thread.join().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (_grant, executor, origin, ledger) = setup(&url);
    let mut task = start(&url, origin, false, false);
    if let Task::HttpStart { headers, .. } = &mut task {
        headers.push(("Authorization".into(), "Basic secret".into()));
    }
    assert!(matches!(
        executor.prepare(task, &BTreeMap::new(), context(&ledger)),
        Err(ErrorCode::Denied)
    ));
    assert!(listener.accept().is_err());
}

#[test]
fn stream_upload_uses_host_framing_and_returns_response_after_finish() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/upload", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let head = headers(&mut stream);
        assert!(head.contains("Transfer-Encoding: chunked\r\n"));
        let mut body = Vec::new();
        let mut byte = [0; 1];
        while !body.ends_with(b"0\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            body.push(byte[0]);
            assert!(body.len() < 100);
        }
        assert_eq!(body, b"3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n");
        stream
            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let (_grant, executor, origin, ledger) = setup(&url);
    let opened = execute(&executor, start(&url, origin, false, true), &ledger).unwrap();
    assert_eq!(opened.value["state"], "upload");
    let handle = handle(&opened);
    for (bytes, finish) in [(b"abc", false), (b"def", true)] {
        let blob = Arc::new(Blob::new(&ledger, "http-tests", bytes.to_vec()).unwrap());
        let blobs = BTreeMap::from([(9, blob)]);
        let result = run(executor
            .prepare(
                Task::HttpWrite {
                    handle,
                    blob: Id(9),
                    finish,
                },
                &blobs,
                context(&ledger),
            )
            .unwrap())
        .unwrap();
        if finish {
            assert_eq!(result.value["status"], 201);
        }
    }
    executor.stop();
    thread.join().unwrap();
}

#[test]
fn revocation_interrupts_a_blocked_socket_and_other_instances_cannot_reuse_handles() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        headers(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n")
            .unwrap();
        let _ = stream.read(&mut [0; 1]);
    });
    let (grant, executor, origin, ledger) = setup(&url);
    let opened = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    let handle = handle(&opened);
    let mut other = context(&ledger);
    other.instance_id = Id(2);
    assert!(matches!(
        executor.prepare(Task::HttpRead { handle, len: 10 }, &BTreeMap::new(), other),
        Err(ErrorCode::Denied)
    ));
    let read = executor
        .prepare(
            Task::HttpRead { handle, len: 10 },
            &BTreeMap::new(),
            context(&ledger),
        )
        .unwrap();
    let worker = std::thread::spawn(move || run(read));
    std::thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    grant.revoke_origin(origin).unwrap();
    assert!(worker.join().unwrap().is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
    executor.stop();
    server.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

fn read_all(executor: &NetworkExecutor, handle: Id, ledger: &Ledger) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let res = execute(executor, Task::HttpRead { handle, len: 64 }, ledger).unwrap();
        if let Some(blob) = res.blob {
            out.extend_from_slice(&blob.bytes);
        }
        if res.value["eof"].as_bool() == Some(true) {
            break;
        }
    }
    let _ = executor.close(handle.0);
    out
}

#[test]
fn keep_alive_pool_reuses_single_tcp_connection_for_fixed_chunked_and_head() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/ka", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = accepts.clone();
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        let req1 = headers(&mut stream);
        assert!(req1.to_ascii_lowercase().contains("connection: keep-alive"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
            .unwrap();

        let req2 = headers(&mut stream);
        assert!(req2.starts_with("GET /ka "));
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nworld\r\n0\r\n\r\n",
            )
            .unwrap();

        let req3 = headers(&mut stream);
        assert!(req3.starts_with("HEAD /ka "));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n")
            .unwrap();

        let req4 = headers(&mut stream);
        assert!(req4.starts_with("GET /ka "));
        stream
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .unwrap();
    });

    let (grant, executor, origin, ledger) = setup(&url);

    // 1. Fixed Content-Length body
    let r1 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r1), &ledger), b"hello");

    // 2. Chunked body — reuses same TCP connection
    let r2 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r2), &ledger), b"world");

    // 3. HEAD response (immediate recycle in receive()) — reuses same TCP connection
    let head_task = Task::HttpStart {
        method: "HEAD".into(),
        url: url.clone(),
        headers: Vec::new(),
        body_handle: None,
        stream_body: false,
        follow_redirects: false,
        timeout_ms: Some(2000),
        origin_grant: Some(origin),
    };
    let r3 = execute(&executor, head_task, &ledger).unwrap();
    assert_eq!(r3.value["status"], 200);

    // 4. 204 No Content — reuses same TCP connection
    let r4 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(r4.value["status"], 204);

    assert_eq!(accepts.load(Ordering::SeqCst), 1);
    executor.stop();
    drop(grant);
    thread.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn keep_alive_pool_isolates_plugins_and_evicts_idle_sockets_on_revoke() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/iso", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = accepts.clone();
    let (closed_tx, closed_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        // First connection belongs to plugin A; wait for EOF after revoke.
        let (mut s1, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        headers(&mut s1);
        s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nA")
            .unwrap();

        // Second connection must be opened by plugin B (no cross-plugin reuse).
        let (mut s2, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        headers(&mut s2);
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nB")
            .unwrap();

        // Verify plugin A's idle pooled socket closes promptly when revoked.
        s1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0u8; 1];
        let eof = matches!(s1.read(&mut buf), Ok(0) | Err(_));
        closed_tx.send(eof).unwrap();
    });

    let ledger = Ledger::default();
    let make = |owner: &str| {
        let grant = NetworkGrant::new(
            owner.into(),
            BTreeSet::from([Capability::NetHttp]),
            NetworkDeclaration::default(),
            &ledger,
        )
        .unwrap();
        let origin = grant
            .confirm_origin(&url, TransportKind::Http, &["127.0.0.1".parse().unwrap()])
            .unwrap();
        let exec = NetworkExecutor::new(grant.clone(), ledger.clone(), BTreeSet::new()).unwrap();
        (grant, exec, origin)
    };
    let make_ctx = |owner: &str| TaskContext {
        instance_id: Id(1),
        window: None,
        owner: owner.into(),
        role: Role::Control,
        generation: Generation::default(),
        cancel: HttpCancel::default(),
        ledger: ledger.clone(),
    };
    let (grant_a, exec_a, origin_a) = make("plugin-a");
    let (grant_b, exec_b, origin_b) = make("plugin-b");

    let op_a = exec_a
        .prepare(
            start(&url, origin_a, false, false),
            &BTreeMap::new(),
            make_ctx("plugin-a"),
        )
        .unwrap();
    let res_a = run(op_a).unwrap();
    let read_a = exec_a
        .prepare(
            Task::HttpRead {
                handle: handle(&res_a),
                len: 16,
            },
            &BTreeMap::new(),
            make_ctx("plugin-a"),
        )
        .unwrap();
    assert_eq!(run(read_a).unwrap().blob.unwrap().bytes, b"A");

    let op_b = exec_b
        .prepare(
            start(&url, origin_b, false, false),
            &BTreeMap::new(),
            make_ctx("plugin-b"),
        )
        .unwrap();
    let res_b = run(op_b).unwrap();
    let read_b = exec_b
        .prepare(
            Task::HttpRead {
                handle: handle(&res_b),
                len: 16,
            },
            &BTreeMap::new(),
            make_ctx("plugin-b"),
        )
        .unwrap();
    assert_eq!(run(read_b).unwrap().blob.unwrap().bytes, b"B");

    assert_eq!(accepts.load(Ordering::SeqCst), 2);
    grant_a.revoke();
    assert!(closed_rx.recv_timeout(Duration::from_secs(2)).unwrap());

    exec_a.stop();
    exec_b.stop();
    drop((grant_a, grant_b));
    thread.join().unwrap();
}

#[test]
fn keep_alive_pool_retries_stale_socket_and_respects_connection_close() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/stale", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = accepts.clone();
    let thread = std::thread::spawn(move || {
        // Conn 1: answers HTTP/1.1 without Connection: close, then abruptly closes
        // right after reading the next request (simulating mid-race keep-alive close).
        let (mut s1, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        headers(&mut s1);
        s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n#1")
            .unwrap();
        let _ = headers(&mut s1);
        drop(s1);

        // Conn 2: fresh dial from transparent GET retry; responds with Connection: close.
        let (mut s2, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        headers(&mut s2);
        s2.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\n#2")
            .unwrap();

        // Conn 3: because Conn 2 sent Connection: close, request #3 must open a new socket.
        let (mut s3, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        headers(&mut s3);
        s3.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n#3")
            .unwrap();
    });

    let (grant, executor, origin, ledger) = setup(&url);

    let r1 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r1), &ledger), b"#1");

    // Request #2 hits Conn 1 which closes without replying; must retry transparently on Conn 2.
    let r2 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r2), &ledger), b"#2");

    // Request #3 must open Conn 3 because Conn 2 sent Connection: close.
    let r3 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r3), &ledger), b"#3");

    assert_eq!(accepts.load(Ordering::SeqCst), 3);
    executor.stop();
    drop(grant);
    thread.join().unwrap();
}

#[test]
fn keep_alive_pool_drops_direct_socket_without_peer_addr() {
    use iris_base::net::http_client::{
        HttpCancel, NetworkScope, connect_http_transport, proxy::ProxyRouteKey,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/direct-only", listener.local_addr().unwrap());
    let (done_tx, done_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (_s1, _) = listener.accept().unwrap();
        let (_s2, _) = listener.accept().unwrap();
        // Keep peer sockets open until both checkout_pooled() liveness probes finish.
        let _ = done_rx.recv();
    });

    let (grant, executor, origin, ledger) = setup(&url);
    let (req_grant, parsed) = grant
        .request_normalized(
            &url,
            crate::network::TransportKind::Http,
            Some(origin),
            crate::ledger::Activity::default(),
        )
        .unwrap();
    let scope = NetworkScope::authorized(parsed.clone(), req_grant.clone()).unwrap();
    let cancel = HttpCancel::default();

    // Direct socket with `peer_addr == None` must be rejected fail-closed by `return_pooled`.
    let (transport1, _reg1, _) = connect_http_transport(&parsed, &scope, &cancel, None).unwrap();
    req_grant.return_pooled(&parsed, ProxyRouteKey::direct(), transport1, None);
    assert!(
        req_grant
            .checkout_pooled(&parsed, &ProxyRouteKey::direct())
            .unwrap()
            .is_none()
    );

    // Direct socket with verified `Some(peer_addr)` is pooled and re-checked on checkout.
    let (transport2, _reg2, _) = connect_http_transport(&parsed, &scope, &cancel, None).unwrap();
    let addr2 = transport2.peer_addr().unwrap();
    req_grant.return_pooled(&parsed, ProxyRouteKey::direct(), transport2, Some(addr2));
    let checked_out = req_grant
        .checkout_pooled(&parsed, &ProxyRouteKey::direct())
        .unwrap();
    assert!(checked_out.is_some());
    drop(checked_out);

    let _ = done_tx.send(());
    executor.stop();
    drop((req_grant, grant));
    server.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn keep_alive_pool_does_not_reuse_stale_socket_for_non_idempotent_post() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/sync", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = accepts.clone();
    let thread = std::thread::spawn(move || {
        // Conn 1: serves initial GET with HTTP/1.1 keep-alive, then monitors for any
        // reused request on the same socket and drops without replying if reused.
        let (mut s1, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        let req1 = headers(&mut s1);
        assert!(req1.starts_with("GET /sync "));
        s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n#1")
            .unwrap();
        let watcher = std::thread::spawn(move || {
            let mut probe = [0u8; 1];
            let _ = s1.read(&mut probe);
            drop(s1);
        });

        // Conn 2: non-idempotent POST must dial a fresh socket instead of risking stale Conn 1.
        let (mut s2, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        let req2 = headers(&mut s2);
        assert!(req2.starts_with("POST /sync "));
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        drop(s2);
        watcher.join().unwrap();
    });

    let (grant, executor, origin, ledger) = setup(&url);

    let r1 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r1), &ledger), b"#1");

    let post_task = Task::HttpStart {
        method: "POST".into(),
        url: url.clone(),
        headers: Vec::new(),
        body_handle: None,
        stream_body: false,
        follow_redirects: false,
        timeout_ms: Some(2000),
        origin_grant: Some(origin),
    };
    let r2 = execute(&executor, post_task, &ledger).unwrap();
    assert_eq!(r2.value["status"], 200);
    assert_eq!(read_all(&executor, handle(&r2), &ledger), b"ok");
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    grant.revoke();
    executor.stop();
    drop(grant);
    thread.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn control_http_handle_survives_media_advance_and_closes_on_context_change() {
    let (url, _rx, server) = server(vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nsync",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndrop",
    ]);
    let ledger = Ledger::default();
    let grant = NetworkGrant::new(
        "http-tests".into(),
        BTreeSet::from([Capability::NetHttp]),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let origin = grant
        .confirm_origin(&url, TransportKind::Http, &["127.0.0.1".parse().unwrap()])
        .unwrap();
    let executor =
        NetworkExecutor::new_control(grant.clone(), ledger.clone(), BTreeSet::new()).unwrap();

    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_context = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };
    let ctx_for = |generation| TaskContext {
        instance_id: Id(1),
        window: Some(Id(1)),
        owner: "http-tests".into(),
        role: Role::Control,
        generation,
        cancel: HttpCancel::default(),
        ledger: ledger.clone(),
    };

    executor.generation_changed(gen0);
    let opened = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_for(gen0),
        )
        .unwrap())
    .unwrap();
    let h1 = handle(&opened);
    drop(opened);

    // Media-only advance keeps Control HTTP handles alive and readable at the new generation.
    executor.generation_changed(gen_next_media);
    let read = run(executor
        .prepare(
            Task::HttpRead {
                handle: h1,
                len: 16,
            },
            &BTreeMap::new(),
            ctx_for(gen_next_media),
        )
        .unwrap())
    .unwrap();
    assert_eq!(read.blob.as_ref().unwrap().bytes, b"sync");
    drop(read);
    executor.close(h1.0).unwrap();

    // Context advance closes and rejects open Control HTTP handles.
    let opened2 = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_for(gen_next_media),
        )
        .unwrap())
    .unwrap();
    let h2 = handle(&opened2);
    drop(opened2);
    executor.generation_changed(gen_next_context);
    assert!(matches!(
        executor.prepare(
            Task::HttpRead {
                handle: h2,
                len: 16,
            },
            &BTreeMap::new(),
            ctx_for(gen_next_context),
        ),
        Err(ErrorCode::StaleHandle)
    ));

    executor.stop();
    drop(grant);
    server.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn cancelled_control_http_handles_are_reclaimed_on_media_advance_and_next_start() {
    let (url, _rx, server) = server(vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nlive",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndead",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nkill",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnext",
    ]);
    let ledger = Ledger::default();
    let grant = NetworkGrant::new(
        "http-tests".into(),
        BTreeSet::from([Capability::NetHttp]),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let origin = grant
        .confirm_origin(&url, TransportKind::Http, &["127.0.0.1".parse().unwrap()])
        .unwrap();
    let executor =
        NetworkExecutor::new_control(grant.clone(), ledger.clone(), BTreeSet::new()).unwrap();

    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let ctx_with = |generation, cancel| TaskContext {
        instance_id: Id(1),
        window: Some(Id(1)),
        owner: "http-tests".into(),
        role: Role::Control,
        generation,
        cancel,
        ledger: ledger.clone(),
    };

    executor.generation_changed(gen0);
    let live_cancel = HttpCancel::default();
    let resolve_cancel = HttpCancel::default();
    let opened_live = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_with(gen0, live_cancel.clone()),
        )
        .unwrap())
    .unwrap();
    let h_live = handle(&opened_live);
    drop(opened_live);

    let opened_resolve = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_with(gen0, resolve_cancel.clone()),
        )
        .unwrap())
    .unwrap();
    let h_resolve = handle(&opened_resolve);
    drop(opened_resolve);
    assert_eq!(ledger.used(None, Resource::ControlHttp), 2);

    // Rapid episode switch cancels SourceResolve's request_cancel: the cancelled handle must be
    // reclaimed immediately on cancel (even before generation_changed or a new HttpStart on this
    // executor, so sibling windows and StreamStores immediately recover shared Ledger quota).
    resolve_cancel.cancel();
    assert_eq!(ledger.used(None, Resource::ControlHttp), 1);
    assert_eq!(executor.close(h_resolve.0), Err(ErrorCode::StaleHandle));
    executor.generation_changed(gen_next_media);
    assert_eq!(ledger.used(None, Resource::ControlHttp), 1);

    let live_read = run(executor
        .prepare(
            Task::HttpRead {
                handle: h_live,
                len: 16,
            },
            &BTreeMap::new(),
            ctx_with(gen_next_media, HttpCancel::default()),
        )
        .unwrap())
    .unwrap();
    assert_eq!(live_read.blob.as_ref().unwrap().bytes, b"live");
    drop(live_read);
    executor.close(h_live.0).unwrap();
    assert_eq!(ledger.used(None, Resource::ControlHttp), 0);

    // Cancelling a request-scoped handle without advance_window (e.g. cancelled SourceBrowse)
    // immediately frees ControlHttp quota without waiting for another HttpStart on this executor.
    let browse_cancel = HttpCancel::default();
    let opened_browse = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_with(gen_next_media, browse_cancel.clone()),
        )
        .unwrap())
    .unwrap();
    let h_browse = handle(&opened_browse);
    drop(opened_browse);
    assert_eq!(ledger.used(None, Resource::ControlHttp), 1);

    browse_cancel.cancel();
    assert_eq!(ledger.used(None, Resource::ControlHttp), 0);
    assert_eq!(executor.close(h_browse.0), Err(ErrorCode::StaleHandle));
    let opened_next = run(executor
        .prepare(
            start(&url, origin, false, false),
            &BTreeMap::new(),
            ctx_with(gen_next_media, HttpCancel::default()),
        )
        .unwrap())
    .unwrap();
    let h_next = handle(&opened_next);
    drop(opened_next);
    assert_eq!(ledger.used(None, Resource::ControlHttp), 1);

    executor.close(h_next.0).unwrap();
    assert_eq!(ledger.used(None, Resource::ControlHttp), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);

    executor.stop();
    drop(grant);
    server.join().unwrap();
}

#[test]
fn cross_origin_redirect_strips_credentials_respects_method_and_cancels_on_origin_revoke() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Mock CDN target server (simulates public HTTPS:443 CDN like ipfs-gateway.qzy.xyz).
    let cdn_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let cdn_url = format!(
        "http://{}/ipfs/video.bin",
        cdn_listener.local_addr().unwrap()
    );
    let cdn_accepts = Arc::new(AtomicUsize::new(0));
    let cdn_accepts_srv = cdn_accepts.clone();
    let (cdn_req_tx, cdn_req_rx) = mpsc::channel();
    let (cdn_block_tx, cdn_block_rx) = mpsc::channel();
    let cdn_thread = std::thread::spawn(move || {
        // 1. First GET from 302 redirect (keep-alive).
        let (mut s1, _) = cdn_listener.accept().unwrap();
        cdn_accepts_srv.fetch_add(1, Ordering::SeqCst);
        cdn_req_tx.send(headers(&mut s1)).unwrap();
        s1.write_all(
            b"HTTP/1.1 200 OK\r\nSet-Cookie: cdn_sid=should_ignore; Path=/\r\nContent-Length: 4\r\n\r\nBODY",
        )
        .unwrap();

        // 2. Second request reuses keep-alive socket (POST -> 303 -> GET).
        cdn_req_tx.send(headers(&mut s1)).unwrap();
        s1.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 3\r\n\r\n303")
            .unwrap();
        drop(s1);

        // 3. Third request stalls body so origin revocation can interrupt it.
        let (mut s2, _) = cdn_listener.accept().unwrap();
        cdn_accepts_srv.fetch_add(1, Ordering::SeqCst);
        cdn_req_tx.send(headers(&mut s2)).unwrap();
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
            .unwrap();
        let _ = cdn_block_tx.send(());
        let _ = s2.read(&mut [0u8; 1]);
    });

    // Confirmed origin server (simulates WebDAV server with auth + cookies + 302 redirects).
    let origin_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin_url = format!("http://{}/dav/file", origin_listener.local_addr().unwrap());
    let cdn_loc = cdn_url.clone();
    let (origin_req_tx, origin_req_rx) = mpsc::channel();
    let origin_thread = std::thread::spawn(move || {
        let handle_one = |resp: String| {
            let (mut sock, _) = origin_listener.accept().unwrap();
            let request = headers(&mut sock);
            // The 303 case sends a real POST body. Closing with unread data can
            // reset the socket on Windows before the client sees the redirect.
            if resp.starts_with("HTTP/1.1 303 ") {
                assert!(request.starts_with("POST /dav/file "));
                assert!(
                    request
                        .lines()
                        .any(|line| line.eq_ignore_ascii_case("Content-Length: 7"))
                );
                let mut body = [0; 7];
                sock.read_exact(&mut body).unwrap();
                assert_eq!(&body, b"payload");
            }
            origin_req_tx.send(request).unwrap();
            sock.write_all(resp.as_bytes()).unwrap();
        };
        // 1. Prime origin cookie jar with same-origin 200.
        handle_one(
            "HTTP/1.1 200 OK\r\nSet-Cookie: dav_sid=secret; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        );
        // 2. GET -> 302 to CDN (allowed; auth + Cookie + CookieJar must be stripped; Range kept).
        handle_one(format!(
            "HTTP/1.1 302 Found\r\nLocation: {cdn_loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        // 3. POST -> 307 to CDN (denied; non-read-only method).
        handle_one(format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {cdn_loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        // 4. POST -> 302 to CDN (denied; POST->302 does not get cross-origin public redirect).
        handle_one(format!(
            "HTTP/1.1 302 Found\r\nLocation: {cdn_loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        // 5. POST -> 303 to CDN (allowed; rewritten to bodyless GET with auth stripped).
        handle_one(format!(
            "HTTP/1.1 303 See Other\r\nLocation: {cdn_loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        // 6. GET -> 302 to disallowed targets (loopback, localhost, .local, non-443, http downgrade).
        for bad in [
            "https://127.0.0.1/evil",
            "https://localhost/evil",
            "https://nas.local/evil",
            "https://cdn.example:8443/evil",
            "http://cdn.example/evil",
        ] {
            handle_one(format!(
                "HTTP/1.1 302 Found\r\nLocation: {bad}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ));
        }
        // 7. GET -> 302 to stalling CDN response for revocation interruption test.
        handle_one(format!(
            "HTTP/1.1 302 Found\r\nLocation: {cdn_loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
    });

    let (grant, executor, origin, ledger) = setup(&origin_url);
    grant.confirm_insecure_auth(origin).unwrap();
    grant.allow_test_redirect_target(&cdn_url);

    // Direct request to the CDN without redirect must still fail closed (NetworkGrant untouched).
    assert_eq!(
        executor
            .prepare(
                Task::HttpStart {
                    method: "GET".into(),
                    url: cdn_url.clone(),
                    headers: Vec::new(),
                    body_handle: None,
                    stream_body: false,
                    follow_redirects: true,
                    timeout_ms: Some(2000),
                    origin_grant: None,
                },
                &BTreeMap::new(),
                context(&ledger),
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // 1. Prime origin CookieJar.
    let prime = execute(&executor, start(&origin_url, origin, true, false), &ledger).unwrap();
    assert_eq!(prime.value["status"], 200);
    executor.close(handle(&prime).0).unwrap();
    origin_req_rx.recv().unwrap();

    // 2. GET with Authorization + explicit Cookie + Range follows 302 to CDN with credentials stripped.
    let mut get_task = start(&origin_url, origin, true, false);
    if let Task::HttpStart { headers, .. } = &mut get_task {
        headers.push(("Authorization".into(), "Basic c2VjcmV0".into()));
        headers.push(("Cookie".into(), "manual=secret".into()));
        headers.push(("Range".into(), "bytes=0-3".into()));
    }
    let redirected = execute(&executor, get_task, &ledger).unwrap();
    assert_eq!(redirected.value["status"], 200);
    assert_eq!(redirected.value["url"], cdn_url);
    assert_eq!(read_all(&executor, handle(&redirected), &ledger), b"BODY");

    let origin_seen = origin_req_rx.recv().unwrap();
    assert!(origin_seen.contains("Authorization: Basic c2VjcmV0\r\n"));
    let cdn_seen = cdn_req_rx.recv().unwrap();
    assert!(cdn_seen.starts_with("GET /ipfs/video.bin HTTP/1.1\r\n"));
    assert!(cdn_seen.contains("Range: bytes=0-3\r\n"));
    assert!(
        !cdn_seen.to_ascii_lowercase().contains("authorization:"),
        "Authorization leaked to redirected CDN: {cdn_seen}"
    );
    assert!(
        !cdn_seen.to_ascii_lowercase().contains("cookie:"),
        "Cookie leaked to redirected CDN: {cdn_seen}"
    );

    // 3 & 4. POST -> 307 and POST -> 302 cross-origin redirects must be denied.
    for _ in 0..2 {
        let post_task = Task::HttpStart {
            method: "POST".into(),
            url: origin_url.clone(),
            headers: vec![("Authorization".into(), "Basic c2VjcmV0".into())],
            body_handle: None,
            stream_body: false,
            follow_redirects: true,
            timeout_ms: Some(2000),
            origin_grant: Some(origin),
        };
        assert_eq!(
            execute(&executor, post_task, &ledger).err(),
            Some(ErrorCode::Denied)
        );
        origin_req_rx.recv().unwrap();
    }

    // 5. POST -> 303 -> GET cross-origin redirect succeeds with body & auth stripped and reuses keep-alive.
    let body_blob = Arc::new(Blob::new(&ledger, "http-tests", b"payload".to_vec()).unwrap());
    let blobs = BTreeMap::from([(42, body_blob)]);
    let post_303 = Task::HttpStart {
        method: "POST".into(),
        url: origin_url.clone(),
        headers: vec![
            ("Authorization".into(), "Basic c2VjcmV0".into()),
            ("Content-Type".into(), "text/plain".into()),
        ],
        body_handle: Some(Id(42)),
        stream_body: false,
        follow_redirects: true,
        timeout_ms: Some(2000),
        origin_grant: Some(origin),
    };
    let res_303 = run(executor
        .prepare(post_303, &blobs, context(&ledger))
        .unwrap())
    .unwrap();
    assert_eq!(res_303.value["status"], 200);
    assert_eq!(read_all(&executor, handle(&res_303), &ledger), b"303");
    origin_req_rx.recv().unwrap();
    let cdn_303 = cdn_req_rx.recv().unwrap();
    assert!(cdn_303.starts_with("GET /ipfs/video.bin HTTP/1.1\r\n"));
    assert!(!cdn_303.to_ascii_lowercase().contains("authorization:"));
    assert!(!cdn_303.to_ascii_lowercase().contains("cookie:"));
    assert!(!cdn_303.to_ascii_lowercase().contains("content-type:"));

    // 6. Disallowed redirect targets fail closed before dialing.
    for _ in 0..5 {
        assert_eq!(
            execute(&executor, start(&origin_url, origin, true, false), &ledger).err(),
            Some(ErrorCode::Denied)
        );
        origin_req_rx.recv().unwrap();
    }

    // 7. Revoking the confirmed origin immediately interrupts an active redirected read.
    let stalled = execute(&executor, start(&origin_url, origin, true, false), &ledger).unwrap();
    let stalled_handle = handle(&stalled);
    drop(stalled);
    origin_req_rx.recv().unwrap();
    cdn_req_rx.recv().unwrap();
    cdn_block_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let read_op = executor
        .prepare(
            Task::HttpRead {
                handle: stalled_handle,
                len: 64,
            },
            &BTreeMap::new(),
            context(&ledger),
        )
        .unwrap();
    let reader_th = std::thread::spawn(move || run(read_op));
    std::thread::sleep(Duration::from_millis(20));
    let revoked_at = Instant::now();
    grant.revoke_origin(origin).unwrap();
    assert!(reader_th.join().unwrap().is_err());
    assert!(
        revoked_at.elapsed() < Duration::from_secs(1),
        "origin revocation must immediately cancel redirected socket"
    );
    assert_eq!(cdn_accepts.load(Ordering::SeqCst), 2);

    executor.stop();
    drop(grant);
    origin_thread.join().unwrap();
    cdn_thread.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn header_only_te_and_cl_and_identical_duplicate_cl_succeed_without_pooling_while_body_conflicts_reject()
 {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Safe RFC quirks: HEAD/204/304 with TE+CL, GET with byte-identical duplicate CL,
    //    GET with identical comma-separated CL, and OWS-padded CL/TE all succeed, and
    //    ambiguous TE+CL / duplicate-CL responses NEVER recycle the socket into keep-alive.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/quirks", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = accepts.clone();
    let thread = std::thread::spawn(move || {
        let replies: &[&[u8]] = &[
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 99\r\n\r\n",
            b"HTTP/1.1 204 No Content\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: chunked\r\nContent-Length: 99\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5, 5\r\n\r\nworld",
            b"HTTP/1.1 200 OK\r\nContent-Length:  4\t \r\nConnection: close\r\n\r\nokay",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding:  chunked\t\r\nConnection: close\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
        ];
        for reply in replies {
            let (mut sock, _) = listener.accept().unwrap();
            accepts_srv.fetch_add(1, Ordering::SeqCst);
            headers(&mut sock);
            sock.write_all(reply).unwrap();
        }
    });

    let (grant, executor, origin, ledger) = setup(&url);

    // HEAD 200 with TE+CL
    let head_task = Task::HttpStart {
        method: "HEAD".into(),
        url: url.clone(),
        headers: Vec::new(),
        body_handle: None,
        stream_body: false,
        follow_redirects: false,
        timeout_ms: Some(2000),
        origin_grant: Some(origin),
    };
    let r_head = execute(&executor, head_task, &ledger).unwrap();
    assert_eq!(r_head.value["status"], 200);
    let _ = executor.close(handle(&r_head).0);

    // GET 204 with TE+CL (must dial a fresh socket because HEAD was not pooled)
    let r_204 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(r_204.value["status"], 204);
    let _ = executor.close(handle(&r_204).0);

    // GET 304 with TE+CL (must dial a fresh socket)
    let r_304 = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(r_304.value["status"], 304);
    let _ = executor.close(handle(&r_304).0);

    // GET 200 with identical duplicate Content-Length (must not pool)
    let r_dup = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r_dup), &ledger), b"hello");

    // GET 200 with identical comma-separated Content-Length (must dial fresh socket and not pool)
    let r_comma = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r_comma), &ledger), b"world");

    // GET 200 with OWS-padded Content-Length
    let r_ows_cl = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r_ows_cl), &ledger), b"okay");

    // GET 200 with OWS-padded Transfer-Encoding: chunked
    let r_ows_te = execute(&executor, start(&url, origin, false, false), &ledger).unwrap();
    assert_eq!(read_all(&executor, handle(&r_ows_te), &ledger), b"hi");

    // Every single response above either disabled pooling or sent Connection: close -> 7 accepts.
    assert_eq!(accepts.load(Ordering::SeqCst), 7);
    executor.stop();
    drop(grant);
    thread.join().unwrap();
    assert_eq!(ledger.used(None, Resource::Http), 0);

    // 2. Request/response-smuggling vectors MUST remain strictly rejected with InvalidArgument.
    let smuggling_cases: &[(&str, &[u8])] = &[
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n0\r\n\r\n",
        ),
        (
            "GET",
            b"HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\nContent-Range: bytes 0-4/5\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5, 6\r\n\r\nhello",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nContent-Length: 05\r\nContent-Length: 5\r\n\r\nhello",
        ),
        (
            "HEAD",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        ),
    ];
    let (bad_url, bad_rx, bad_th) = server(smuggling_cases.iter().map(|(_, resp)| *resp).collect());
    let (bad_grant, bad_exec, bad_origin, bad_ledger) = setup(&bad_url);
    for (method, _) in smuggling_cases {
        let task = Task::HttpStart {
            method: (*method).into(),
            url: bad_url.clone(),
            headers: Vec::new(),
            body_handle: None,
            stream_body: false,
            follow_redirects: false,
            timeout_ms: Some(2000),
            origin_grant: Some(bad_origin),
        };
        assert_eq!(
            execute(&bad_exec, task, &bad_ledger).err(),
            Some(ErrorCode::InvalidArgument),
            "smuggling case ({method}) must be rejected"
        );
        bad_rx.recv().unwrap();
    }
    bad_exec.stop();
    drop(bad_grant);
    bad_th.join().unwrap();
    assert_eq!(bad_ledger.used(None, Resource::Http), 0);
}

mod selection {
    use super::*;
    use iris_api::v2::CHUNK_LIMIT;
    use std::io::{BufRead, BufReader};

    fn scoped(ledger: &Ledger) -> TaskContext {
        TaskContext {
            window: Some(Id(9)),
            ..context(ledger)
        }
    }

    struct Upload {
        executor: NetworkExecutor,
        ledger: Ledger,
        handle: Id,
        url: url::Url,
        receiver: TcpStream,
        grant: NetworkGrant,
    }

    fn upload(method: &str, follow: bool) -> Upload {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/files/put?a=1", listener.local_addr().unwrap());
        let (grant, _, origin, ledger) = setup(&url);
        let executor =
            NetworkExecutor::new_control(grant.clone(), ledger.clone(), BTreeSet::new()).unwrap();
        let request = Task::HttpStart {
            method: method.to_owned(),
            url: url.clone(),
            headers: Vec::new(),
            body_handle: None,
            stream_body: true,
            follow_redirects: follow,
            timeout_ms: Some(4000),
            origin_grant: Some(origin),
        };
        let opened = run(executor
            .prepare(request, &BTreeMap::new(), scoped(&ledger))
            .unwrap())
        .unwrap();
        let handle = handle(&opened);
        let (mut receiver, _) = listener.accept().unwrap();
        let head = headers(&mut receiver);
        assert!(head.starts_with(&format!("{method} /files/put?a=1 HTTP/1.1")));
        assert!(head.contains("Transfer-Encoding: chunked\r\n"));
        Upload {
            executor,
            ledger,
            handle,
            url: url.parse().unwrap(),
            receiver,
            grant,
        }
    }

    fn assert_closed_without_body(test: &mut Upload) {
        assert_eq!(test.ledger.used(None, Resource::ControlHttp), 0);
        assert_eq!(
            test.executor.close(test.handle.0),
            Err(ErrorCode::StaleHandle)
        );
        let mut byte = [0u8; 1];
        match test.receiver.read(&mut byte) {
            Ok(0) => {}
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
            result => panic!("expected closed stream, got {result:?}"),
        }
    }

    #[test]
    fn only_approved_stream_destination_and_method_receive_selection_bytes() {
        for (method, follow, change) in [
            ("POST", true, 0),
            ("DELETE", false, 0),
            ("GET", false, 0),
            ("POST", false, 1),
            ("PATCH", false, 2),
            ("PUT", false, 3),
        ] {
            let mut test = upload(method, follow);
            let mut approved = test.url.clone();
            match change {
                1 => approved.set_path("/files/other"),
                2 => approved.set_query(Some("a=2")),
                3 => approved.set_host(Some("localhost")).unwrap(),
                _ => {}
            }
            let snapshot = Snapshot::for_test(approved, b"private".to_vec());
            let op = test
                .executor
                .write_selection(test.handle, snapshot, true, scoped(&test.ledger))
                .unwrap();
            assert!(matches!(run(op), Err(ErrorCode::Denied)));
            assert_closed_without_body(&mut test);
        }
    }

    #[test]
    fn denied_contexts_cannot_claim_the_control_handle() {
        let mut test = upload("POST", false);
        let snapshot = Snapshot::for_test(test.url.clone(), b"private".to_vec());
        // ControlServices creates a separate network executor per window,
        // even when those windows share an installation and a network grant.
        let other_window =
            NetworkExecutor::new_control(test.grant.clone(), test.ledger.clone(), BTreeSet::new())
                .unwrap();
        assert!(matches!(
            other_window.write_selection(
                test.handle,
                snapshot.clone(),
                true,
                TaskContext {
                    window: Some(Id(10)),
                    ..scoped(&test.ledger)
                },
            ),
            Err(ErrorCode::StaleHandle)
        ));
        for task in [
            context(&test.ledger),
            TaskContext {
                role: Role::Stream,
                ..scoped(&test.ledger)
            },
            TaskContext {
                instance_id: Id(2),
                ..scoped(&test.ledger)
            },
        ] {
            assert!(
                test.executor
                    .write_selection(test.handle, snapshot.clone(), true, task)
                    .is_err()
            );
        }
        test.executor.close(test.handle.0).unwrap();
        assert_closed_without_body(&mut test);
    }

    #[test]
    fn lost_completion_or_revocation_stops_multipart_before_suffix() {
        for acknowledge in [false, true] {
            let mut test = upload("POST", false);
            let snapshot = Snapshot::for_test(test.url.clone(), b"abc".to_vec());
            let op = test
                .executor
                .write_selection(test.handle, snapshot.clone(), false, scoped(&test.ledger))
                .unwrap();
            let mut partial = receive(op).unwrap();
            let mut body = [0; 8];
            test.receiver.read_exact(&mut body).unwrap();
            assert_eq!(&body, b"3\r\nabc\r\n");
            if acknowledge {
                partial.acknowledge();
                snapshot.cancel.cancel();
            }
            drop(partial);
            assert_closed_without_body(&mut test);
        }
    }

    #[test]
    fn revoking_in_flight_aborts_wait_for_response() {
        let mut test = upload("PUT", false);
        let snapshot = Snapshot::for_test(test.url.clone(), b"abc".to_vec());
        let op = test
            .executor
            .write_selection(test.handle, snapshot.clone(), true, scoped(&test.ledger))
            .unwrap();
        let worker = std::thread::spawn(move || run(op).map(|_| ()));
        let mut body = [0; 13];
        test.receiver.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"3\r\nabc\r\n0\r\n\r\n");
        snapshot.cancel.cancel();
        assert_eq!(worker.join().unwrap(), Err(ErrorCode::Cancelled));
        assert_closed_without_body(&mut test);
    }

    #[test]
    fn abort_before_start_or_during_queueing_releases_socket_and_budget() {
        for reason in 0..4 {
            let mut test = upload("PATCH", false);
            let snapshot = Snapshot::for_test(test.url.clone(), b"private".to_vec());
            if reason == 0 {
                snapshot.cancel.cancel();
            }
            let prepared = test.executor.write_selection(
                test.handle,
                snapshot.clone(),
                true,
                scoped(&test.ledger),
            );
            match reason {
                0 => assert!(matches!(prepared, Err(ErrorCode::Cancelled))),
                1 => drop(prepared.unwrap()),
                2 => {
                    snapshot.cancel.cancel();
                    assert!(run(prepared.unwrap()).is_err());
                }
                _ => {
                    test.grant.revoke();
                    assert!(run(prepared.unwrap()).is_err());
                }
            }
            assert_closed_without_body(&mut test);
        }
    }

    #[test]
    fn upload_chunks_are_bounded_and_redirect_target_gets_no_connection() {
        let test = upload("PUT", false);
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let location = format!("http://{}/other", target.local_addr().unwrap());
        let snapshot = Snapshot::for_test(test.url.clone(), vec![45; CHUNK_LIMIT + 7]);
        let thread = std::thread::spawn(move || {
            let mut rx = BufReader::new(test.receiver);
            for len in [CHUNK_LIMIT, 7, 0] {
                let mut line = String::new();
                rx.read_line(&mut line).unwrap();
                assert_eq!(line, format!("{len:x}\r\n"));
                let mut data = vec![0; len + 2];
                rx.read_exact(&mut data).unwrap();
                assert!(data[..len].iter().all(|b| *b == 45));
                assert_eq!(&data[len..], b"\r\n");
            }
            write!(rx.get_mut(), "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let out = run(test
            .executor
            .write_selection(test.handle, snapshot, true, scoped(&test.ledger))
            .unwrap())
        .unwrap();
        assert_eq!(out.value["status"], 307);
        assert_eq!(out.value["written"], (CHUNK_LIMIT + 7).to_string());
        test.executor.close(test.handle.0).unwrap();
        thread.join().unwrap();
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn multipart_can_finish_with_guest_suffix_and_expose_411_without_retry() {
        let test = upload("POST", false);
        let snapshot = Snapshot::for_test(test.url.clone(), b"abc".to_vec());
        let thread = std::thread::spawn(move || {
            let mut stream = test.receiver;
            let expected = b"3\r\nabc\r\n2\r\n--\r\n0\r\n\r\n";
            let mut data = [0; 20];
            stream.read_exact(&mut data).unwrap();
            assert_eq!(&data, expected);
            stream
                .write_all(b"HTTP/1.1 411 Length Required\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let first = run(test
            .executor
            .write_selection(test.handle, snapshot, false, scoped(&test.ledger))
            .unwrap())
        .unwrap();
        assert_eq!(first.value["state"], "upload");
        drop(first);
        let suffix = Blob::new(&test.ledger, "http-tests", b"--".to_vec()).unwrap();
        let finish = Task::HttpWrite {
            handle: test.handle,
            blob: Id(8),
            finish: true,
        };
        let result = run(test
            .executor
            .prepare(
                finish,
                &BTreeMap::from([(8, Arc::new(suffix))]),
                scoped(&test.ledger),
            )
            .unwrap())
        .unwrap();
        assert_eq!(result.value["status"], 411);
        test.executor.close(test.handle.0).unwrap();
        thread.join().unwrap();
    }
}
