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
    install::{InstallError, InstallStore, ReleaseVerifier},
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
    let peer = Origin::Authorized(source, String::new())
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
    Origin::Authorized(source(parent), String::new())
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
        Origin::Authorized(source(&right), String::new())
            .prepare(99, 1)
            .is_err()
    );
    for scope in [Scope::Private, Scope::Safe, Scope::normal(99, 1, 1, 1)] {
        let prepared = Origin::Authorized(source(&right), String::new())
            .prepare(KEY.0, 1)
            .unwrap();
        assert!(
            prepared
                .bind(scope, Instant::now() + Duration::from_secs(30), &right)
                .is_err()
        );
    }
    let prepared = Origin::Authorized(source(&right), String::new())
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

fn pdf_approval(version: &str, sha256: [u8; 32]) -> LocalApproval {
    let now = SystemTime::now();
    LocalApproval {
        public_key: PDF_TEST_PUBLIC_KEY,
        repository: "vendor/pdf-reader".into(),
        plugin_id: "vendor.pdf-reader".into(),
        version: version.into(),
        sha256,
        host_version: env!("CARGO_PKG_VERSION").into(),
        approved_at: now - Duration::from_secs(30),
        valid_until: now + Duration::from_secs(600),
        allow_rollback: false,
    }
}

fn install_pdf_viewer(
    root: &Path,
    trust: &LocalTrust,
    version: &str,
    archive: &[u8],
    sha256: [u8; 32],
    sig: &[u8; 64],
) -> std::result::Result<InstallStore, InstallError> {
    if trust.verify("vendor.pdf-reader", version).is_err() {
        let sums = format!(
            "{}  vendor.pdf-reader-v{version}.irisplugin\n",
            hex_encode(&sha256)
        );
        trust.approve(pdf_approval(version, sha256), sums.as_bytes(), sig)?;
    }
    let dir = root.join("plugins");
    if !dir.exists() {
        fs::create_dir(&dir).unwrap();
    }
    let path = root.join(format!("vendor.pdf-reader-v{version}.irisplugin"));
    fs::write(&path, archive).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal)?;
    let review = store.review(&path, trust)?;
    store.install(review, trust)?;
    Ok(store)
}

fn webdav_pdf_source(bytes: &[u8], revision: u64) -> ReadSource {
    ReadSource::from_bytes(
        ResourceId {
            profile: KEY.0,
            account: 0,
            source: 41,
            object: 82,
            revision,
            representation: 1,
        },
        Arc::from(bytes),
    )
    .no_store()
}

fn open_pdf_via_viewer(
    center: &mut PluginCenter,
    origin: Origin,
    window: u64,
) -> Result<(crate::ui::PluginLease, Arc<ReadSource>, u64, Instant)> {
    let view = center.reserve_viewer(KEY).ok_or(CHANGED)?;
    let expires = Instant::now() + Duration::from_secs(60);
    let selection = origin.prepare(KEY.0, view)?.bind(
        Scope::normal(KEY.0, window, view, 0),
        expires,
        &CancelToken::new(),
    )?;
    let mut list = Candidates::collect(center, KEY, selection)?;
    assert_eq!(list.offers.len(), 1);
    assert!(
        list.offers[0]
            .viewer()
            .is_some_and(|spec| spec.matches(None, b"%PDF-"))
    );
    check_package(
        list.current(center, KEY).ok_or(CHANGED)?,
        list.selection.local(),
        list.selection.input.token(),
    )?;
    list.checked = true;
    let (lease, pending) = list.start(center, KEY, None)?;
    let ready = futures::executor::block_on(pending.recv()).map_err(|_| CHANGED)?;
    let displayed =
        match center.finish_viewer(KEY, &lease, &list.offers[0], &list.selection.input, ready) {
            Ok(page) => page,
            Err(error) => {
                center.release_activation(&lease.id);
                return Err(error);
            }
        };
    assert!(matches!(displayed, ViewerResult::Display { .. }));
    let plugin_lease = center.take_pdf_lease(KEY, &lease, &list.offers[0])?;
    let size = list.selection.input.size();
    let deadline = list.selection.input.expires().min(plugin_lease.expires);
    let source = if let Some(local) = list.selection.local() {
        local.open_read_source(*list.selection.input.identity())?
    } else {
        list.selection.take_authorized_source().ok_or(CHANGED)?
    };
    Ok((plugin_lease, source, size, deadline))
}

#[test]
fn v01_zero_plugin_startup_refuses_local_extensionless_and_webdav_pdf_without_pdf_engine() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf = crate::platform::pdf::fixture::sample(3);
    let local_pdf = root.join("report.pdf");
    let extensionless = root.join("opaque-pdf");
    fs::write(&local_pdf, &pdf).unwrap();
    fs::write(&extensionless, &pdf).unwrap();

    // Startup PdfEngine is empty (zero discovery / zero worker launch).
    let startup_engine = crate::platform::pdf::PdfEngine::default();
    assert!(!startup_engine.available());
    assert!(startup_engine.window_token().is_none());

    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    scan(&mut center, &root);

    // Local .pdf, extensionless %PDF-, and WebDAV .pdf are all refused cleanly.
    for (window, origin) in [
        (1, Origin::Local(local_pdf.clone())),
        (2, Origin::Local(extensionless.clone())),
        (
            3,
            Origin::Authorized(webdav_pdf_source(&pdf, 1), "report.pdf".into()),
        ),
    ] {
        let view = center.reserve_viewer(KEY).unwrap();
        let selected = origin
            .prepare(KEY.0, view)
            .unwrap()
            .bind(
                Scope::normal(KEY.0, window, view, 0),
                Instant::now() + Duration::from_secs(30),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(
            Candidates::collect(&center, KEY, selected).err(),
            Some(EMPTY)
        );
    }

    // Original files remain untouched on disk.
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf);
    assert_eq!(fs::read(&extensionless).unwrap(), pdf);
    center.take_runner().shutdown().unwrap();
}

#[test]
fn untrusted_unsigned_and_tampered_pdf_viewer_packages_are_rejected() {
    use iris_plugin_host::install::InstallError;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("plugins");
    fs::create_dir(&dir).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();

    // 1. Unsigned package (empty trust) is rejected.
    let archive_path = root.join("vendor.pdf-reader-v0.0.1.irisplugin");
    fs::write(&archive_path, PDF_VIEWER_V1).unwrap();
    let empty_trust = LocalTrust::default();
    assert!(matches!(
        store.review(&archive_path, &empty_trust),
        Err(InstallError::Untrusted)
    ));

    // 2. Bad Ed25519 signature is rejected by LocalTrust::approve.
    let mut bad_sig = PDF_VIEWER_V1_SIG;
    bad_sig[0] ^= 0xff;
    let sums = format!(
        "{}  vendor.pdf-reader-v0.0.1.irisplugin\n",
        hex_encode(&PDF_VIEWER_V1_SHA)
    );
    assert!(matches!(
        empty_trust.approve(
            pdf_approval("0.0.1", PDF_VIEWER_V1_SHA),
            sums.as_bytes(),
            &bad_sig
        ),
        Err(InstallError::Untrusted)
    ));

    // 3. Valid signature, but tampered archive bytes fail review with zero install.
    let trust = LocalTrust::default();
    trust
        .approve(
            pdf_approval("0.0.1", PDF_VIEWER_V1_SHA),
            sums.as_bytes(),
            &PDF_VIEWER_V1_SIG,
        )
        .unwrap();
    let mut tampered = PDF_VIEWER_V1.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    let tampered_path = root.join("tampered.irisplugin");
    fs::write(&tampered_path, &tampered).unwrap();
    assert!(store.review(&tampered_path, &trust).is_err());

    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);
    let view = center.reserve_viewer(KEY).unwrap();
    let pdf = crate::platform::pdf::fixture::sample(2);
    let selected = Origin::Authorized(webdav_pdf_source(&pdf, 1), "doc.pdf".into())
        .prepare(KEY.0, view)
        .unwrap()
        .bind(
            Scope::normal(KEY.0, 1, view, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        Candidates::collect(&center, KEY, selected).err(),
        Some(EMPTY)
    );
    center.take_runner().shutdown().unwrap();
}

#[test]
fn verified_third_party_pdf_viewer_plugin_end_to_end_local_extensionless_webdav_split_rotation_and_lifecycle()
 {
    use crate::platform::pdf::{ApprovedPdfHost, PdfEngine, fixture as pdf_fixture, host};
    use crate::ui::plugins::catalog::Change;
    use iris_app::{
        document::{DocumentError, DocumentView, PageTarget, PageText},
        resources::ReadPurpose,
    };
    use iris_base::fs_util::new_file::content_sha256;
    use iris_plugin_host::{Capability, install::InstallError};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf80 = pdf_fixture::sample(80);
    let local_pdf = root.join("manual.pdf");
    let extensionless_pdf = root.join("manual-no-ext");
    let bad_pdf = root.join("fake.pdf");
    let bad_version = root.join("future.pdf");
    fs::write(&local_pdf, &pdf80).unwrap();
    fs::write(&extensionless_pdf, &pdf80).unwrap();
    fs::write(&bad_pdf, b"not actually a pdf").unwrap();
    fs::write(&bad_version, b"%PDF-3.0\nunsupported").unwrap();

    // Install third-party signed PDF viewer ("vendor.pdf-reader" != "studio.document-viewer").
    let trust = LocalTrust::default();
    let store = install_pdf_viewer(
        &root,
        &trust,
        "0.0.1",
        PDF_VIEWER_V1,
        PDF_VIEWER_V1_SHA,
        &PDF_VIEWER_V1_SIG,
    )
    .unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &root);

    // Invalid payloads are rejected by magic / Wasm validation with zero PluginLease issued.
    assert!(open_pdf_via_viewer(&mut center, Origin::Local(bad_pdf), 10).is_err());
    assert!(open_pdf_via_viewer(&mut center, Origin::Local(bad_version), 11).is_err());
    assert!(
        open_pdf_via_viewer(
            &mut center,
            Origin::Authorized(
                webdav_pdf_source(b"PK\x03\x04pptx-data", 1),
                "deck.pptx".into()
            ),
            12,
        )
        .is_err()
    );
    assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());

    // Optional live iris-pdf-worker verification (when worker binary is built).
    let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let mut cur = exe.parent()?;
            for _ in 0..5 {
                let candidate = cur.join(host::WORKER_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
                cur = cur.parent()?;
            }
            None
        });
    let engine = worker_bin.filter(|p| p.is_file()).map(|worker| {
        let stage = root.join("pdf-stage");
        fs::create_dir(&stage).unwrap();
        let fake_exe = stage.join(if cfg!(windows) { "iris.exe" } else { "iris" });
        let staged_worker = stage.join(host::WORKER_NAME);
        fs::write(&fake_exe, b"host").unwrap();
        fs::copy(&worker, &staged_worker).unwrap();
        let digest = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
        fs::write(
            stage.join(host::DIGEST_NAME),
            format!("{digest}  {}\n", host::WORKER_NAME),
        )
        .unwrap();
        let installed = host::verify_sibling(&fake_exe).expect("verified sibling pdf worker");
        PdfEngine::from(Arc::new(installed) as Arc<dyn ApprovedPdfHost>)
    });
    if engine.is_none() {
        assert!(
            std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
            "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker binary was not found"
        );
    }

    // 1. Open local .pdf, extensionless %PDF-, and WebDAV .pdf through unified viewer flow
    //    and verify dual-window / split-pane pages 3 & 80, rotated page 2, and text extraction.
    for (window, origin) in [
        (20, Origin::Local(local_pdf.clone())),
        (21, Origin::Local(extensionless_pdf.clone())),
        (
            22,
            Origin::Authorized(webdav_pdf_source(&pdf80, 2), "remote.pdf".into()),
        ),
    ] {
        let (lease, source, size, expires) =
            open_pdf_via_viewer(&mut center, origin, window).unwrap();
        assert_eq!(lease.owner.id(), "vendor.pdf-reader");
        assert!(center.viewer_lease_current(&lease));
        assert_eq!(size, pdf80.len() as u64);

        let owner = CancelToken::new();
        source.revoke_with(&owner).unwrap();
        let mut left =
            DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();
        let mut right =
            DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();

        if let Some(engine) = &engine {
            let show = |view: &mut DocumentView, number: u32| {
                let req = view.request(PageTarget::Number(number))?;
                let res = engine.render(&req);
                view.commit(req.finish(res))
            };
            let mut rendered = true;
            for (view, number) in [(&mut left, 3u32), (&mut right, 80u32)] {
                if let Err(err) = show(view, number) {
                    if err == DocumentError::Render
                        && host::allow_missing_system_pdf_backend_in_tests()
                    {
                        rendered = false;
                        break;
                    }
                    panic!("render page {number} failed unexpectedly: {err:?}");
                }
                let page = view.page().unwrap();
                assert_eq!(
                    (page.page, page.count, page.width, page.height),
                    (number, 80, 2048, 1024)
                );
                assert_eq!(page.text, PageText::Extracted(format!("Page {number}")));
            }
            if rendered {
                show(&mut left, 2).unwrap();
                let rotated = left.page().unwrap();
                assert_eq!((rotated.width, rotated.height), (1024, 2048));
                show(&mut left, 1).unwrap();
                assert_eq!(left.page().unwrap().text, PageText::Unavailable);
                assert_eq!(right.page().unwrap().page, 80);
            }
        }

        // Closing document revokes source, drops views, and releases session in PluginCenter.
        owner.cancel();
        assert!(left.page().is_none() && right.page().is_none());
        assert_eq!(
            left.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
        assert!(center.release_viewer_lease(&lease));
        assert!(!center.viewer_lease_current(&lease));
    }

    // 2. Session Disable (Change::Disable) immediately invalidates active PDF lease & views.
    let (lease, source, size, expires) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 30).unwrap();
    let owner = CancelToken::new();
    source.revoke_with(&owner).unwrap();
    let mut active_view =
        DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();
    assert!(center.viewer_lease_current(&lease));
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.apply(ProfileMode::Normal, &snap, Change::Disable));
    assert!(!center.viewer_lease_current(&lease));
    owner.cancel();
    assert!(active_view.page().is_none());
    assert_eq!(
        active_view.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
    center.release_viewer_lease(&lease);

    // 3. Permission Revoke (ReadSelectedResource) immediately invalidates active PDF lease.
    let (lease, source, _size, _expires) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 31).unwrap();
    assert!(center.viewer_lease_current(&lease));
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::ReadSelectedResource)
    ));
    assert!(!center.viewer_lease_current(&lease));
    source.revoke_all();
    center.release_viewer_lease(&lease);

    // 4. Package Suspend (Disable on disk) kills active lease AND blocks future opens;
    //    re-enabling restores PDF viewing cleanly.
    let (lease, source, _size, _expires) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 32).unwrap();
    let selected = store.selected("vendor.pdf-reader").unwrap().unwrap();
    store.set_suspended(&selected, true).unwrap();
    scan(&mut center, &root);
    assert!(!center.viewer_lease_current(&lease));
    source.revoke_all();
    assert_eq!(
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 33).err(),
        Some(EMPTY)
    );
    assert_eq!(
        open_pdf_via_viewer(&mut center, Origin::Local(extensionless_pdf.clone()), 34).err(),
        Some(EMPTY)
    );
    assert_eq!(
        open_pdf_via_viewer(
            &mut center,
            Origin::Authorized(webdav_pdf_source(&pdf80, 3), "remote.pdf".into()),
            35,
        )
        .err(),
        Some(EMPTY)
    );
    let suspended = store.selected("vendor.pdf-reader").unwrap().unwrap();
    assert!(suspended.suspended());
    store.set_suspended(&suspended, false).unwrap();
    scan(&mut center, &root);
    let (restored_lease, restored_src, _, _) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 36).unwrap();
    assert!(center.viewer_lease_current(&restored_lease));
    restored_src.revoke_all();
    center.release_viewer_lease(&restored_lease);

    // 5. Uninstall kills active lease immediately, blocks local/extensionless/WebDAV opens,
    //    preserves user PDFs on disk, and reinstalling restores PDF viewing.
    let (lease, source, _size, _expires) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 40).unwrap();
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let selected = center.selected_release(KEY, &snap).unwrap();
    let (center_store, _) = center.installer(KEY, &snap).unwrap();
    assert!(center.retire_selection(KEY, &snap, &selected, false));
    assert!(!center.viewer_lease_current(&lease));
    source.revoke_all();
    center_store.unwrap().uninstall(&selected).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 41).err(),
        Some(EMPTY)
    );
    assert_eq!(
        open_pdf_via_viewer(
            &mut center,
            Origin::Authorized(webdav_pdf_source(&pdf80, 4), "remote.pdf".into()),
            42,
        )
        .err(),
        Some(EMPTY)
    );
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf80);
    assert_eq!(fs::read(&extensionless_pdf).unwrap(), pdf80);

    // Reinstall verified 0.0.1 restores PDF viewing.
    install_pdf_viewer(
        &root,
        &trust,
        "0.0.1",
        PDF_VIEWER_V1,
        PDF_VIEWER_V1_SHA,
        &PDF_VIEWER_V1_SIG,
    )
    .unwrap();
    scan(&mut center, &root);

    // 6. Version Trust Revocation (0.0.1) kills active lease immediately, persists across
    //    restart, blocks reinstalling 0.0.1, and installing fresh signed 0.0.2 restores PDF viewing.
    let (lease, source, _size, _expires) =
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 50).unwrap();
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let selected = center.selected_release(KEY, &snap).unwrap();
    assert!(center.retire_selection(KEY, &snap, &selected, true));
    assert!(!center.viewer_lease_current(&lease));
    source.revoke_all();
    trust.persist_revocations(&store).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 51).err(),
        Some(EMPTY)
    );
    assert!(matches!(
        install_pdf_viewer(
            &root,
            &trust,
            "0.0.1",
            PDF_VIEWER_V1,
            PDF_VIEWER_V1_SHA,
            &PDF_VIEWER_V1_SIG,
        ),
        Err(InstallError::Revoked)
    ));
    // Verify revocation persists across a fresh LocalTrust restart.
    let restarted_trust = LocalTrust::default();
    restarted_trust.restore_revocations(&store).unwrap();
    assert!(matches!(
        restarted_trust.verify("vendor.pdf-reader", "0.0.1"),
        Err(InstallError::Revoked)
    ));

    // Installing non-revoked signed 0.0.2 restores local, extensionless, and WebDAV PDF viewing.
    install_pdf_viewer(
        &root,
        &trust,
        "0.0.2",
        PDF_VIEWER_V2,
        PDF_VIEWER_V2_SHA,
        &PDF_VIEWER_V2_SIG,
    )
    .unwrap();
    scan(&mut center, &root);
    for (window, origin) in [
        (60, Origin::Local(local_pdf)),
        (61, Origin::Local(extensionless_pdf)),
        (
            62,
            Origin::Authorized(webdav_pdf_source(&pdf80, 5), "recovered.pdf".into()),
        ),
    ] {
        let (v2_lease, v2_src, _, _) = open_pdf_via_viewer(&mut center, origin, window).unwrap();
        assert_eq!(v2_lease.selected.version(), "0.0.2");
        assert!(center.viewer_lease_current(&v2_lease));
        v2_src.revoke_all();
        assert!(center.release_viewer_lease(&v2_lease));
    }

    center.take_runner().shutdown().unwrap();
}

#[test]
fn direct_single_extensionless_pdf_open_refuses_without_plugins_and_opens_with_verified_viewer() {
    use iris_app::{LocalBatch, LocalInput, OpenIntent};
    use iris_plugin_host::manifest::{parse_manifest, supports_viewer};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf = crate::platform::pdf::fixture::sample(2);
    let opaque_pdf = root.join("opaque-pdf");
    fs::write(&opaque_pdf, &pdf).unwrap();

    // Direct single-file open classifies an extensionless `%PDF-` file as
    // `OpenIntent::Unknown` with no media playback row.
    let batch = LocalBatch::route([LocalInput::File(opaque_pdf.clone())]);
    assert_eq!(batch.items().len(), 1);
    assert_eq!(batch.items()[0].intent(), OpenIntent::Unknown);
    assert!(batch.start_row().is_none());
    let direct_path = batch.items()[0].path().unwrap().to_path_buf();

    // Zero installed plugins: viewer review fails closed with the expected
    // verified-viewer refusal notice and leaves the file untouched.
    let mut empty_center = PluginCenter::for_profile(ProfileMode::Normal);
    scan(&mut empty_center, &root);
    let view = empty_center.reserve_viewer(KEY).unwrap();
    let selected = Origin::Local(direct_path.clone())
        .prepare(KEY.0, view)
        .unwrap()
        .bind(
            Scope::normal(KEY.0, 70, view, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    let err = Candidates::collect(&empty_center, KEY, selected).err();
    assert_eq!(err, Some(EMPTY));
    assert!(err.unwrap().contains("没有适用于此项的已核验查看器"));
    empty_center.take_runner().shutdown().unwrap();

    // With a verified signed third-party PDF viewer installed, direct open of
    // the same extensionless `%PDF-` file opens cleanly and holds a live lease.
    let trust = LocalTrust::default();
    install_pdf_viewer(
        &root,
        &trust,
        "0.0.1",
        PDF_VIEWER_V1,
        PDF_VIEWER_V1_SHA,
        &PDF_VIEWER_V1_SIG,
    )
    .unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);
    let (lease, source, size, _) =
        open_pdf_via_viewer(&mut center, Origin::Local(direct_path), 71).unwrap();
    assert_eq!(size, pdf.len() as u64);
    assert!(center.viewer_lease_current(&lease));
    source.revoke_all();
    assert!(center.release_viewer_lease(&lease));
    assert!(!center.viewer_lease_current(&lease));
    assert_eq!(fs::read(&opaque_pdf).unwrap(), pdf);
    center.take_runner().shutdown().unwrap();

    // Host-level `supports_viewer` recognizes both Wasm and `plugin.js` viewers
    // (whereas `iris_api::v2::Manifest::supports_viewer` only checks `plugin.wasm`).
    let script_manifest = parse_manifest(
        br#"{
            "id": "vendor.script-pdf-viewer",
            "name": "Script PDF Viewer",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["read_selected_resource"],
            "viewer": {
                "experiment": 1,
                "extensions": ["pdf"],
                "magic_hex": "255044462d"
            }
        }"#,
    )
    .unwrap();
    assert!(!script_manifest.supports_viewer());
    assert!(supports_viewer(&script_manifest));
}
