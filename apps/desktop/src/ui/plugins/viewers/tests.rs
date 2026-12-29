//! Only the synthetic archive is parsed. There is no viewer invocation,
//! selected format, real NAS, directory traversal or network access here.
mod sample;

use super::*;
use iris_app::resources::ResourceId;
use iris_base::text::hex_encode;
use iris_plugin_host::{
    catalog::{LocalApproval, LocalTrust},
    install::InstallStore,
    manifest::ViewerSurface,
};
use sample::*;
use std::{fs, path::Path, sync::Arc, time::SystemTime};

const KEY: Profile = (7, 9);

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
    Origin::Authorized(source(parent))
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

fn installed(root: &Path) -> (PluginCenter, LocalTrust) {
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
    assert!(Origin::Authorized(source(&right)).prepare(99, 1).is_err());
    for scope in [Scope::Private, Scope::Safe, Scope::normal(99, 1, 1, 1)] {
        let prepared = Origin::Authorized(source(&right))
            .prepare(KEY.0, 1)
            .unwrap();
        assert!(
            prepared
                .bind(scope, Instant::now() + Duration::from_secs(30), &right)
                .is_err()
        );
    }
    let prepared = Origin::Authorized(source(&right))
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
    fs::rename(&file, root.join("prior")).unwrap();
    fs::write(&file, b"other").unwrap();
    assert_eq!(proof.verify(), Err(CHANGED));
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
    assert_eq!(candidates.offers[0].surface(), ViewerSurface::Sidebar);
    candidates.step(true);
    assert_eq!(
        candidates.offers[candidates.row].surface(),
        ViewerSurface::Modal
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
