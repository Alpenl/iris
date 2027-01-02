use super::*;
use std::{
    fs,
    process::{Child, Command, Stdio},
};

const CASE: &str = "IRIS_TEST_WIN_OPEN_CASE";
const BODY: &[u8] = r"\\?\C:\synthetic\中文 clip.mp4".as_bytes();

fn sender_process(case: &str) {
    let root = std::env::current_dir().unwrap();
    let mut endpoint = Endpoint::new(&root, false).unwrap();
    match case {
        "ok" => endpoint.send(BODY).unwrap(),
        "scope" | "identity" | "refuse" | "closed" => {
            if case == "scope" {
                endpoint.scope[32] ^= 1;
            }
            if case == "identity" {
                endpoint.owner.logon ^= 1;
            }
            assert!(endpoint.send(BODY).is_err());
        }
        "legacy" | "oversized" | "duplicate" | "replay" => {
            let file = endpoint.connect().unwrap();
            let (mut link, ticket) = endpoint.begin(&file).unwrap();
            let mut frame = ticket.to_vec();
            match case {
                "legacy" => frame.fill(0),
                "oversized" => frame.extend_from_slice(&u32::MAX.to_le_bytes()),
                "duplicate" => {
                    frame.extend_from_slice(&(BODY.len() as u32).to_le_bytes());
                    frame.extend_from_slice(BODY);
                    frame.extend_from_within(..);
                }
                "replay" => {
                    io::stdin().read_exact(&mut frame).unwrap();
                    assert_ne!(frame, ticket);
                }
                _ => unreachable!(),
            }
            link.write(&frame).unwrap();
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
            "{module}::forwarding_obeys_the_windows_session_boundary"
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

fn receive<'a>(listener: &'a Listener, stop: &CancelToken) -> io::Result<(Vec<u8>, Reply<'a>)> {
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
fn forwarding_obeys_the_windows_session_boundary() {
    if let Ok(case) = std::env::var(CASE) {
        return sender_process(&case);
    }
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("iris-win-fwd-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    if Identity::current().unwrap().session == 0 {
        // A service runner cannot supply evidence for interactive forwarding.
        assert!(
            matches!(Endpoint::new(&root, false), Err(error) if error.kind() == ErrorKind::PermissionDenied)
        );
        eprintln!(
            "Session 0 refusal checked. Rerun on an interactive desktop for the pipe exchange."
        );
        fs::remove_dir(root).unwrap();
        return;
    }
    assert!(writable(&root));
    let endpoint = || Endpoint::new(&root, false).unwrap();
    assert_ne!(endpoint().name, Endpoint::new(&root, true).unwrap().name);
    let listener = endpoint().listen().unwrap();
    assert!(endpoint().listen().is_err());
    let stop = CancelToken::new();
    let mut ok = sender(&root, "ok");
    let (bytes, ack) = receive(&listener, &stop).unwrap();
    assert_eq!(bytes, BODY);
    assert!(ack.expires() > Instant::now());
    assert!(ok.try_wait().unwrap().is_none());
    let old = ack.ticket;
    // A child may already have exited after consuming the server's ack.
    let _ = ack.acknowledge();
    assert!(ok.wait().unwrap().success());

    for case in [
        "scope",
        "identity",
        "legacy",
        "oversized",
        "duplicate",
        "replay",
    ] {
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

    for case in ["rejected", "expired", "shutdown"] {
        let mut child = sender(&root, "refuse");
        let (_, mut reply) = receive(&listener, &stop).unwrap();
        match case {
            "rejected" => drop(reply),
            "expired" => {
                reply.link.until = Instant::now();
                assert!(reply.acknowledge().is_err());
            }
            "shutdown" => {
                stop.cancel();
                assert!(!reply.live());
                assert!(reply.acknowledge().is_err());
            }
            _ => unreachable!(),
        }
        assert!(child.wait().unwrap().success(), "{case}");
    }
    assert!(matches!(receive(&listener, &stop), Err(e) if e.kind() == ErrorKind::Interrupted));
    drop(listener);
    assert!(sender(&root, "closed").wait().unwrap().success());
    drop(endpoint().listen().unwrap());
    fs::remove_dir(root).unwrap();
    eprintln!("Interactive session validated the two-process pipe exchange.");
}
