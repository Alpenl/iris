//! Exercise both sides using the distributed manifests and the real local
//! installer. No Wasm is executed and no network or existing profile is used.
use super::delivery::Dispatch;
use super::*;
use crate::{
    ProfileMode,
    install::{InstallError, InstallStore, ReleaseVerifier, VerifiedRelease, VerifiedSource},
};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

struct Fixture {
    root: PathBuf,
    release: VerifiedRelease,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl ReleaseVerifier for Fixture {
    fn verify(&self, id: &str, v: &str) -> Result<VerifiedRelease, InstallError> {
        if id != self.release.plugin_id || v != self.release.version {
            return Err(InstallError::Untrusted);
        }
        Ok(self.release.clone())
    }
}

fn install(index: &mut ManifestIndex) -> (Fixture, InstallStore, Registration) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "iris-study-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    let root = path.canonicalize().unwrap();
    fs::create_dir(root.join("store")).unwrap();
    let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in [
        ("plugin.json", STUDY),
        ("plugin.wasm", b"\0asm\x01\0\0\0".as_slice()),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let archive = root.join("study.irisplugin");
    fs::write(&archive, &bytes).unwrap();
    let fixture = Fixture {
        root,
        release: VerifiedRelease {
            source: VerifiedSource {
                publisher: "test".into(),
                repository: "iris-plugins/study".into(),
                official: false,
            },
            plugin_id: "example.study".into(),
            version: "0.0.1".into(),
            sha256: ring::digest::digest(&ring::digest::SHA256, &bytes)
                .as_ref()
                .try_into()
                .unwrap(),
            valid_until: SystemTime::now() + Duration::from_secs(60),
        },
    };
    let approved = store.review(&archive, &fixture).unwrap();
    let package = store.install(approved, &fixture).unwrap();
    let registration = index.register_installed(&package).unwrap();
    (fixture, store, registration)
}

#[test]
fn receiver_loss_after_handoff_is_unknown_and_late_success_cannot_replay_the_request() {
    let mut index = ManifestIndex::default();
    let sender = index
        .register(include_bytes!(
            "../../../../../examples/plugins/minutes/plugin.json"
        ))
        .unwrap();
    let (fixture, store, receiver) = install(&mut index);
    let mut sender_session = Session::enabled(sender.clone(), SCOPE);
    let mut receiver_session = Session::enabled(receiver.clone(), SCOPE);
    let mut from = setup(&index, &sender, &mut sender_session, 1);
    let mut to = setup(&index, &receiver, &mut receiver_session, 2);
    to.access = Access::local(
        Capability::UiDockPanel,
        Requester::Plugin(from.instance),
        17,
        9,
    );
    to.session
        .grant(&index, Requester::User, to.access, later())
        .unwrap();
    let grant = to.session.bind(&index, to.access).unwrap();
    // A service invocation cannot manufacture another user click.
    assert!(Invocation::begin(&mut to, &grant, later()).is_err());
    let mut deliveries = Deliveries::default();
    let selected = store.selected(receiver.id()).unwrap().unwrap();
    for lost in [false, true] {
        let destination = Destination::plugin(&to, &selected, &store, &fixture, &grant).unwrap();
        let event = invoke(&mut from, Capability::UiSidebar);
        let cmd = HostCommand::DeliverText {
            request_id: Id(if lost { 22 } else { 21 }),
            dependency: "example.study".into(),
            text: "minutes".into(),
        };
        let review = deliveries.request(&from, event, cmd, destination).unwrap();
        let id = review.id;
        let Dispatch::Sent = deliveries
            .dispatch(
                id,
                &mut from,
                &mut to,
                &store,
                &fixture,
                |reg, call, message| {
                    assert_eq!(*reg, receiver);
                    assert!(!call.cancel_token().is_cancelled());
                    let HostEvent::ReceiveText {
                        delivery_id,
                        sender,
                        contract,
                        text,
                    } = message
                    else {
                        panic!()
                    };
                    assert_eq!(delivery_id, id);
                    assert_eq!(sender, "example.minutes");
                    assert_eq!(contract.id, "notes.append");
                    assert_eq!(contract.version, 1);
                    assert_eq!(text, "minutes");
                    true
                },
            )
            .unwrap()
        else {
            panic!()
        };
        assert!(matches!(
            deliveries.dispatch(id, &mut from, &mut to, &store, &fixture, |_, _, _| panic!()),
            Err(ErrorCode::StaleHandle)
        ));
        let ack = HostCommand::ResolveDelivery {
            delivery_id: id,
            outcome: Outcome::Completed,
        };
        if lost {
            to.session.disable();
            assert_eq!(
                deliveries.reconcile(&from, Some(&to)).unwrap().outcome,
                Outcome::Unknown
            );
            assert!(deliveries.reconcile(&from, None).is_none());
        } else {
            assert_eq!(
                deliveries.resolve(&mut to, &ack).unwrap().outcome,
                Outcome::Completed
            );
        }
        assert!(deliveries.resolve(&mut to, &ack).is_err());
    }
}
