use super::*;
use crate::ui::plugins::{
    Filters, Grant, PluginCenter, Status,
    catalog::{Lease, Purpose},
    offline::available,
};
use iris_plugin_host::ProfileMode;
use iris_plugin_host::{
    grants::{Access, Requester, Scope as CallScope},
    runner,
};
use std::{fs, time::Instant};

mod learning;

fn fixture() -> (tempfile::TempDir, Profile) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    (dir, profile)
}

fn scope(profile: &Profile) -> Scope {
    (profile.id(), profile.session_id())
}

fn scan(center: &mut PluginCenter, profile: &Profile) {
    let request = center.scan_request(scope(profile)).unwrap();
    let result = request
        .open(profile.root().unwrap())
        .unwrap()
        .read(&CancelToken::new())
        .unwrap();
    center.reconcile(result);
}

fn source(profile: &Profile, trust: &LocalTrust) -> Result<Source> {
    Source::open(
        profile,
        scope(profile),
        None,
        trust.clone(),
        &CancelToken::new(),
    )
}

#[test]
fn installation_requires_the_current_profile_session_and_installed_view() {
    let (_dir, profile) = fixture();
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let key = scope(&profile);
    let before = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.installer(key, &before).is_none());
    scan(&mut center, &profile);
    let current = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(!available(false, &current));
    assert!(available(true, &current));
    let examples =
        PluginCenter::examples()
            .unwrap()
            .snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(!available(true, &examples));
    assert!(center.installer(key, &current).is_some());
    for other in [
        (0, key.1),
        (key.0, 0),
        (key.0 + 1, key.1),
        (key.0, key.1 + 1),
    ] {
        assert!(center.installer(other, &current).is_none());
        assert!(matches!(
            Source::open(
                &profile,
                other,
                None,
                LocalTrust::default(),
                &CancelToken::new()
            ),
            Err(InstallError::Stale)
        ));
    }
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        let restricted = center.snapshot(mode, Filters::default(), None);
        assert!(!available(true, &restricted));
        assert!(center.installer(key, &restricted).is_none());
    }
    let directory = center.project(
        ProfileMode::Normal,
        Filters::default(),
        None,
        Some([].into()),
    );
    assert!(center.installer(key, &directory).is_none());
    assert!(!available(true, &directory));
    center.edit(|_, _| ()).unwrap();
    assert!(center.installer(key, &current).is_none());
    assert!(!center.revoke_fixture(key, &current));
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        Source::open(&profile, key, None, LocalTrust::default(), &cancelled),
        Err(InstallError::Stale)
    ));
    assert!(!profile.root().unwrap().join("plugins").exists());
}

fn approval() -> serde_json::Value {
    serde_json::json!({
        "public_key": vec![0u8;32],
        "repository": "offline/review",
        "plugin_id": "example.review",
        "version": "0.0.2",
        "sha256": vec![1u8;32],
        "host_version": env!("CARGO_PKG_VERSION"),
        "approved_at": 100, "valid_until": 3700,
    })
}

#[test]
fn reject_unbounded_or_ambiguous_approval_data() {
    let bytes = serde_json::to_vec(&approval()).unwrap();
    let valid = Approval::decode(&bytes).unwrap();
    assert!(!valid.allow_rollback);
    for (key, bad) in [
        ("public_key", serde_json::json!([1, 2])),
        ("sha256", serde_json::json!(null)),
        ("allow_rollback", serde_json::json!(true)),
        ("valid_until", serde_json::json!(100)),
        ("valid_until", serde_json::json!(3701)),
        ("approved_at", serde_json::json!(3701)),
        ("host_version", serde_json::json!("other")),
    ] {
        let mut material = approval();
        material[key] = bad;
        assert!(Approval::decode(&serde_json::to_vec(&material).unwrap()).is_err());
    }
    let mut duplicate = bytes;
    duplicate.pop();
    duplicate.extend_from_slice(br#","version":"0.0.2"}"#);
    assert!(Approval::decode(&duplicate).is_err());
    let mut oversized = serde_json::to_vec(&approval()).unwrap();
    oversized.resize(APPROVAL_LIMIT + 1, b' ');
    assert!(Approval::decode(&oversized).is_err());
}

#[test]
fn a_release_cannot_supply_its_own_approval_or_replace_the_trust_directory() {
    let (dir, profile) = fixture();
    let release = dir.path().join("release");
    fs::create_dir(&release).unwrap();
    fs::write(
        release.join("approval.json"),
        serde_json::to_vec(&approval()).unwrap(),
    )
    .unwrap();
    let trust = LocalTrust::default();
    assert!(source(&profile, &trust).is_err());
    assert!(!profile.root().unwrap().join("plugins").exists());
    #[cfg(unix)]
    {
        let fake = dir.path().join("trust");
        std::os::unix::fs::symlink(&release, &fake).unwrap();
        assert!(matches!(
            source(&profile, &trust),
            Err(InstallError::UnsafePath)
        ));
        fs::remove_file(fake).unwrap();
    }
    fs::create_dir(dir.path().join("trust")).unwrap();
    assert!(
        source(&profile, &trust)
            .unwrap()
            .review(&CancelToken::new())
            .is_err()
    );
    assert!(trust.verify("example.review", "0.0.2").is_err());
}

/// The host-side wasm_fixture test emits a fresh key and detached signature.
/// Copy only its four bounded outputs into disposable profile storage.
fn signed_fixture(archive: (&str, usize)) -> (tempfile::TempDir, Profile) {
    let input =
        PathBuf::from(std::env::var_os("IRIS_WASM_FIXTURE_DIR").expect("run wasm_fixture first"));
    signed_fixture_at(&input, archive)
}

fn signed_fixture_at(input: &Path, archive: (&str, usize)) -> (tempfile::TempDir, Profile) {
    let (dir, profile) = fixture();
    for name in ["trust", "release"] {
        fs::create_dir(dir.path().join(name)).unwrap();
    }
    for (name, limit) in [
        ("trust/approval.json", APPROVAL_LIMIT),
        ("release/SHA256SUMS", SUMS_LIMIT),
        ("release/SHA256SUMS.sig", 64),
        archive,
    ] {
        let (bytes, _) = read(&input.join(name), limit).unwrap();
        fs::write(dir.path().join(name), bytes).unwrap();
    }
    (dir, profile)
}

#[test]
#[ignore = "requires the independent, temporary IRIS_WASM_FIXTURE_DIR"]
fn offline_review_does_not_transfer_trust_or_accept_replaced_inputs() {
    let (dir, profile) = signed_fixture(("release/demo.notice-v0.0.1.irisplugin", 1 << 20));
    let (_other, other) = fixture();
    let trust = LocalTrust::default();
    let token = CancelToken::new();
    let review = || source(&profile, &trust).unwrap().review(&token).unwrap();
    drop(review());
    assert!(trust.verify("demo.notice", "0.0.1").is_err());
    assert!(matches!(
        review().install(&other, &token),
        Err(InstallError::Stale)
    ));
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        review().install(&profile, &cancelled),
        Err(InstallError::Stale)
    ));
    for name in [
        "trust/approval.json",
        "release/SHA256SUMS",
        "release/SHA256SUMS.sig",
        "release/demo.notice-v0.0.1.irisplugin",
    ] {
        let path = dir.path().join(name);
        let original = fs::read(&path).unwrap();
        let pending = review();
        fs::write(&path, &original[1..]).unwrap();
        assert!(matches!(
            pending.install(&profile, &token),
            Err(InstallError::Stale)
        ));
        assert!(source(&profile, &trust).unwrap().review(&token).is_err());
        assert!(trust.verify("demo.notice", "0.0.1").is_err());
        fs::write(path, original).unwrap();
    }
    let fresh = review();
    trust.revoke_version("demo.notice", "0.0.1");
    assert!(matches!(
        fresh.install(&profile, &token),
        Err(InstallError::Revoked)
    ));
    assert!(
        source(&profile, &trust)
            .unwrap()
            .store
            .selections()
            .unwrap()
            .is_empty()
    );
}

fn start_preview(center: &mut PluginCenter, key: Scope) -> (Lease, runner::Pending) {
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let item = list.current().unwrap();
    assert!(item.status == Status::Disabled);
    assert_eq!(item.permissions, [(Capability::Notifications, Grant::None)]);
    let owner = item.owner.registration().unwrap();
    let offer = &list.offers[0];
    assert_eq!(offer.command, "show");
    assert!(offer.purpose == Purpose::Notifications);
    let view = center.next_activation(&list, key, offer).unwrap();
    let access = Access::local(Capability::Notifications, Requester::User, view, 0);
    let scope = CallScope::normal(key.0, 5, view, 0);
    let expires = Instant::now() + Duration::from_secs(10);
    let (lease, mut session) = center
        .inspect(|index, _| Lease::issue(index, owner, scope, expires, [access]))
        .unwrap()
        .unwrap();
    assert!(center.installation((key.0, key.1 + 1), owner).is_none());
    let installation = center.installation(key, owner).unwrap();
    let pending = center
        .submit_preview(&lease, &mut session, installation, &offer.command)
        .unwrap();
    center.publish_activation(view, &lease, session).unwrap();
    (lease, pending)
}

#[test]
#[ignore = "requires the independent, temporary IRIS_WASM_FIXTURE_DIR"]
fn offline_signed_install_preview_and_revoke() {
    let (_dir, profile) = signed_fixture(("release/demo.notice-v0.0.1.irisplugin", 1 << 20));
    let key = scope(&profile);
    let trust = LocalTrust::default();
    let token = CancelToken::new();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &profile);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let (prior, authority) = center.installer(key, &list).unwrap();
    let review = Source::open(&profile, key, prior, authority, &token)
        .unwrap()
        .review(&token)
        .unwrap();
    assert!(review.summary().contains("offline/notice-fixture"));
    assert!(trust.verify("demo.notice", "0.0.1").is_err());
    review.install(&profile, &token).unwrap();
    scan(&mut center, &profile);
    assert!(!center.current(ProfileMode::Normal, &list));
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
    let (first, pending) = start_preview(&mut center, key);
    let ready = futures::executor::block_on(pending.recv()).unwrap();
    assert_eq!(
        center.finish_preview(key, &first, ready).unwrap(),
        "Offline Wasm notice"
    );
    assert!(center.release_activation(&first.id));
    let (second, pending) = start_preview(&mut center, key);
    let ready = futures::executor::block_on(pending.recv()).unwrap();
    let active = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(!center.revoke_fixture((key.0, key.1 + 1), &active));
    assert!(center.revoke_fixture(key, &active));
    assert!(center.finish_preview(key, &second, ready).is_err());
    assert!(center.installation(key, &second.owner).is_none());
    assert!(matches!(
        trust.verify("demo.notice", "0.0.1"),
        Err(InstallError::Revoked)
    ));
    scan(&mut center, &profile);
    let blocked = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(blocked.current().unwrap().status == Status::Unverified);
    assert!(blocked.offers.is_empty());
    center.take_runner().shutdown().unwrap();
}

#[test]
fn viewer_fixture_needs_an_isolated_read_only_declaration() {
    let viewer = iris_plugin_host::manifest::parse_manifest(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/iris-plugin-sdk/examples/viewer/plugin.json"
    )))
    .unwrap();
    assert!(supported(&viewer));
    for permission in [
        Capability::Notifications,
        Capability::ReadLocalFiles,
        Capability::NetHttp,
        Capability::UiModal,
        Capability::Annotations,
    ] {
        let mut mixed = viewer.clone();
        mixed.permissions.push(permission);
        assert!(!supported(&mixed));
    }
    let mut old = viewer.clone();
    old.api_version = Some("0.0.9".into());
    assert!(!supported(&old));
    let mut legacy = viewer.clone();
    legacy.viewer = None;
    assert!(!supported(&legacy));
    let mut networked = viewer.clone();
    networked.network.net_public = true;
    assert!(!supported(&networked));
    let mut command = viewer;
    command.commands.push(
        serde_json::from_value(serde_json::json!({
            "id": "show", "title": "Show"
        }))
        .unwrap(),
    );
    assert!(!supported(&command));
}

#[test]
#[ignore = "requires install_viewer_fixture and independently checked IRIS_VIEWER_SHA256"]
fn signed_viewer_fixture_reads_and_turns_one_page() {
    signed_viewer(
        "example.viewer",
        crate::ui::plugins::viewers::tests::exercise_viewer,
    );
}

#[test]
#[ignore = "requires install_leaf_viewer_fixture and independently checked IRIS_VIEWER_SHA256"]
fn signed_leaf_viewer_fixture_reads_three_pages() {
    signed_viewer(
        "studio.leaf",
        crate::ui::plugins::viewers::tests::exercise_leaf,
    );
}

fn signed_viewer(id: &str, exercise: fn(&mut PluginCenter, Scope, &Path)) {
    use crate::ui::plugins::offline::package::{Management, Review as PackageReview};

    let archive = format!("release/{id}-v0.0.1.irisplugin");
    let (dir, profile) = signed_fixture((&archive, 32 << 20));
    let key = scope(&profile);
    let trust = LocalTrust::default();
    let token = CancelToken::new();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &profile);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let (prior, authority) = center.installer(key, &list).unwrap();
    let review = Source::open(&profile, key, prior, authority, &token)
        .unwrap()
        .review(&token)
        .unwrap();
    assert_eq!(review.proof.approval.plugin_id, id);
    assert_eq!(review.proof.approval.repository, "offline/viewer-fixture");
    assert_eq!(review.proof.approval.version, "0.0.1");
    assert_eq!(
        hex_encode(&review.proof.approval.sha256),
        std::env::var("IRIS_VIEWER_SHA256")
            .unwrap()
            .to_ascii_lowercase()
    );
    assert!(review.summary().contains("单文件只读"));
    assert!(trust.verify(id, "0.0.1").is_err());
    review.install(&profile, &token).unwrap();
    scan(&mut center, &profile);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let installed = list.current().unwrap();
    assert!(installed.status == Status::Disabled);
    assert!(
        installed
            .tags
            .contains(&crate::ui::plugins::catalog::Tag::Viewer)
    );
    assert_eq!(
        installed.permissions,
        [(Capability::ReadSelectedResource, Grant::None)]
    );
    assert!(list.offers.is_empty());
    exercise(&mut center, key, &dir.path().canonicalize().unwrap());
    assert!(matches!(
        trust.verify(id, "0.0.1"),
        Err(InstallError::Revoked)
    ));

    scan(&mut center, &profile);
    let revoked = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(revoked.current().unwrap().status == Status::Unverified);
    assert!(revoked.offers.is_empty());
    let selected = center.selected_release(key, &revoked).unwrap();
    let (store, authority) = center.installer(key, &revoked).unwrap();
    let removal = PackageReview::manage(
        key,
        store.unwrap(),
        authority,
        selected,
        Management::Uninstall,
    );
    assert!(center.retire_selection(key, &revoked, removal.prior().unwrap(), removal.revoking()));
    removal.apply(&profile, &token).unwrap();
    scan(&mut center, &profile);
    let empty = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(empty.items.is_empty() && empty.offers.is_empty());
    assert!(matches!(
        source(&profile, &trust).unwrap().review(&token),
        Err(InstallError::Revoked)
    ));
    center.take_runner().shutdown().unwrap();
}

// The SDK exercise uses a private copy and the same profile worker, scanner,
// reviewed installation, Wasm runner and authorization as the desktop.
impl PluginCenter {
    pub(in crate::ui) async fn signed_culling(
        client: crate::profile::ProfileClient,
        root: PathBuf,
        folder: iris_plugin_host::culling::Folder,
    ) -> (
        iris_plugin_host::culling::Permit,
        iris_plugin_host::culling::Permit,
        impl FnOnce(),
    ) {
        use iris_plugin_host::{
            HostSupport,
            culling::{Contribution, Use},
            runner::{Mode, PHOTO_COMPARE, Runner},
        };
        let input = PathBuf::from(
            std::env::var_os("IRIS_CULLING_FIXTURE_DIR")
                .expect("run install_culling_fixture first"),
        );
        for name in ["trust", "release"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        for (name, limit) in [
            ("trust/approval.json", APPROVAL_LIMIT),
            ("release/SHA256SUMS", SUMS_LIMIT),
            ("release/SHA256SUMS.sig", 64),
            ("release/example.culling-v0.0.1.irisplugin", 32 << 20),
        ] {
            let (bytes, _) = read(&input.join(name), limit).unwrap();
            fs::write(root.join(name), bytes).unwrap();
        }
        let key = (client.profile_id(), client.session_id());
        let trust = LocalTrust::default();
        let authority = trust.clone();
        let fixture = client
            .submit(move |db| source(db.profile(), &authority))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        let review = fixture.review(&CancelToken::new()).unwrap();
        assert_eq!(review.proof.approval.plugin_id, "example.culling");
        assert_eq!(
            hex_encode(&review.proof.approval.sha256),
            std::env::var("IRIS_CULLING_SHA256")
                .unwrap()
                .to_ascii_lowercase()
        );
        assert!(review.summary().contains("offline/culling-fixture"));
        assert!(trust.verify("example.culling", "0.0.1").is_err());
        client
            .submit(move |db| review.install(db.profile(), &CancelToken::new()))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();

        let mut center = Self::with_trust(ProfileMode::Normal, trust);
        let request = center.scan_request(key).unwrap();
        let scan = client
            .submit(move |db| request.open(db.profile().root()?))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        center.reconcile(scan.read(&CancelToken::new()).unwrap());
        let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let item = list.current().unwrap();
        assert!(item.status == Status::Disabled);
        assert!(
            item.permissions
                .iter()
                .all(|(_, grant)| *grant == Grant::None)
        );
        assert_eq!(list.offers.len(), 1);
        let offer = &list.offers[0];
        assert!(offer.purpose == Purpose::Compare);
        assert_eq!(offer.command, PHOTO_COMPARE);
        assert_eq!(offer.required, [Capability::UiModal]);
        assert_eq!(offer.optional, [Capability::Annotations]);
        let owner = item.owner.registration().unwrap();
        let view = center.next_activation(&list, key, offer).unwrap();
        assert!(folder.scope == CallScope::normal(key.0, 5, view, 9));
        let display = folder.access(Use::Compare);
        let support = HostSupport {
            wasm: Runner::supports(Mode::comparison(folder), display),
            capabilities: &[Capability::UiModal, Capability::Annotations],
        };
        assert!(offer.supported(support, &[Capability::Annotations]));
        let (lease, mut session) = center
            .inspect(|index, _| {
                Lease::issue(
                    index,
                    owner,
                    folder.scope,
                    Instant::now() + Duration::from_secs(120),
                    [display, folder.access(Use::Marks)],
                )
            })
            .unwrap()
            .unwrap();
        let entry = center
            .inspect(|index, _| {
                Contribution::bind(index, &session, support, owner, &offer.command, folder)
            })
            .unwrap()
            .unwrap();
        let installation = center.installation(key, owner).unwrap();
        let pending = center
            .submit_comparison(&lease, &mut session, installation, &entry)
            .unwrap();
        center.publish_activation(view, &lease, session).unwrap();
        let ready = pending.recv().await.unwrap();
        center
            .finish_comparison(key, &lease, folder, ready)
            .unwrap();
        let approval = crate::ui::culling::Approval {
            folder,
            command: offer.command.clone(),
            marks: true,
        };
        let (display, marks) = center
            .edit(|index, sessions| {
                assert!(
                    sessions
                        .iter()
                        .any(|s| lease.matches(index, s) && approval.matches(&entry, index, s))
                );
                let display = entry.start(index, sessions, folder, Use::Compare).unwrap();
                let marks = entry.start(index, sessions, folder, Use::Marks).unwrap();
                (display, marks)
            })
            .unwrap();
        (display, marks, move || {
            let current = center.snapshot(ProfileMode::Normal, Filters::default(), None);
            assert!(center.revoke_fixture(key, &current));
            assert!(center.installation(key, &lease.owner).is_none());
            center.take_runner().shutdown().unwrap();
        })
    }
}
