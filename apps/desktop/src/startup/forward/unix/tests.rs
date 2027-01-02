use super::super::files;
use super::*;
use iris_app::{LocalBatch, LocalInput};
use iris_base::rt::CancelToken;
use std::{
    os::unix::fs::DirBuilderExt,
    process::{Child, Command, Stdio},
};

const CASE: &str = "IRIS_TEST_OPEN_CASE";
const BODY: &[u8] = "/synthetic/中文 clip.mp4".as_bytes();

/// Run the same test executable again. The executable and kernel peer
/// credentials must both match, including on the sending side.
fn sender_process(case: &str) {
    let root = std::env::current_dir().unwrap();
    let endpoint = Endpoint::new(&root, if case == "scope" { 12 } else { 11 }).unwrap();
    match case {
        "ok" => {
            let batch = LocalBatch::route([LocalInput::File(root.join("中文 clip.wav"))]);
            endpoint.send(&files::encode(&batch).unwrap()).unwrap();
        }
        "scope" | "refuse" | "closed" => assert!(endpoint.send(BODY).is_err()),
        "replay" => {
            let (mut link, current) = endpoint.connect().unwrap();
            let mut old = Ticket::default();
            io::stdin().read_exact(&mut old).unwrap();
            assert_ne!(old, current);
            link.write(&old).unwrap();
            assert!(link.read(&mut old).is_err());
        }
        "legacy" => {
            let mut stream = peer::dial(&endpoint.name).unwrap();
            stream.set_nonblocking(false).unwrap();
            stream.write_all(b"OPEN-FILE-LEGACY").unwrap();
        }
        "duplicate" => {
            let (mut link, ticket) = endpoint.connect().unwrap();
            let mut frame = ticket.to_vec();
            frame.extend_from_slice(&(BODY.len() as u32).to_le_bytes());
            frame.extend_from_slice(BODY);
            frame.extend_from_within(..);
            link.write(&frame).unwrap();
            assert!(link.read(&mut Ticket::default()).is_err());
        }
        "oversized" => {
            let (mut link, ticket) = endpoint.connect().unwrap();
            link.write(&ticket).unwrap();
            link.write(&u32::MAX.to_le_bytes()).unwrap();
            assert!(link.read(&mut Ticket::default()).is_err());
        }
        _ => panic!("unknown synthetic case"),
    }
}

fn sender(root: &Path, case: &str) -> Child {
    let module = module_path!().split_once("::").unwrap().1;
    Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!(
            "{module}::one_open_requires_an_ack_and_an_old_ticket_never_opens_twice"
        ))
        .env(CASE, case)
        .current_dir(root)
        // Only the parent owns the libtest report. Keep child panics on stderr.
        .arg("--nocapture")
        .stdout(Stdio::null())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap()
}

fn receive(listener: &Listener, stop: &CancelToken) -> io::Result<(Vec<u8>, Reply)> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.receive(stop) {
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < until => {
                super::super::wait_for_io(stop, until)?;
            }
            result => return result,
        }
    }
}

#[test]
fn one_open_requires_an_ack_and_an_old_ticket_never_opens_twice() {
    if let Ok(case) = std::env::var(CASE) {
        return sender_process(&case);
    }
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("iris-fwd-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let endpoint = || Endpoint::new(&root, 11).unwrap();
    let listener = endpoint().listen().unwrap();
    let stop = CancelToken::new();
    let sample = root.join("中文 clip.wav");
    fs::write(&sample, b"RIFF").unwrap();
    let mut ok = sender(&root, "ok");
    let (bytes, ack) = receive(&listener, &stop).unwrap();
    assert_eq!(
        files::decode(&bytes).unwrap().playback(),
        Some(sample.as_path())
    );
    assert!(ok.try_wait().unwrap().is_none());
    let old = ack.ticket;
    ack.acknowledge().unwrap();
    assert!(ok.wait().unwrap().success());

    for case in ["scope", "legacy", "replay", "duplicate", "oversized"] {
        let mut child = sender(&root, case);
        if case == "replay" {
            child.stdin.take().unwrap().write_all(&old).unwrap();
        }
        assert!(
            matches!(receive(&listener, &stop), Err(e) if !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)),
            "{case}"
        );
        assert!(child.wait().unwrap().success(), "{case}");
    }

    let mut refused = sender(&root, "refuse");
    let (_, ack) = receive(&listener, &stop).unwrap();
    drop(ack);
    assert!(refused.wait().unwrap().success());
    let mut late = sender(&root, "refuse");
    let (_, mut ack) = receive(&listener, &stop).unwrap();
    ack.link.until = Instant::now();
    assert!(ack.acknowledge().is_err());
    assert!(late.wait().unwrap().success());
    stop.cancel();
    assert!(matches!(receive(&listener, &stop), Err(e) if e.kind() == ErrorKind::Interrupted));
    let name = endpoint().name;
    drop(listener);
    assert!(!name.exists());
    assert!(sender(&root, "closed").wait().unwrap().success());
    let listener = endpoint().listen().unwrap();
    fs::remove_file(&name).unwrap();
    fs::write(&name, b"not a listener").unwrap();
    drop(listener);
    assert!(endpoint().listen().is_err());
    assert_eq!(fs::read(&name).unwrap(), b"not a listener");
    fs::remove_file(name).unwrap();
    fs::remove_file(sample).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn unix_handshake_aborts_promptly_when_cancelled() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("iris-fwd-cancel-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let endpoint = Endpoint::new(&root, 13).unwrap();
    let listener = endpoint.listen().unwrap();
    let stop = CancelToken::new();

    // Connect a stalled local peer that reads the server challenge banner and
    // holds the socket open without echoing the ticket.
    let mut stalled = peer::dial(&listener.endpoint.name).unwrap();
    stalled.set_nonblocking(false).unwrap();
    stalled
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let cancel = stop.clone();
    let started = Instant::now();
    let (result, _stalled) = std::thread::scope(|s| {
        let peer_handle = s.spawn(move || {
            let mut banner = [0u8; 48];
            stalled.read_exact(&mut banner).unwrap();
            cancel.cancel();
            stalled
        });
        let result = listener.receive(&stop);
        let stalled = peer_handle.join().unwrap();
        (result, stalled)
    });
    let elapsed = started.elapsed();
    drop(_stalled);
    drop(listener);
    let _ = fs::remove_dir_all(&root);

    assert!(
        matches!(&result, Err(e) if e.kind() == ErrorKind::Interrupted)
            && elapsed < Duration::from_millis(300),
        "Unix handshake must abort promptly on CancelToken (result={:?}, elapsed={:?})",
        result.err().map(|e| e.kind()),
        elapsed
    );
}
