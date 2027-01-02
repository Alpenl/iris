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

pub(super) fn bind_local(path: PathBuf, profile: u64, window: u64, view: u64) -> Selection {
    Origin::Local(path)
        .prepare(profile, view)
        .unwrap()
        .bind(
            Scope::normal(profile, window, view, 0),
            Instant::now() + Duration::from_secs(60),
            &CancelToken::new(),
        )
        .unwrap()
}

#[cfg(feature = "devtools")]
pub(in crate::ui::plugins) fn exercise_viewer(
    center: &mut PluginCenter,
    key: (u64, u64),
    root: &Path,
) {
    webdav::exercise(center, key);
    let path = root.join("untitled");
    fs::write(&path, b"first\nsecond").unwrap();
    let selection = bind_local(path, key.0, 5, center.reserve_viewer(key).unwrap());
    let mut list = Candidates::collect(center, key, selection).unwrap();
    assert_eq!(list.offers.len(), 1);
    assert!(list.offers[0].viewer().is_some() && list.start(center, key, None).is_err());
    check_package(
        list.current(center, key).unwrap(),
        list.selection.local(),
        list.selection.input.token(),
    )
    .unwrap();
    list.checked = true;
    assert!(center.inspect(|_, s| s.is_empty()).unwrap());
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
        assert!(matches!(
            &page,
            ViewerResult::Display { title, text, locator, .. }
                if title == "Two lines" && text == value && locator == at
        ));
        let (_, selected, _) = list.current(center, key).unwrap();
        assert_eq!(
            presentation::page_text(selected.id(), selected.version(), &page).unwrap(),
            format!("example.viewer 0.0.1 · 位置 {at}\nTwo lines\n\n{value}")
        );
        locator = action.locator(Some(&page)).unwrap();
        assert_eq!(locator.as_deref(), Some(to));
        assert!(center.release_activation(&lease.id));
    }
    let (lease, pending) = list.start(center, key, locator).unwrap();
    let ready = futures::executor::block_on(pending.recv()).unwrap();
    let logout = CancelToken::new();
    let res_id = ResourceId {
        profile: key.0,
        account: 3,
        source: 5,
        object: 9,
        revision: 13,
        representation: 2,
    };
    let src = ReadSource::from_bytes(res_id, Arc::from(&b"first\nsecond"[..]));
    src.revoke_with(&logout).unwrap();
    let view = center.reserve_viewer(key).unwrap();
    let peer_sel = Origin::Authorized(src, String::new())
        .prepare(key.0, view)
        .unwrap()
        .bind(
            Scope::normal(key.0, 6, view, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    let mut peer = Candidates::collect(center, key, peer_sel).unwrap();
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
            .inspect(|i, s| s.iter().any(|sess| lease.matches(i, sess)))
            .unwrap()
    );
    let active = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(center.revoke_fixture(key, &active));
    assert!(
        center
            .finish_viewer(key, &lease, &list.offers[0], &list.selection.input, ready)
            .is_err()
    );
    assert!(list.start(center, key, None).is_err() && center.inspect(|_, s| s.is_empty()).unwrap());
}

fn source(parent: &CancelToken) -> ReadSource {
    let id = ResourceId {
        profile: KEY.0,
        account: 3,
        source: 5,
        object: 9,
        revision: 13,
        representation: 2,
    };
    let s = ReadSource::from_bytes(id, Arc::from(&b"same"[..])).no_store();
    s.revoke_with(parent).unwrap();
    s
}

fn selection(window: u64, parent: &CancelToken) -> Selection {
    Origin::Authorized(source(parent), String::new())
        .prepare(KEY.0, window)
        .unwrap()
        .bind(
            Scope::normal(KEY.0, window, window, 0),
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
    let (trust, now) = (LocalTrust::default(), SystemTime::now());
    let sums = format!(
        "{}  sample.viewer-v0.0.1.irisplugin\n",
        hex_encode(&VIEWER_SHA)
    );
    trust
        .approve(
            LocalApproval {
                public_key: TEST_PUBLIC_KEY,
                repository: "test/viewer".into(),
                plugin_id: "sample.viewer".into(),
                version: "0.0.1".into(),
                sha256: VIEWER_SHA,
                host_version: env!("CARGO_PKG_VERSION").into(),
                approved_at: now - Duration::from_secs(30),
                valid_until: now + Duration::from_secs(600),
                allow_rollback: false,
            },
            sums.as_bytes(),
            &VIEWER_SIG,
        )
        .unwrap();
    let dir = root.join("plugins");
    fs::create_dir(&dir).unwrap();
    let path = root.join("sample.viewer-v0.0.1.irisplugin");
    fs::write(&path, VIEWER).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
    store
        .install(store.review(&path, &trust).unwrap(), &trust)
        .unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, root);
    (center, trust)
}

#[test]
fn grants_do_not_follow_a_filename_profile_or_another_window() {
    let (left, right) = (CancelToken::new(), CancelToken::new());
    let (first, second) = (selection(1, &left), selection(2, &right));
    assert_eq!(first.input.identity(), second.input.identity());
    assert!(!first.input.token().same_token(second.input.token()));
    let id = first.input.identity();
    assert_eq!(
        (first.input.size(), id.account, id.representation),
        (4, 3, 2)
    );
    left.cancel();
    assert!(!first.input.current() && second.input.current());
    assert!(
        Origin::Authorized(source(&right), String::new())
            .prepare(99, 1)
            .is_err()
    );
    for scope in [Scope::Private, Scope::Safe, Scope::normal(99, 1, 1, 1)] {
        let prep = Origin::Authorized(source(&right), String::new())
            .prepare(KEY.0, 1)
            .unwrap();
        assert!(
            prep.bind(scope, Instant::now() + Duration::from_secs(30), &right)
                .is_err()
        );
    }
    let prep = Origin::Authorized(source(&right), String::new())
        .prepare(KEY.0, 1)
        .unwrap();
    assert!(
        prep.bind(Scope::normal(KEY.0, 1, 1, 0), Instant::now(), &right)
            .is_err()
    );
    let stop = second.input.token().clone();
    drop(second);
    assert!(stop.is_cancelled() && !right.is_cancelled());
}

#[test]
fn an_extensionless_local_selection_rejects_replacement_even_at_equal_size() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = root.join("untitled");
    fs::write(&file, b"first").unwrap();
    let selected = bind_local(file.clone(), KEY.0, 1, 1);
    let proof = selected.local().unwrap();
    assert!(proof.verify().is_ok() && selected.input.size() == 5);
    assert!(!selected.description().contains("untitled") && selected.extension.is_none());
    let (mut reader, mut unopened) = (selected.reader().unwrap(), selected.reader().unwrap());
    assert_eq!(reader.read_at(1, 3).unwrap(), b"irs");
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
    assert_eq!(
        (candidates.offers.len(), candidates.offers[0].surface()),
        (2, Some(ViewerSurface::Sidebar))
    );
    candidates.checked = true;
    assert!(candidates.start(&mut center, KEY, None).is_err());
    assert!(center.inspect(|_, s| s.is_empty()).unwrap());
    candidates.step(true);
    assert_eq!(
        candidates.offers[candidates.row].surface(),
        Some(ViewerSurface::Modal)
    );
    candidates.step(false);
    assert!(candidates.row == 0 && candidates.current(&center, (KEY.0, KEY.1 + 1)).is_none());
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
    assert!(center.inspect(|_, s| s.is_empty()).unwrap());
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
    assert!(center.inspect(|_, s| s.is_empty()).unwrap());
}

#[test]
fn a_page_cancels_only_its_handle_and_logout_stops_every_read() {
    let owner = CancelToken::new();
    let selection = selection(3, &owner);
    let (mut left, mut right) = (selection.reader().unwrap(), selection.reader().unwrap());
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
    assert!(!record.exists() && !owner.is_cancelled());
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
    let _ = fs::create_dir(&dir);
    let path = root.join(format!("vendor.pdf-reader-v{version}.irisplugin"));
    fs::write(&path, archive).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal)?;
    store.install(store.review(&path, trust)?, trust)?;
    Ok(store)
}

fn install_pdf_v1(
    root: &Path,
    trust: &LocalTrust,
) -> std::result::Result<InstallStore, InstallError> {
    install_pdf_viewer(
        root,
        trust,
        "0.0.1",
        PDF_VIEWER_V1,
        PDF_VIEWER_V1_SHA,
        &PDF_VIEWER_V1_SIG,
    )
}

fn webdav_pdf_source(bytes: &[u8], revision: u64) -> ReadSource {
    let id = ResourceId {
        profile: KEY.0,
        account: 0,
        source: 41,
        object: 82,
        revision,
        representation: 1,
    };
    ReadSource::from_bytes(id, Arc::from(bytes)).no_store()
}

pub(super) fn open_pdf_via_viewer(
    center: &mut PluginCenter,
    origin: Origin,
    window: u64,
) -> Result<(crate::ui::PluginLease, Arc<ReadSource>, u64, Instant)> {
    let (mut list, lease, displayed) = execution::tests::run_viewer_display(
        center,
        KEY,
        origin,
        window,
        Instant::now() + Duration::from_secs(60),
        |offers| offers.iter().position(PluginCenter::is_pdf_offer),
    )?;
    assert!(matches!(displayed, ViewerResult::Display { .. }));
    let plugin_lease = center.take_pdf_lease(KEY, &lease, &list.offers[list.row])?;
    let (size, deadline) = (
        list.selection.input.size(),
        list.selection.input.expires().min(plugin_lease.expires),
    );
    let source = match list.selection.local() {
        Some(local) => local.open_read_source(*list.selection.input.identity())?,
        None => list.selection.take_authorized_source().ok_or(CHANGED)?,
    };
    Ok((plugin_lease, source, size, deadline))
}

fn collect_empty(center: &mut PluginCenter, origin: Origin, window: u64) -> &'static str {
    let selected = execution::tests::bind_viewer_selection(
        center,
        KEY,
        origin,
        window,
        Instant::now() + Duration::from_secs(30),
    )
    .unwrap();
    let err = Candidates::collect(center, KEY, selected).err().unwrap();
    assert_eq!(err, EMPTY);
    err
}

#[test]
fn v01_zero_plugin_startup_refuses_local_extensionless_and_webdav_pdf_without_pdf_engine() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf = crate::platform::pdf::fixture::sample(3);
    let (local_pdf, extensionless) = (root.join("report.pdf"), root.join("opaque-pdf"));
    fs::write(&local_pdf, &pdf).unwrap();
    fs::write(&extensionless, &pdf).unwrap();

    let startup_engine = crate::platform::pdf::PdfEngine::default();
    assert!(!startup_engine.available() && startup_engine.window_token().is_none());

    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    scan(&mut center, &root);

    for (window, origin) in [
        (1, Origin::Local(local_pdf.clone())),
        (2, Origin::Local(extensionless.clone())),
        (
            3,
            Origin::Authorized(webdav_pdf_source(&pdf, 1), "report.pdf".into()),
        ),
    ] {
        collect_empty(&mut center, origin, window);
    }
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf);
    assert_eq!(fs::read(&extensionless).unwrap(), pdf);
    center.take_runner().shutdown().unwrap();
}

#[test]
fn untrusted_unsigned_and_tampered_pdf_viewer_packages_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("plugins");
    fs::create_dir(&dir).unwrap();
    let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();

    let archive_path = root.join("vendor.pdf-reader-v0.0.1.irisplugin");
    fs::write(&archive_path, PDF_VIEWER_V1).unwrap();
    let empty_trust = LocalTrust::default();
    assert!(matches!(
        store.review(&archive_path, &empty_trust),
        Err(InstallError::Untrusted)
    ));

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

    let trust = LocalTrust::default();
    trust
        .approve(
            pdf_approval("0.0.1", PDF_VIEWER_V1_SHA),
            sums.as_bytes(),
            &PDF_VIEWER_V1_SIG,
        )
        .unwrap();
    let mut tampered = PDF_VIEWER_V1.to_vec();
    *tampered.last_mut().unwrap() ^= 0x01;
    let tampered_path = root.join("tampered.irisplugin");
    fs::write(&tampered_path, &tampered).unwrap();
    assert!(store.review(&tampered_path, &trust).is_err());

    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);
    let pdf = crate::platform::pdf::fixture::sample(2);
    collect_empty(
        &mut center,
        Origin::Authorized(webdav_pdf_source(&pdf, 1), "doc.pdf".into()),
        1,
    );
    center.take_runner().shutdown().unwrap();
}

#[test]
fn verified_third_party_pdf_viewer_plugin_end_to_end_local_extensionless_webdav_split_rotation_and_lifecycle()
 {
    use crate::platform::pdf::{fixture as pdf_fixture, host};
    use crate::ui::plugins::catalog::Change;
    use iris_app::{
        document::{DocumentError, DocumentView, PageTarget, PageText},
        resources::ReadPurpose,
    };
    use iris_plugin_host::Capability;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pdf80 = pdf_fixture::sample(80);
    let (local_pdf, extless_pdf) = (root.join("manual.pdf"), root.join("manual-no-ext"));
    let (bad_pdf, bad_ver) = (root.join("fake.pdf"), root.join("future.pdf"));
    fs::write(&local_pdf, &pdf80).unwrap();
    fs::write(&extless_pdf, &pdf80).unwrap();
    fs::write(&bad_pdf, b"not actually a pdf").unwrap();
    fs::write(&bad_ver, b"%PDF-3.0\nunsupported").unwrap();

    let trust = LocalTrust::default();
    let store = install_pdf_v1(&root, &trust).unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &root);

    for (win, origin) in [
        (10, Origin::Local(bad_pdf)),
        (11, Origin::Local(bad_ver)),
        (
            12,
            Origin::Authorized(
                webdav_pdf_source(b"PK\x03\x04pptx-data", 1),
                "deck.pptx".into(),
            ),
        ),
    ] {
        assert!(open_pdf_via_viewer(&mut center, origin, win).is_err());
    }
    assert!(center.inspect(|_, s| s.is_empty()).unwrap());

    let pdf_stage = crate::platform::pdf::test_pdf_engine_if_available();
    let engine = pdf_stage.as_ref().map(|(_, e, _)| e.clone());
    let three_origins = |rev| {
        [
            Origin::Local(local_pdf.clone()),
            Origin::Local(extless_pdf.clone()),
            Origin::Authorized(webdav_pdf_source(&pdf80, rev), "remote.pdf".into()),
        ]
    };

    for (idx, origin) in three_origins(2).into_iter().enumerate() {
        let (lease, source, size, expires) =
            open_pdf_via_viewer(&mut center, origin, 20 + idx as u64).unwrap();
        assert_eq!(lease.owner.id(), "vendor.pdf-reader");
        assert!(center.viewer_lease_current(&lease) && size == pdf80.len() as u64);

        let owner = CancelToken::new();
        source.revoke_with(&owner).unwrap();
        let mut left =
            DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();
        let mut right =
            DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();

        if let Some(engine) = &engine {
            let show = |view: &mut DocumentView, num: u32| {
                let req = view.request(PageTarget::Number(num))?;
                let res = engine.render(&req);
                view.commit(req.finish(res))
            };
            let mut rendered = true;
            for (view, num) in [(&mut left, 3u32), (&mut right, 80u32)] {
                if let Err(err) = show(view, num) {
                    if err == DocumentError::Render
                        && host::allow_missing_system_pdf_backend_in_tests()
                    {
                        rendered = false;
                        break;
                    }
                    panic!("render page {num} failed unexpectedly: {err:?}");
                }
                let p = view.page().unwrap();
                assert_eq!((p.page, p.count, p.width, p.height), (num, 80, 2048, 1024));
                assert_eq!(p.text, PageText::Extracted(format!("Page {num}")));
            }
            if rendered {
                show(&mut left, 2).unwrap();
                assert_eq!(
                    (left.page().unwrap().width, left.page().unwrap().height),
                    (1024, 2048)
                );
                show(&mut left, 1).unwrap();
                assert_eq!(
                    (&left.page().unwrap().text, right.page().unwrap().page),
                    (&PageText::Unavailable, 80)
                );
            }
        }

        owner.cancel();
        assert!(left.page().is_none() && right.page().is_none());
        assert_eq!(
            left.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
        assert!(center.release_viewer_lease(&lease) && !center.viewer_lease_current(&lease));
    }

    let open_local =
        |c: &mut PluginCenter, w| open_pdf_via_viewer(c, Origin::Local(local_pdf.clone()), w);
    for (win, change) in [
        (30, Change::Disable),
        (31, Change::Revoke(Capability::ReadSelectedResource)),
    ] {
        let (lease, source, size, expires) = open_local(&mut center, win).unwrap();
        let owner = CancelToken::new();
        source.revoke_with(&owner).unwrap();
        let mut active_view =
            DocumentView::open(source.grant(ReadPurpose::Open, 0..size, expires).unwrap()).unwrap();
        let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        assert!(
            center.apply(ProfileMode::Normal, &snap, change)
                && !center.viewer_lease_current(&lease)
        );
        owner.cancel();
        assert_eq!(
            active_view.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
        center.release_viewer_lease(&lease);
    }

    let (lease, source, _, _) = open_local(&mut center, 32).unwrap();
    store
        .set_suspended(&store.selected("vendor.pdf-reader").unwrap().unwrap(), true)
        .unwrap();
    scan(&mut center, &root);
    assert!(!center.viewer_lease_current(&lease));
    source.revoke_all();
    for (idx, origin) in three_origins(3).into_iter().enumerate() {
        assert_eq!(
            open_pdf_via_viewer(&mut center, origin, 33 + idx as u64).err(),
            Some(EMPTY)
        );
    }
    let suspended = store.selected("vendor.pdf-reader").unwrap().unwrap();
    assert!(suspended.suspended());
    store.set_suspended(&suspended, false).unwrap();
    scan(&mut center, &root);
    let (restored_lease, restored_src, _, _) = open_local(&mut center, 36).unwrap();
    assert!(center.viewer_lease_current(&restored_lease));
    restored_src.revoke_all();
    center.release_viewer_lease(&restored_lease);

    let retire_pdf = |center: &mut PluginCenter, win: u64, revoke: bool| {
        let (lease, source, _, _) = open_local(center, win).unwrap();
        let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let selected = center.selected_release(KEY, &snap).unwrap();
        let (center_store, _) = center.installer(KEY, &snap).unwrap();
        assert!(
            center.retire_selection(KEY, &snap, &selected, revoke)
                && !center.viewer_lease_current(&lease)
        );
        source.revoke_all();
        (selected, center_store.unwrap())
    };
    let (selected, center_store) = retire_pdf(&mut center, 40, false);
    center_store.uninstall(&selected).unwrap();
    scan(&mut center, &root);
    for (win, origin) in [
        (41, Origin::Local(local_pdf.clone())),
        (
            42,
            Origin::Authorized(webdav_pdf_source(&pdf80, 4), "remote.pdf".into()),
        ),
    ] {
        assert_eq!(
            open_pdf_via_viewer(&mut center, origin, win).err(),
            Some(EMPTY)
        );
    }
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf80);
    assert_eq!(fs::read(&extless_pdf).unwrap(), pdf80);

    install_pdf_v1(&root, &trust).unwrap();
    scan(&mut center, &root);
    let _ = retire_pdf(&mut center, 50, true);
    trust.persist_revocations(&store).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        open_pdf_via_viewer(&mut center, Origin::Local(local_pdf.clone()), 51).err(),
        Some(EMPTY)
    );
    assert!(matches!(
        install_pdf_v1(&root, &trust),
        Err(InstallError::Revoked)
    ));
    let restarted_trust = LocalTrust::default();
    restarted_trust.restore_revocations(&store).unwrap();
    assert!(matches!(
        restarted_trust.verify("vendor.pdf-reader", "0.0.1"),
        Err(InstallError::Revoked)
    ));

    let v2 = pdf_viewer_v2();
    install_pdf_viewer(
        &root,
        &trust,
        "0.0.2",
        &v2,
        PDF_VIEWER_V2_SHA,
        &PDF_VIEWER_V2_SIG,
    )
    .unwrap();
    scan(&mut center, &root);
    for (idx, origin) in three_origins(5).into_iter().enumerate() {
        let (v2_lease, v2_src, _, _) =
            open_pdf_via_viewer(&mut center, origin, 60 + idx as u64).unwrap();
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

    let batch = LocalBatch::route([LocalInput::File(opaque_pdf.clone())]);
    assert_eq!(
        (
            batch.items().len(),
            batch.items()[0].intent(),
            batch.start_row()
        ),
        (1, OpenIntent::Unknown, None)
    );
    let direct_path = batch.items()[0].path().unwrap().to_path_buf();

    let mut empty_center = PluginCenter::for_profile(ProfileMode::Normal);
    scan(&mut empty_center, &root);
    assert!(
        collect_empty(&mut empty_center, Origin::Local(direct_path.clone()), 70)
            .contains("没有适用于此项的已核验查看器")
    );
    empty_center.take_runner().shutdown().unwrap();

    let trust = LocalTrust::default();
    install_pdf_v1(&root, &trust).unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);
    let (lease, source, size, _) =
        open_pdf_via_viewer(&mut center, Origin::Local(direct_path), 71).unwrap();
    assert!(size == pdf.len() as u64 && center.viewer_lease_current(&lease));
    source.revoke_all();
    assert!(center.release_viewer_lease(&lease) && !center.viewer_lease_current(&lease));
    assert_eq!(fs::read(&opaque_pdf).unwrap(), pdf);
    center.take_runner().shutdown().unwrap();

    let script_manifest = parse_manifest(
        br#"{
            "id": "vendor.script-pdf-viewer", "name": "Script PDF Viewer", "version": "0.0.1",
            "api_version": "0.0.10", "protocol": 2, "abi": 2, "entry": "plugin.js",
            "permissions": ["read_selected_resource"],
            "viewer": { "experiment": 1, "extensions": ["pdf"], "magic_hex": "255044462d" }
        }"#,
    )
    .unwrap();
    assert!(script_manifest.supports_viewer() && supports_viewer(&script_manifest));
}

#[test]
fn pdf_handoff_rejects_short_percent_prefix_viewers_and_accepts_extended_pdf_magic() {
    use crate::ui::plugins::test_package::{KEY as PKG_KEY, SignedScriptEnv, stored_zip};

    let make_viewer_zip = |id: &str, name: &str, ext: &str, magic_hex: Option<&str>| {
        let viewer = match magic_hex {
            Some(hex) => serde_json::json!({
                "experiment": 1,
                "extensions": [ext],
                "magic_hex": hex
            }),
            None => serde_json::json!({
                "experiment": 1,
                "extensions": [ext]
            }),
        };
        let manifest = serde_json::json!({
            "id": id,
            "version": "0.0.1",
            "name": name,
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["read_selected_resource"],
            "viewer": viewer
        });
        let script = br#"export async function open(view) {
  const raw = await view.resource.readText({ maxBytes: 128 });
  return view.ui.text(raw.trim() || "ok");
}
"#;
        stored_zip(&[
            ("plugin.json", manifest.to_string().as_bytes()),
            ("plugin.js", script),
        ])
    };

    let mut env = SignedScriptEnv::new();
    // Counterexamples: 1-byte "%", 4-byte "%PDF", and extension-only ["pdf"] MUST NOT match PDF handoff.
    env.install_archive(
        "vendor.ps-viewer",
        "0.0.1",
        &make_viewer_zip("vendor.ps-viewer", "PS Viewer", "ps", Some("25")),
    );
    env.install_archive(
        "vendor.prefix4-viewer",
        "0.0.1",
        &make_viewer_zip(
            "vendor.prefix4-viewer",
            "Prefix4 Viewer",
            "p4",
            Some("25504446"),
        ),
    );
    env.install_archive(
        "vendor.ext-only-pdf",
        "0.0.1",
        &make_viewer_zip("vendor.ext-only-pdf", "Ext Only PDF", "pdf", None),
    );
    // Controls + extended magic counterexample: exact 5-byte "%PDF-" and 7-byte "%PDF-1.".
    env.install_archive(
        "vendor.pdf5-viewer",
        "0.0.1",
        &make_viewer_zip(
            "vendor.pdf5-viewer",
            "PDF5 Viewer",
            "pdf",
            Some("255044462d"),
        ),
    );
    env.install_archive(
        "vendor.pdf1-viewer",
        "0.0.1",
        &make_viewer_zip(
            "vendor.pdf1-viewer",
            "PDF1 Viewer",
            "pdf",
            Some("255044462d312e"),
        ),
    );

    // 1. Opening a PostScript file with the 1-byte "25" viewer MUST NOT trigger PDF handoff or lease.
    let ps_path = env.root.join("sample.ps");
    fs::write(&ps_path, b"%!PS-Adobe-3.0\nshowpage\n").unwrap();
    let (ps_list, ps_lease, ps_page) = execution::tests::run_viewer_display(
        &mut env.center,
        PKG_KEY,
        Origin::Local(ps_path),
        601,
        Instant::now() + Duration::from_secs(60),
        |offers| {
            offers
                .iter()
                .position(|o| o.owner().id() == "vendor.ps-viewer")
        },
    )
    .unwrap();
    assert!(matches!(ps_page, ViewerResult::Display { .. }));
    assert!(!PluginCenter::is_pdf_offer(&ps_list.offers[ps_list.row]));
    assert!(
        env.center
            .take_pdf_lease(PKG_KEY, &ps_lease, &ps_list.offers[ps_list.row])
            .is_err(),
        "IR-018: 1-byte `25` non-PDF viewer must NOT be granted a native PDF PluginLease"
    );
    assert!(env.center.release_activation(&ps_lease.id));

    // 2. Opening a %PDF-1.7 file: 4-byte "%PDF" & extension-only viewers are rejected by
    //    `is_pdf_offer`/`take_pdf_lease`, while both 5-byte "%PDF-" and 7-byte "%PDF-1." succeed.
    let pdf_path = env.root.join("sample.pdf");
    fs::write(&pdf_path, b"%PDF-1.7\n1 0 obj<<>>endobj\n%%EOF\n").unwrap();
    for (win, rejected_id) in [
        (602u64, "vendor.prefix4-viewer"),
        (603, "vendor.ext-only-pdf"),
    ] {
        let (list, lease, page) = execution::tests::run_viewer_display(
            &mut env.center,
            PKG_KEY,
            Origin::Local(pdf_path.clone()),
            win,
            Instant::now() + Duration::from_secs(60),
            |offers| offers.iter().position(|o| o.owner().id() == rejected_id),
        )
        .unwrap();
        assert!(matches!(page, ViewerResult::Display { .. }));
        assert!(
            !PluginCenter::is_pdf_offer(&list.offers[list.row]),
            "{rejected_id} must not qualify for native PDF handoff"
        );
        assert!(
            env.center
                .take_pdf_lease(PKG_KEY, &lease, &list.offers[list.row])
                .is_err(),
            "{rejected_id} must not receive a native PDF PluginLease"
        );
        assert!(env.center.release_activation(&lease.id));
    }

    for (win, accepted_id) in [(604u64, "vendor.pdf5-viewer"), (605, "vendor.pdf1-viewer")] {
        let (pdf_list, pdf_lease, pdf_page) = execution::tests::run_viewer_display(
            &mut env.center,
            PKG_KEY,
            Origin::Local(pdf_path.clone()),
            win,
            Instant::now() + Duration::from_secs(60),
            |offers| offers.iter().position(|o| o.owner().id() == accepted_id),
        )
        .unwrap();
        assert!(matches!(pdf_page, ViewerResult::Display { .. }));
        assert!(
            PluginCenter::is_pdf_offer(&pdf_list.offers[pdf_list.row]),
            "{accepted_id} must qualify for native PDF handoff"
        );
        let handed = env
            .center
            .take_pdf_lease(PKG_KEY, &pdf_lease, &pdf_list.offers[pdf_list.row])
            .unwrap_or_else(|e| panic!("{accepted_id} must receive a PDF PluginLease: {e}"));
        assert!(env.center.viewer_lease_current(&handed));
        assert!(env.center.release_viewer_lease(&handed));
        assert!(!env.center.viewer_lease_current(&handed));
    }
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn s4_webdav_pdf_clear_releases_plugin_lease_and_preserves_error_modal() {
    use crate::ui::{document::lease_requires_revoke, plugins::catalog::Change};
    use iris_plugin_host::Capability;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let trust = LocalTrust::default();
    install_pdf_v1(&root, &trust).unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &root);

    let pdf = crate::platform::pdf::fixture::sample(2);
    let source = webdav_pdf_source(&pdf, 1);
    let (lease, authorized, _, _) = open_pdf_via_viewer(
        &mut center,
        Origin::Authorized(source, "remote.pdf".into()),
        610,
    )
    .unwrap();

    // Active document holds a live lease -> does not require revoke while plugin is enabled.
    let mut lease_slot = Some(lease);
    assert!(center.viewer_lease_current(lease_slot.as_ref().unwrap()));
    assert_eq!(center.inspect(|_, s| s.len()), Some(1));
    assert!(!lease_requires_revoke(
        lease_slot.as_ref(),
        Some(KEY),
        |l| center.viewer_lease_current(l),
    ));
    assert!(lease_requires_revoke(
        lease_slot.as_ref(),
        Some((999, 999)),
        |l| center.viewer_lease_current(l),
    ));

    // S4 WebDAV source revocation triggers Document::clear_document -> takes & releases lease
    // immediately while leaving the error dialog visible until user closes it.
    authorized.revoke_all();
    let retired = lease_slot.take().expect("active document owns lease");
    assert!(center.release_viewer_lease(&retired));
    assert!(!center.viewer_lease_current(&retired));
    assert_eq!(center.inspect(|_, s| s.len()), Some(0));
    // Once cleared (`lease_slot == None`), `check_document_lease` must NOT misclassify
    // the remaining error dialog as PLUGIN_REVOKED (which would clobber the real error).
    assert!(!lease_requires_revoke(
        lease_slot.as_ref(),
        Some(KEY),
        |l| center.viewer_lease_current(l),
    ));
    // Subsequent tear_down_document (user clicks Close) sees `None` and is idempotent.
    assert!(lease_slot.take().is_none());

    // Normal control: revoking the PDF viewer plugin on an active document STILL triggers revoke.
    let source2 = webdav_pdf_source(&pdf, 2);
    let (lease2, authorized2, _, _) = open_pdf_via_viewer(
        &mut center,
        Origin::Authorized(source2, "remote2.pdf".into()),
        611,
    )
    .unwrap();
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&lease2.owner));
    assert!(center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::ReadSelectedResource)
    ));
    assert!(lease_requires_revoke(Some(&lease2), Some(KEY), |l| {
        center.viewer_lease_current(l)
    }));
    authorized2.revoke_all();
    let _ = center.release_viewer_lease(&lease2);
    center.take_runner().shutdown().unwrap();
}
