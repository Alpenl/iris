//! Exercise the signed, selected archive through the desktop's ordinary
//! command path in an isolated devtools profile. No native fallback.
use super::*;
use crate::ui::study;
use iris_app::{Player, resume::Target};
use iris_data::{
    db::Database,
    library::{AuthorizedFile, LibraryIndex},
};
use iris_plugin_host::manifest::parse_manifest;

fn expected(id: &str) -> &'static [&'static str] {
    match id {
        "studio.notebook" => &["study"],
        "studio.highlights" => &["next_highlight", "play_highlights", "note_highlight"],
        _ => panic!("choose one of the two SDK learning fixtures"),
    }
}

#[test]
fn learning_requires_the_reviewed_source_and_each_exact_command_and_panel() {
    for bytes in [
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/learning/notebook/plugin.json"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/learning/highlights/plugin.json"
        ))
        .as_slice(),
    ] {
        let exact = parse_manifest(bytes).unwrap();
        let mut claim = Approval::decode(approval().to_string().as_bytes()).unwrap();
        claim.version = exact.version.clone();
        claim.plugin_id = exact.id.clone();
        assert!(!desktop_supported(&claim, &exact));
        claim.repository = "offline/learning-fixture".into();
        assert!(!supported(&exact));
        assert!(desktop_supported(&claim, &exact));
        assert!(
            exact
                .commands
                .iter()
                .map(|c| c.id.as_str())
                .eq(expected(&exact.id).iter().copied())
        );
        let reject = |mutator: fn(&mut Manifest)| {
            let mut changed = exact.clone();
            mutator(&mut changed);
            assert!(!desktop_supported(&claim, &changed));
        };
        reject(|m| m.commands.clear());
        reject(|m| m.commands[0].id = "unrelated".into());
        reject(|m| m.dock_panels.clear());
        reject(|m| m.subscribe_events.clear());
        reject(|m| m.permissions.push(Capability::Notifications));
        reject(|m| m.permissions.retain(|cap| *cap != Capability::UiDockPanel));
        reject(|m| m.network.net_public = true);
        reject(|m| m.settings_command_id = Some(m.commands[0].id.clone()));
        reject(|m| m.entry = None);
        reject(|m| m.id = "example.study".into());
        reject(|m| m.version = "0.0.2".into());
        claim.plugin_id = "example.study".into();
        assert!(!desktop_supported(&claim, &exact));
    }
}

fn input_dir() -> PathBuf {
    let selected = PathBuf::from(
        std::env::var_os("IRIS_LEARNING_FIXTURE_DIR").expect("run install_learning_fixture first"),
    );
    let temp = std::env::temp_dir();
    let base = temp.canonicalize().unwrap();
    assert!(selected.is_absolute());
    assert!(selected.parent() == Some(temp.as_path()) || selected.parent() == Some(base.as_path()));
    let dir = base.join(selected.file_name().unwrap());
    for path in [&dir, &dir.join("trust"), &dir.join("release")] {
        checked_directory(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
    dir
}

fn target(profile: &Profile) -> Target {
    let dir = profile.root().unwrap().parent().unwrap().join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("silence.wav");
    fs::write(&path, b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0").unwrap();
    let mut db = Database::open(profile).unwrap();
    let mut library = LibraryIndex::open(&db).unwrap();
    let input = AuthorizedFile {
        path: path.clone(),
        captured: None,
    };
    let scan = library.revision().scan(&dir, [Ok(input)]).unwrap();
    library.publish(&mut db, scan).unwrap();
    Target {
        mode: ProfileMode::Normal,
        session: db.session_id(),
        media: library.view().entries().next().unwrap().key,
        load: Player::default().open(path).unwrap().id(),
    }
}

/// Deliberately withhold every optional permission. A playback or state
/// decision by itself must never start an installed panel command.
fn request(
    center: &mut PluginCenter,
    key: Scope,
    target: Target,
    window: u64,
    command: &str,
) -> (Lease, runner::Ready) {
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let owner = list.current().unwrap().owner.registration().unwrap();
    let offer = list
        .offers
        .iter()
        .find(|offer| offer.command == command)
        .unwrap();
    let primary = match command {
        "next_highlight" | "play_highlights" => Capability::ControlPlayback,
        "study" | "note_highlight" => Capability::ReadState,
        _ => panic!("unexpected command"),
    };
    let panel = Capability::UiDockPanel;
    assert_eq!(offer.required.len(), 2);
    assert!(offer.required.contains(&primary) && offer.required.contains(&panel));
    assert!(
        offer.purpose
            == if command == "study" {
                Purpose::Study
            } else {
                Purpose::Highlights
            }
    );
    let view = center.next_activation(&list, key, offer).unwrap();
    let scope = CallScope::normal(key.0, window, view, 37);
    let issue = |center: &PluginCenter, caps: &[Capability]| {
        let decisions = caps
            .iter()
            .map(|cap| study::access(scope, target, *cap).unwrap());
        center
            .inspect(|index, _| {
                Lease::issue(
                    index,
                    owner,
                    scope,
                    Instant::now() + Duration::from_secs(10),
                    decisions,
                )
            })
            .unwrap()
            .unwrap()
    };
    let (missing, mut unapproved) = issue(center, &[primary]);
    let installed = center.installation(key, owner).unwrap();
    assert!(
        center
            .submit_learning(&missing, &mut unapproved, installed, target, command)
            .is_err()
    );
    let (lease, mut session) = issue(center, &offer.required);
    let installed = center.installation(key, owner).unwrap();
    let pending = center
        .submit_learning(&lease, &mut session, installed, target, command)
        .unwrap();
    center.publish_activation(view, &lease, session).unwrap();
    let ready = futures::executor::block_on(pending.recv()).unwrap();
    (lease, ready)
}

fn verify_inputs(dir: &Path, profile: &Profile, trust: &LocalTrust, id: &str, archive: &str) {
    let cancel = CancelToken::new();
    let review = || source(profile, trust).unwrap().review(&cancel);
    let expected = std::env::var("IRIS_LEARNING_SHA256").expect("set IRIS_LEARNING_SHA256");
    let pending = review().unwrap();
    assert_eq!(pending.proof.approval.plugin_id, id);
    assert_eq!(
        pending.proof.approval.repository,
        "offline/learning-fixture"
    );
    assert_eq!(pending.proof.approval.version, "0.0.1");
    assert!(hex_encode(&pending.package.sha256()).eq_ignore_ascii_case(&expected));
    assert!(pending.summary().contains(if id == "studio.notebook" {
        "摘录字幕"
    } else {
        "音频分析"
    }));
    drop(pending);
    assert!(trust.verify(id, "0.0.1").is_err());

    // Mutate only our disposable copy. A declined or stale review must not
    // leave any authority behind, even for the same digest on a later try.
    let file = dir.join(archive);
    let bytes = fs::read(&file).unwrap();
    let stale = review().unwrap();
    fs::write(&file, &bytes[1..]).unwrap();
    assert!(matches!(
        stale.install(profile, &cancel),
        Err(InstallError::Stale)
    ));
    assert!(review().is_err());
    fs::write(file, bytes).unwrap();

    let claim = dir.join("trust/approval.json");
    let bytes = fs::read(&claim).unwrap();
    let mut expired: Approval = bounded_json::decode_exact(&bytes, APPROVAL_LIMIT).unwrap();
    expired.approved_at = 1;
    expired.valid_until = 3601;
    fs::write(&claim, serde_json::to_vec(&expired).unwrap()).unwrap();
    assert!(matches!(review(), Err(InstallError::Expired)));
    fs::write(claim, bytes).unwrap();
    assert!(trust.verify(id, "0.0.1").is_err());
    assert!(
        source(profile, trust)
            .unwrap()
            .store
            .selections()
            .unwrap()
            .is_empty()
    );
}

fn install(center: &mut PluginCenter, profile: &Profile, id: &str) {
    let key = scope(profile);
    let cancel = CancelToken::new();
    let before = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let (store, trust) = center.installer(key, &before).unwrap();
    let review = Source::open(profile, key, store, trust, &cancel)
        .unwrap()
        .review(&cancel)
        .unwrap();
    assert_eq!(review.package.manifest().id, id);
    review.install(profile, &cancel).unwrap();
    scan(center, profile);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let installed = list.current().unwrap();
    assert!(installed.status == Status::Disabled);
    assert_eq!(installed.permissions.len(), 4);
    assert!(
        installed
            .permissions
            .iter()
            .all(|(_, grant)| *grant == Grant::None)
    );
    assert!(
        list.offers
            .iter()
            .map(|o| o.command.as_str())
            .eq(expected(id).iter().copied())
    );
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
}

fn uninstall(center: &mut PluginCenter, profile: &Profile) {
    use crate::ui::plugins::offline::package::{Management, Review as PackageReview};
    let key = scope(profile);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let selected = center.selected_release(key, &list).unwrap();
    let (store, trust) = center.installer(key, &list).unwrap();
    let removal =
        PackageReview::manage(key, store.unwrap(), trust, selected, Management::Uninstall);
    assert!(center.retire_selection(key, &list, removal.prior().unwrap(), removal.revoking()));
    removal.apply(profile, &CancelToken::new()).unwrap();
    scan(center, profile);
    let empty = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(empty.items.is_empty() && empty.offers.is_empty());
}

#[test]
#[ignore = "requires the separately reviewed SDK panel archive and install_learning_fixture output"]
fn offline_signed_learning_panel() {
    let id = std::env::var("IRIS_LEARNING_ID").expect("set IRIS_LEARNING_ID");
    let commands = expected(&id);
    let archive = format!("release/{id}-v0.0.1.irisplugin");
    let (dir, profile) = signed_fixture_at(&input_dir(), (&archive, 32 << 20));
    let key = scope(&profile);
    let trust = LocalTrust::default();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &profile);
    verify_inputs(dir.path(), &profile, &trust, &id, &archive);
    let target = target(&profile);
    install(&mut center, &profile, &id);
    for command in commands {
        let (lease, ready) = request(&mut center, key, target, 11, command);
        center
            .finish_learning(key, &lease, target, command, ready)
            .unwrap();
        assert!(center.release_activation(&lease.id));
    }

    let command = commands[0];
    let (first, reply) = request(&mut center, key, target, 11, command);
    let (other, live) = request(&mut center, key, target, 12, command);
    assert!(
        center
            .finish_learning(key, &other, target, command, reply)
            .is_err()
    );
    assert!(center.release_activation(&first.id));
    center
        .finish_learning(key, &other, target, command, live)
        .unwrap();
    assert!(center.release_activation(&other.id));

    let (old, reply) = request(&mut center, key, target, 11, command);
    let mut changed = target;
    changed.media.revision.0 += 1;
    assert!(
        center
            .finish_learning(key, &old, changed, command, reply)
            .is_err()
    );
    assert!(center.release_activation(&old.id));

    let (prior, ready) = request(&mut center, key, target, 11, command);
    uninstall(&mut center, &profile);
    install(&mut center, &profile, &id);
    assert!(center.installation(key, &prior.owner).is_none());
    assert!(
        center
            .finish_learning(key, &prior, target, command, ready)
            .is_err()
    );
    let (last, ready) = request(&mut center, key, target, 11, command);
    let list = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.revoke_fixture(key, &list));
    assert!(
        center
            .finish_learning(key, &last, target, command, ready)
            .is_err()
    );
    assert!(matches!(
        trust.verify(&id, "0.0.1"),
        Err(InstallError::Revoked)
    ));
    scan(&mut center, &profile);
    let blocked = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(blocked.current().unwrap().status == Status::Unverified);
    assert!(blocked.offers.is_empty());
    uninstall(&mut center, &profile);
    assert!(matches!(
        source(&profile, &trust)
            .unwrap()
            .review(&CancelToken::new()),
        Err(InstallError::Revoked)
    ));
    center.take_runner().shutdown().unwrap();
}
