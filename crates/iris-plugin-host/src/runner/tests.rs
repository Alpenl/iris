//! The fixture signs a temporary synthetic archive, installs it through
//! the normal store, and executes its real v2 exports under Pulley.
use super::*;
use crate::{ProfileMode, catalog::LocalApproval, wasm::test_module};
use iris_base::text::hex_encode;
use ring::{
    digest::{SHA256, digest},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};
use zip::{ZipWriter, write::SimpleFileOptions};

mod comparison;
mod overlay;
mod panel;
mod viewer;

const ID: &str = "demo.notifications";
const WINDOW: Scope = Scope::normal(1, 2, 3, 4);
const SIBLING: Scope = Scope::normal(1, 8, 3, 4);
const TOAST: &[u8] = br#"{"ok":[{"command":"show_toast","message":"Ready"}]}"#;
const META: &[u8] = br#"{
    "id":"demo.notifications","name":"Preview","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["notifications"],
    "commands":[{"id":"demo.show","title":"Show"}]
}"#;

fn access() -> Access {
    Access::local(Capability::Notifications, Requester::User, 9, 1)
}

struct Fixture {
    root: PathBuf,
    installation: Installation,
    index: ManifestIndex,
    owner: Registration,
}

impl Fixture {
    fn install(module: Vec<u8>) -> Self {
        Self::with_manifest(module, META)
    }

    fn with_manifest(module: Vec<u8>, manifest: &[u8]) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "iris-runner-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::create_dir(root.join("store")).unwrap();
        let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
        assert!(store.selections().unwrap().is_empty());
        let trust = LocalTrust::default();
        let package = Self::install_to(&root, &store, &trust, ID, &module, manifest);
        let mut index = ManifestIndex::default();
        let owner = index.register_installed(&package).unwrap();
        let selection = store.selected(ID).unwrap().unwrap();
        Self {
            root,
            installation: (store, selection, trust),
            index,
            owner,
        }
    }

    fn install_to(
        root: &std::path::Path,
        store: &InstallStore,
        trust: &LocalTrust,
        id: &str,
        module: &[u8],
        manifest: &[u8],
    ) -> crate::install::InstalledPackage {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in [("plugin.json", manifest), ("plugin.wasm", module)] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        let archive = zip.finish().unwrap().into_inner();
        let sha = digest(&SHA256, &archive);
        let name = format!("{id}-v0.0.1.irisplugin");
        let path = root.join(&name);
        fs::write(&path, archive).unwrap();
        let sums = format!("{}  {name}\n", hex_encode(sha.as_ref())).into_bytes();
        let key = Ed25519KeyPair::from_seed_unchecked(&[43; 32]).unwrap();
        let now = SystemTime::now();
        trust
            .approve(
                LocalApproval {
                    public_key: key.public_key().as_ref().try_into().unwrap(),
                    repository: "demo/notifications".into(),
                    plugin_id: id.into(),
                    version: "0.0.1".into(),
                    sha256: sha.as_ref().try_into().unwrap(),
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(60),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback: false,
                },
                &sums,
                key.sign(&sums).as_ref(),
            )
            .unwrap();
        store
            .install(store.review(&path, trust).unwrap(), trust)
            .unwrap()
    }

    fn session(&self, scope: Scope) -> (Session, Binding) {
        let mut session = Session::enabled(self.owner.clone(), scope);
        session
            .grant(
                &self.index,
                Requester::User,
                access(),
                Instant::now() + Duration::from_secs(120),
            )
            .unwrap();
        let grant = session.bind(&self.index, access()).unwrap();
        (session, grant)
    }

    fn request<'a>(&'a self, binding: &'a Binding, scope: Scope) -> Command<'a> {
        Command {
            owner: &self.owner,
            id: "demo.show",
            binding,
            scope,
            access: access(),
            deadline: Instant::now() + MAX_TIME,
            mode: Mode::PreviewNotifications,
        }
    }

    fn send(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        binding: &Binding,
        scope: Scope,
    ) -> Result<Pending, ErrorCode> {
        runner.submit(
            &self.index,
            session,
            self.installation.clone(),
            self.request(binding, scope),
        )
    }

    fn finish(
        &self,
        result: Ready,
        session: &mut Session,
        scope: Scope,
    ) -> Result<String, ErrorCode> {
        result.finish(
            &self.index,
            session,
            &self.installation.1,
            scope,
            access(),
            |commands| {
                let [HostCommand::ShowToast { message }] = commands else {
                    panic!("unexpected commands")
                };
                message.clone()
            },
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn wait(mut pending: Pending) -> Receipt {
    let result = pending.recv.recv_blocking().unwrap();
    pending.received = true;
    result
}

// Wait for a real reply to be in the mailbox before changing the selection.
// Poll the same public receive future as GPUI, before any call to finish.
fn receive_after(pending: Pending, change: impl FnOnce()) -> Receipt {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    eventually(|| !pending.recv.is_empty());
    change();
    let mut poll = Context::from_waker(Waker::noop());
    let Poll::Ready(reply) = pin!(pending.recv()).poll(&mut poll) else {
        panic!("a buffered reply must not wait for another worker")
    };
    reply
}

fn eventually(mut condition: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < until, "runner failed to make progress");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

#[test]
fn a_slow_notification_consumer_cannot_accept_replaced_or_closed_work() {
    let fixture = Fixture::install(test_module(TOAST));
    let (mut session, grant) = fixture.session(WINDOW);
    let mut runner = Runner::default();
    let sent = fixture
        .send(&mut runner, &mut session, &grant, WINDOW)
        .unwrap();
    let reply = receive_after(sent, || session.reload(WINDOW));
    assert!(matches!(reply, Err(ErrorCode::Cancelled)));

    let (mut other, binding) = fixture.session(SIBLING);
    let current = fixture
        .send(&mut runner, &mut other, &binding, SIBLING)
        .unwrap();
    let ready = receive_after(current, || {}).unwrap();
    assert_eq!(
        fixture.finish(ready, &mut other, SIBLING),
        Ok("Ready".into())
    );
    let sent = fixture
        .send(&mut runner, &mut other, &binding, SIBLING)
        .unwrap();
    let reply = receive_after(sent, || runner.shutdown().unwrap());
    assert!(matches!(reply, Err(ErrorCode::Cancelled)));
}

#[test]
fn a_buffered_receipt_is_not_an_approval_after_release_revocation() {
    let fixture = Fixture::install(test_module(TOAST));
    let (mut session, grant) = fixture.session(WINDOW);
    let mut runner = Runner::default();
    let sent = fixture
        .send(&mut runner, &mut session, &grant, WINDOW)
        .unwrap();
    let cancel = sent.cancel_token();
    let reply = receive_after(sent, || fixture.installation.2.revoke_version(ID, "0.0.1"));
    assert!(matches!(reply, Err(ErrorCode::Denied)));
    assert!(cancel.is_cancelled());
    runner.shutdown().unwrap();
}

#[test]
fn a_hundred_verified_archives_scan_without_starting_their_guests() {
    let mut runner = Runner::default();
    let mut fixture = Fixture::install(test_module(TOAST));
    let (store, _, trust) = &fixture.installation;
    // Instantiation would immediately trap, even before an event callback.
    let dormant = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func $init unreachable) (start $init)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
    )
    .unwrap();
    for n in 1..100 {
        let id = format!("demo.sleep{n}");
        let manifest = std::str::from_utf8(META).unwrap().replace(ID, &id);
        Fixture::install_to(
            &fixture.root,
            store,
            trust,
            &id,
            &dormant,
            manifest.as_bytes(),
        );
    }
    fixture.index = ManifestIndex::default();
    let records = store.selections().unwrap();
    assert_eq!(records.len(), 100);
    for selected in records {
        let package = store.current(selected.id(), trust).unwrap().unwrap();
        assert!(package.matches_selection(&selected));
        let declaration = package.into_declaration();
        let owner = declaration.register(&mut fixture.index, trust).unwrap();
        if owner.id() == ID {
            fixture.owner = owner;
        }
    }
    assert_eq!(fixture.index.declarations().len(), 100);
    let (mut session, binding) = fixture.session(WINDOW);
    assert!(runner.lanes.is_empty());
    assert!(!session.is_active());
    let pending = fixture
        .send(&mut runner, &mut session, &binding, WINDOW)
        .unwrap();
    let ready = wait(pending).unwrap();
    assert_eq!(
        fixture.finish(ready, &mut session, WINDOW),
        Ok("Ready".into())
    );
    assert_eq!(runner.lanes.len(), 1);
    let pending = fixture
        .send(&mut runner, &mut session, &binding, WINDOW)
        .unwrap();
    let io = pending.cancel_token().child().unwrap();
    let late = wait(pending).unwrap();
    assert!(!io.is_cancelled());
    runner.shutdown().unwrap();
    assert!(io.is_cancelled());
    assert!(!session.is_active());
    assert!(fixture.finish(late, &mut session, WINDOW).is_err());
}

#[test]
fn authorization_precedes_activation_and_late_results_do_not_cross_windows() {
    let fixture = Fixture::install(test_module(TOAST));
    let (mut first, grant) = fixture.session(WINDOW);
    let (mut other, second) = fixture.session(SIBLING);
    let mut runner = Runner::default();
    assert!(runner.lanes.is_empty());
    let mut request = fixture.request(&grant, WINDOW);
    request.deadline = Instant::now();
    assert!(matches!(
        runner.submit(
            &fixture.index,
            &mut first,
            fixture.installation.clone(),
            request
        ),
        Err(ErrorCode::Timeout)
    ));
    assert!(
        fixture
            .send(&mut runner, &mut first, &second, WINDOW)
            .is_err()
    );
    assert!(
        fixture
            .send(&mut runner, &mut first, &grant, SIBLING)
            .is_err()
    );
    for scope in [Scope::Private, Scope::Safe] {
        assert!(matches!(
            fixture.send(&mut runner, &mut first, &grant, scope),
            Err(ErrorCode::Denied)
        ));
    }
    let mut unapproved = fixture.installation.clone();
    unapproved.2 = LocalTrust::default();
    assert!(matches!(
        runner.submit(
            &fixture.index,
            &mut first,
            unapproved,
            fixture.request(&grant, WINDOW)
        ),
        Err(ErrorCode::Denied)
    ));
    for source in [
        Requester::Page,
        Requester::Plugin(5),
        Requester::Workflow(2),
    ] {
        assert!(!Runner::supports(
            Mode::PreviewNotifications,
            Access::local(Capability::Notifications, source, 9, 1)
        ));
    }
    assert!(runner.lanes.is_empty() && !first.is_active());
    let a = wait(
        fixture
            .send(&mut runner, &mut first, &grant, WINDOW)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        fixture.finish(a, &mut other, SIBLING),
        Err(ErrorCode::StaleHandle)
    );
    let late = wait(
        fixture
            .send(&mut runner, &mut first, &grant, WINDOW)
            .unwrap(),
    )
    .unwrap();
    first.reload(WINDOW);
    assert_eq!(
        fixture.finish(late, &mut first, WINDOW),
        Err(ErrorCode::StaleHandle)
    );
    let good = wait(
        fixture
            .send(&mut runner, &mut other, &second, SIBLING)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        fixture.finish(good, &mut other, SIBLING),
        Ok("Ready".into())
    );
    let stale = wait(
        fixture
            .send(&mut runner, &mut other, &second, SIBLING)
            .unwrap(),
    )
    .unwrap();
    fixture.installation.2.revoke_version(ID, "0.0.1");
    assert_eq!(
        fixture.finish(stale, &mut other, SIBLING),
        Err(ErrorCode::Denied)
    );
    assert!(
        fixture
            .send(&mut runner, &mut other, &second, SIBLING)
            .is_err()
    );
    runner.shutdown().unwrap();
}

#[test]
fn unread_replies_count_towards_the_quota_and_cancellation_is_local() {
    let fixture = Fixture::install(test_module(TOAST));
    let (mut session, binding) = fixture.session(WINDOW);
    let mut runner = Runner::default();
    let mut requests = (0..CAPACITY)
        .map(|_| {
            fixture
                .send(&mut runner, &mut session, &binding, WINDOW)
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(runner.lanes.len(), 1);
    assert!(matches!(
        fixture.send(&mut runner, &mut session, &binding, WINDOW),
        Err(ErrorCode::Backpressure)
    ));
    let first = requests.remove(0);
    first.cancel_token().cancel();
    let cancelled = wait(first).and_then(|reply| fixture.finish(reply, &mut session, WINDOW));
    assert_eq!(cancelled, Err(ErrorCode::Cancelled));
    for request in requests {
        let ready = wait(request).unwrap();
        assert_eq!(
            fixture.finish(ready, &mut session, WINDOW),
            Ok("Ready".into())
        );
    }
    let last = fixture
        .send(&mut runner, &mut session, &binding, WINDOW)
        .unwrap();
    let late = wait(last).unwrap();
    session.revoke(Capability::Notifications);
    assert!(fixture.finish(late, &mut session, WINDOW).is_err());
    runner.shutdown().unwrap();
}

#[test]
fn matching_manifests_cannot_swap_archives_store_owners_or_registration_paths() {
    let first = Fixture::install(test_module(TOAST));
    let same = Fixture::install(test_module(TOAST));
    let changed = Fixture::install(test_module(
        br#"{"ok":[{"command":"show_toast","message":"Changed"}]}"#,
    ));
    let mut runner = Runner::default();
    let (mut current, binding) = first.session(WINDOW);
    let (store, selection, trust) = &first.installation;
    let package = store.current(ID, trust).unwrap().unwrap();
    assert!(package.matches_registration(&first.owner));
    assert!(!package.matches_registration(&same.owner));
    assert!(!package.matches_registration(&changed.owner));
    assert_ne!(selection.sha256(), changed.installation.1.sha256());
    for installation in [
        same.installation.clone(),
        changed.installation.clone(),
        (
            same.installation.0.clone(),
            selection.clone(),
            trust.clone(),
        ),
    ] {
        let attempted = runner.submit(
            &first.index,
            &mut current,
            installation,
            first.request(&binding, WINDOW),
        );
        assert!(matches!(attempted, Err(ErrorCode::StaleHandle)));
    }
    let mut raw = ManifestIndex::default();
    let declaration = raw.register(META).unwrap();
    let mut session = Session::enabled(declaration.clone(), WINDOW);
    session
        .grant(&raw, Requester::User, access(), Instant::now() + MAX_TIME)
        .unwrap();
    let raw_grant = session.bind(&raw, access()).unwrap();
    let command = Command {
        owner: &declaration,
        ..first.request(&raw_grant, WINDOW)
    };
    assert!(matches!(
        runner.submit(&raw, &mut session, first.installation.clone(), command),
        Err(ErrorCode::StaleHandle)
    ));
    assert!(!package.matches_registration(&declaration));
    assert!(runner.lanes.is_empty());

    let mut scanned = ManifestIndex::default();
    let owner = package
        .into_declaration()
        .register(&mut scanned, trust)
        .unwrap();
    assert!(selection.matches_registration(&owner));
    let mut scoped = Session::enabled(owner.clone(), WINDOW);
    scoped
        .grant(
            &scanned,
            Requester::User,
            access(),
            Instant::now() + MAX_TIME,
        )
        .unwrap();
    let approved = scoped.bind(&scanned, access()).unwrap();
    let command = Command {
        owner: &owner,
        ..first.request(&approved, WINDOW)
    };
    let ready = wait(
        runner
            .submit(&scanned, &mut scoped, first.installation.clone(), command)
            .unwrap(),
    )
    .unwrap();
    store.set_selection_pinned(selection, true).unwrap();
    let later = store.selected(ID).unwrap().unwrap();
    assert!(!later.matches_registration(&owner));
    assert_eq!(
        ready.finish(&scanned, &mut scoped, &later, WINDOW, access(), |_| panic!(
            "stale source"
        )),
        Err(ErrorCode::StaleHandle)
    );
    runner.shutdown().unwrap();
}

#[test]
fn changing_the_bytes_after_review_does_not_execute_a_same_version_archive() {
    let first = Fixture::install(test_module(TOAST));
    let other = Fixture::install(test_module(br#"{"ok":[]}"#));
    let path = first
        .root
        .join("store")
        .join(hex_encode(&first.installation.1.sha256()))
        .join("package.irisplugin");
    let replacement = other
        .installation
        .0
        .current(ID, &other.installation.2)
        .unwrap()
        .unwrap();
    fs::write(&path, replacement.archive_bytes()).unwrap();
    let mut runner = Runner::default();
    let (mut session, grant) = first.session(WINDOW);
    let pending = first
        .send(&mut runner, &mut session, &grant, WINDOW)
        .unwrap();
    assert!(matches!(
        wait(pending),
        Err(ErrorCode::Denied | ErrorCode::StaleHandle)
    ));
    runner.shutdown().unwrap();
}

#[test]
fn a_nonreturning_guest_is_stopped_without_cancelling_another_window() {
    let module = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64)
          loop br 0 end i64.const 0))"#,
    )
    .unwrap();
    let slow = Fixture::install(module);
    let neighbor = Fixture::install(test_module(TOAST));
    let mut runner = Runner::default();
    let (mut source, root) = slow.session(WINDOW);
    let (mut other, second) = neighbor.session(SIBLING);
    let stalled = slow.send(&mut runner, &mut source, &root, WINDOW).unwrap();
    let next = neighbor
        .send(&mut runner, &mut other, &second, SIBLING)
        .unwrap();
    let reply = wait(next).unwrap();
    assert_eq!(
        neighbor.finish(reply, &mut other, SIBLING),
        Ok("Ready".into())
    );
    let failure = wait(stalled).err().unwrap();
    assert!(matches!(
        failure,
        ErrorCode::QuotaExceeded | ErrorCode::Timeout
    ));
    if failure == ErrorCode::QuotaExceeded {
        assert!(!source.is_active());
    }
    let again = neighbor
        .send(&mut runner, &mut other, &second, SIBLING)
        .unwrap();
    assert_eq!(
        neighbor.finish(wait(again).unwrap(), &mut other, SIBLING),
        Ok("Ready".into())
    );
    runner.shutdown().unwrap();
    assert!(!other.is_active());
}

#[test]
fn early_rejected_ready_finish_releases_pending_session_slot() {
    let fx = Fixture::install(test_module(TOAST));
    let other = Fixture::install(test_module(TOAST));
    let mut runner = Runner::default();
    let (mut session, grant) = fx.session(WINDOW);

    // Reject 40 consecutive receipts against a mismatched SelectedRelease (> COMMAND_LIMIT = 32)
    // to prove `Ready::finish` immediately cancels the pending `Call` on `session`.
    for _ in 0..40 {
        let ready = wait(fx.send(&mut runner, &mut session, &grant, WINDOW).unwrap()).unwrap();
        let err = ready.finish(
            &fx.index,
            &mut session,
            &other.installation.1,
            WINDOW,
            grant.access(),
            |_| (),
        );
        assert_eq!(err, Err(ErrorCode::StaleHandle));
    }
    let valid = wait(fx.send(&mut runner, &mut session, &grant, WINDOW).unwrap()).unwrap();
    assert_eq!(fx.finish(valid, &mut session, WINDOW), Ok("Ready".into()));
    runner.shutdown().unwrap();
}
