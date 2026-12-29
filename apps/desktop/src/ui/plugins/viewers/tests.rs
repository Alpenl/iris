//! Synthetic content, isolated signed fixtures and a single selected file.
//! No new format or external service is part of the exercise.
mod sample;
#[cfg(feature = "devtools")]
mod webdav;
#[cfg(feature = "devtools")]
pub(in crate::ui::plugins) use webdav::leaf::exercise as exercise_leaf;

use super::*;
use iris_app::resources::{ReadError, ResourceId};
use iris_base::text::hex_encode;
use iris_plugin_host::{
    catalog::{LocalApproval, LocalTrust},
    install::InstallStore,
    manifest::ViewerSurface,
    runner::ViewerResult,
};
use sample::*;
use std::{fs, path::Path, sync::Arc, time::SystemTime};

const KEY: Profile = (7, 9);

/// Called only by the isolated, explicitly signed SDK exercise. Use the
/// production candidate, reader, lease and runner for both page turns.
#[cfg(feature = "devtools")]
pub(in crate::ui::plugins) fn exercise_viewer(
    center: &mut PluginCenter,
    key: (u64, u64),
    root: &Path,
) {
    webdav::exercise(center, key);
    let path = root.join("untitled");
    fs::write(&path, b"first\nsecond").unwrap();
    let view = center.reserve_viewer(key).unwrap();
    let prepared = Origin::Local(path).prepare(key.0, view).unwrap();
    let selection = prepared
        .bind(
            Scope::normal(key.0, 5, view, 0),
            Instant::now() + Duration::from_secs(60),
            &CancelToken::new(),
        )
        .unwrap();
    let mut list = Candidates::collect(center, key, selection).unwrap();
    assert_eq!(list.offers.len(), 1);
    assert!(list.offers[0].viewer().is_some());
    assert!(list.start(center, key, None).is_err());
    check_package(
        list.current(center, key).unwrap(),
        list.selection.local(),
        list.selection.input.token(),
    )
    .unwrap();
    list.checked = true;
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
    let mut locator = Action::Open.locator(None).unwrap();
    for (at, value, action, to) in [
        ("line-1", "first", Action::NextPage, "line-2"),
        ("line-2", "second", Action::PreviousPage, "line-1"),
    ] {
        let (lease, pending) = list.start(center, key, locator).unwrap();
        let ready = futures::executor::block_on(pending.recv()).unwrap();
        let page = center
            .finish_viewer(key, &lease, &list.offers[0], &list.selection.input, ready)
            .unwrap();
        assert!(
            matches!(&page, ViewerResult::Display { title, text, locator, .. }
            if title == "Two lines" && text == value && locator == at)
        );
        let (_, selected, _) = list.current(center, key).unwrap();
        let visible = presentation::page_text(selected.id(), selected.version(), &page).unwrap();
        assert_eq!(
            visible,
            format!("example.viewer 0.0.1 · 位置 {at}\nTwo lines\n\n{value}")
        );
        locator = action.locator(Some(&page)).unwrap();
        assert_eq!(locator.as_deref(), Some(to));
        assert!(center.release_activation(&lease.id));
    }
    let (lease, pending) = list.start(center, key, locator).unwrap();
    let ready = futures::executor::block_on(pending.recv()).unwrap();
    // A second, already authorized in-memory source has an independent
    // resource and window. Its logout must not withdraw the first decision.
    let logout = CancelToken::new();
    let source = ReadSource::from_bytes(
        ResourceId {
            profile: key.0,
            account: 3,
            source: 5,
            object: 9,
            revision: 13,
            representation: 2,
        },
        Arc::from(&b"first\nsecond"[..]),
    );
    source.revoke_with(&logout).unwrap();
    let view = center.reserve_viewer(key).unwrap();
    let peer = Origin::Authorized(source, None)
        .prepare(key.0, view)
        .unwrap()
        .bind(
            Scope::normal(key.0, 6, view, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    let mut peer = Candidates::collect(center, key, peer).unwrap();
    check_package(
        peer.current(center, key).unwrap(),
        None,
        peer.selection.input.token(),
    )
    .unwrap();
    peer.checked = true;
    let (peer_lease, pending) = peer.start(center, key, None).unwrap();
    let second = futures::executor::block_on(pending.recv()).unwrap();
    logout.cancel();
    assert!(peer.current(center, key).is_none());
    assert!(
        center
            .finish_viewer(
                key,
                &peer_lease,
                &peer.offers[0],
                &peer.selection.input,
                second
            )
            .is_err()
    );
    assert!(center.release_activation(&peer_lease.id));
    assert!(list.current(center, key).is_some());
    assert!(
        center
            .inspect(|index, sessions| sessions.iter().any(|s| lease.matches(index, s)))
            .unwrap()
    );
    let active = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.revoke_fixture(key, &active));
    assert!(
        center
            .finish_viewer(key, &lease, &list.offers[0], &list.selection.input, ready)
            .is_err()
    );
    assert!(list.start(center, key, None).is_err());
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
}

fn source(parent: &CancelToken) -> ReadSource {
    let source = ReadSource::from_bytes(
        ResourceId {
            profile: KEY.0,
            account: 3,
            source: 5,
            object: 9,
            revision: 13,
            representation: 2,
        },
        Arc::from(&b"same"[..]),
    )
    .no_store();
    source.revoke_with(parent).unwrap();
    source
}

fn selection(window: u64, parent: &CancelToken) -> Selection {
    let scope = Scope::normal(KEY.0, window, window, 0);
    Origin::Authorized(source(parent), None)
        .prepare(KEY.0, window)
        .unwrap()
        .bind(
            scope,
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap()
}

fn scan(center: &mut PluginCenter, root: &Path) {
    let scan = center
        .scan_request(KEY)
        .unwrap()
        .open(root)
        .unwrap()
        .read(&CancelToken::new())
        .unwrap();
    center.reconcile(scan);
}

pub(in crate::ui::plugins) fn installed(root: &Path) -> (PluginCenter, LocalTrust) {
    let trust = LocalTrust::default();
    let now = SystemTime::now();
    let scope = LocalApproval {
        public_key: TEST_PUBLIC_KEY,
        repository: "test/viewer".into(),
        plugin_id: "sample.viewer".into(),
        version: "0.0.1".into(),
        sha256: VIEWER_SHA,
        host_version: env!("CARGO_PKG_VERSION").into(),
        approved_at: now - Duration::from_secs(30),
        valid_until: now + Duration::from_secs(600),
        allow_rollback: false,
    };
    let sums = format!(
        "{}  sample.viewer-v0.0.1.irisplugin\n",
        hex_encode(&VIEWER_SHA)
    );
    trust.approve(scope, sums.as_bytes(), &VIEWER_SIG).unwrap();
    let dir = root.join("plugins");
    fs::create_dir(&dir).unwrap();
    let path = root.join("sample.viewer-v0.0.1.irisplugin");
    fs::write(&path, VIEWER).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
    let review = store.review(&path, &trust).unwrap();
    store.install(review, &trust).unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, root);
    (center, trust)
}

#[test]
fn grants_do_not_follow_a_filename_profile_or_another_window() {
    let left = CancelToken::new();
    let right = CancelToken::new();
    let first = selection(1, &left);
    let second = selection(2, &right);
    assert_eq!(first.input.identity(), second.input.identity());
    assert!(!first.input.token().same_token(second.input.token()));
    assert_eq!(first.input.size(), 4);
    assert_eq!(first.input.identity().account, 3);
    assert_eq!(first.input.identity().representation, 2);
    left.cancel();
    assert!(!first.input.current());
    assert!(second.input.current());
    assert!(
        Origin::Authorized(source(&right), None)
            .prepare(99, 1)
            .is_err()
    );
    for scope in [Scope::Private, Scope::Safe, Scope::normal(99, 1, 1, 1)] {
        let prepared = Origin::Authorized(source(&right), None)
            .prepare(KEY.0, 1)
            .unwrap();
        assert!(
            prepared
                .bind(scope, Instant::now() + Duration::from_secs(30), &right)
                .is_err()
        );
    }
    let prepared = Origin::Authorized(source(&right), None)
        .prepare(KEY.0, 1)
        .unwrap();
    assert!(
        prepared
            .bind(Scope::normal(KEY.0, 1, 1, 0), Instant::now(), &right)
            .is_err()
    );
    let stop = second.input.token().clone();
    drop(second);
    assert!(stop.is_cancelled());
    assert!(!right.is_cancelled());
}

#[test]
fn an_extensionless_local_selection_rejects_replacement_even_at_equal_size() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = root.join("untitled");
    fs::write(&file, b"first").unwrap();
    let prepared = Origin::Local(file.clone()).prepare(KEY.0, 1).unwrap();
    let selected = prepared
        .bind(
            Scope::normal(KEY.0, 1, 1, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    let proof = selected.local().unwrap();
    assert!(proof.verify().is_ok());
    assert_eq!(selected.input.size(), 5);
    assert!(!selected.description().contains("untitled"));
    assert!(selected.extension.is_none());
    let mut reader = selected.reader().unwrap();
    assert_eq!(reader.read_at(1, 3).unwrap(), b"irs");
    let mut unopened = selected.reader().unwrap();
    fs::rename(&file, root.join("prior")).unwrap();
    fs::write(&file, b"other").unwrap();
    assert_eq!(proof.verify(), Err(CHANGED));
    assert_eq!(reader.read_at(0, 1), Err(ReadError::Changed));
    assert_eq!(unopened.read_at(0, 1), Err(ReadError::Changed));
    assert!(Origin::Local(root).prepare(KEY.0, 2).is_err());
}

#[test]
fn a_content_declaration_alone_is_not_an_installed_candidate() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    center
        .edit(|index, _| {
            index
                .register(include_bytes!(
                    "../../../../../../examples/plugins/content-reader/plugin.json"
                ))
                .unwrap();
        })
        .unwrap();
    let selected = selection(1, &CancelToken::new());
    assert!(
        center
            .inspect(|index, _| !selected.input.offers(index).is_empty())
            .unwrap()
    );
    assert!(matches!(
        Candidates::collect(&center, KEY, selected),
        Err(EMPTY)
    ));
}

#[test]
fn installed_choices_are_scoped_rechecked_and_never_auto_granted() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut center, trust) = installed(&root);
    let owner = CancelToken::new();
    let mut candidates = Candidates::collect(&center, KEY, selection(1, &owner)).unwrap();
    assert_eq!(candidates.offers.len(), 2);
    assert_eq!(candidates.offers[0].surface(), Some(ViewerSurface::Sidebar));
    candidates.checked = true;
    assert!(candidates.start(&mut center, KEY, None).is_err());
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
    candidates.step(true);
    assert_eq!(
        candidates.offers[candidates.row].surface(),
        Some(ViewerSurface::Modal)
    );
    candidates.step(false);
    assert_eq!(candidates.row, 0);
    assert!(candidates.current(&center, (KEY.0, KEY.1 + 1)).is_none());
    let installation = candidates.current(&center, KEY).unwrap();
    let other = selection(2, &owner);
    assert!(
        !center
            .inspect(|index, _| candidates.offers[0].current(index, &installation.1, &other.input))
            .unwrap()
    );
    check_package(
        installation.clone(),
        None,
        candidates.selection.input.token(),
    )
    .unwrap();
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
    installation
        .0
        .set_selection_pinned(&installation.1, true)
        .unwrap();
    assert_eq!(
        check_package(installation, None, candidates.selection.input.token()),
        Err(CHANGED)
    );
    scan(&mut center, &root);
    assert!(candidates.current(&center, KEY).is_none());
    let fresh = Candidates::collect(&center, KEY, other).unwrap();
    let prior = fresh.current(&center, KEY).unwrap();
    trust.revoke_version("sample.viewer", "0.0.1");
    assert!(fresh.current(&center, KEY).is_none());
    assert_eq!(
        check_package(prior, None, fresh.selection.input.token()),
        Err(CHANGED)
    );
    scan(&mut center, &root);
    assert!(matches!(
        Candidates::collect(&center, KEY, selection(3, &owner)),
        Err(EMPTY)
    ));
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
}

#[test]
fn a_page_cancels_only_its_handle_and_logout_stops_every_read() {
    let owner = CancelToken::new();
    let selection = selection(3, &owner);
    let mut left = selection.reader().unwrap();
    let mut right = selection.reader().unwrap();
    assert_eq!(left.read_at(0, 1).unwrap(), b"s");
    assert_eq!(left.read_at(3, 2), Err(ReadError::InvalidRange));
    assert_eq!(right.read_at(1, 2).unwrap(), b"am");
    left.cancel.cancel();
    assert_eq!(left.read_at(0, 1), Err(ReadError::Revoked));
    assert_eq!(right.read_at(3, 1).unwrap(), b"e");
    owner.cancel();
    assert_eq!(right.read_at(0, 1), Err(ReadError::Revoked));
    assert!(selection.reader().is_err());
}

#[test]
fn only_the_displayed_page_can_supply_paging_keys() {
    let page = ViewerResult::Display {
        title: "Two lines".into(),
        text: "first".into(),
        locator: "line-1".into(),
        previous: None,
        next: Some("line-2".into()),
    };
    assert!(Action::PreviousPage.locator(Some(&page)).is_err());
    assert!(Action::NextPage.locator(None).is_err());
    assert!(Action::Open.locator(Some(&page)).is_err());
    assert_eq!(Action::Open.locator(None).unwrap(), None);
    assert_eq!(
        presentation::page_text("example.viewer", "0.0.1", &page).unwrap(),
        "example.viewer 0.0.1 · 位置 line-1\nTwo lines\n\nfirst"
    );
    assert_eq!(
        Action::NextPage.locator(Some(&page)).unwrap().as_deref(),
        Some("line-2")
    );
    assert_eq!(
        input::extension(Path::new("report.X")).as_deref(),
        Some("X")
    );
    for name in [
        "untitled",
        ".secret",
        "test.x?key=123",
        "test.12345678901234567",
    ] {
        assert!(input::extension(Path::new(name)).is_none());
    }
}

#[test]
fn a_read_continuation_cannot_render_or_supply_navigation() {
    let read: ViewerResult =
        serde_json::from_str(r#"{"kind":"read","offset":"6","len":6}"#).unwrap();
    assert!(presentation::page_text("example.viewer", "0.0.1", &read).is_none());
    for action in [Action::Open, Action::PreviousPage, Action::NextPage] {
        assert!(action.locator(Some(&read)).is_err());
    }
}

#[test]
fn a_removed_selection_does_not_survive_a_stale_review_or_automatic_rescan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (mut center, _trust) = installed(&root);
    let owner = CancelToken::new();
    let candidate = Candidates::collect(&center, KEY, selection(1, &owner)).unwrap();
    let prior = candidate.current(&center, KEY).unwrap();
    let record = root.join("plugins/sample.viewer.json");
    fs::rename(&record, root.join("previous-selection")).unwrap();
    assert_eq!(
        check_package(prior, None, candidate.selection.input.token()),
        Err(CHANGED)
    );
    scan(&mut center, &root);
    assert!(candidate.current(&center, KEY).is_none());
    assert!(matches!(
        Candidates::collect(&center, KEY, selection(2, &owner)),
        Err(EMPTY)
    ));
    assert!(!record.exists());
    assert!(!owner.is_cancelled());
}
