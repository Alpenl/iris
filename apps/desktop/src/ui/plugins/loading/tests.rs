//! The same profile writer, store request and page projection as the normal
//! plugin manager. No window, engine or devtools approval is required.
use super::*;
use crate::{
    profile::ProfileWorker,
    startup::Mode,
    ui::plugins::{PluginCenter, Status, catalog::PAGE_SIZE, viewers},
};
use futures::executor::block_on;
use std::{fs, path::PathBuf};

fn root(client: &ProfileClient) -> PathBuf {
    let pending = client
        .submit(|db| db.profile().root().unwrap().to_owned())
        .unwrap();
    block_on(pending.recv()).unwrap()
}

fn scan(client: &ProfileClient, center: &PluginCenter) -> Opened {
    let request = center
        .scan_request((client.profile_id(), client.session_id()))
        .unwrap();
    block_on(open_store(client, request, &CancelToken::new())).unwrap()
}

fn refresh(client: &ProfileClient, center: &mut PluginCenter, reopens: usize) -> bool {
    let Opened::Check(request) = scan(client, center) else {
        panic!("a present store must be checked off the profile writer")
    };
    let scan = request.read(&CancelToken::new()).unwrap();
    assert_eq!(scan.reopens, reopens);
    center.reconcile(scan)
}

fn start_worker(path: &std::path::Path) -> (ProfileWorker, ProfileClient) {
    let w = block_on(ProfileWorker::start(path.to_owned(), ProfileMode::Normal)).unwrap();
    let c = w.client();
    (w, c)
}

#[test]
fn opening_a_fresh_profile_needs_no_scan_job_or_installation_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let (writer, client) = start_worker(tmp.path());
    let mut center = PluginCenter::new(Mode::Normal);
    let path = root(&client).join("plugins");
    assert!(!path.exists());
    let Opened::Empty(empty) = scan(&client, &center) else {
        panic!("nothing to dispatch to the archive worker")
    };
    assert_eq!(empty.reopens, 0);
    assert!(!center.reconcile(empty) && !path.exists());
    let first = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let scope = (client.profile_id(), client.session_id());
    assert!(
        first.items.is_empty()
            && first.offers.is_empty()
            && center.installer(scope, &first).is_some()
    );

    fs::create_dir(&path).unwrap();
    assert!(!refresh(&client, &mut center, 0) && center.current(ProfileMode::Normal, &first));
    assert!(
        center
            .inspect(|i, s| i.declarations().len() == 0 && s.is_empty())
            .unwrap()
    );
    assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    writer.shutdown().unwrap();
    let cancel = CancelToken::new();
    drop(Loading {
        cancel: cancel.clone(),
        scope: Some(scope),
        label: "",
        pending: None,
    });
    let request = center.scan_request(scope).unwrap();
    assert!(matches!(
        block_on(open_store(&client, request, &cancel)),
        Err(CANCELLED)
    ));
}

#[test]
fn pending_open_preserves_target_intent_until_taken_and_cancels_on_drop() {
    let cancel = CancelToken::new();
    let mut loading = Loading {
        cancel: cancel.clone(),
        scope: Some((4, 9)),
        label: "正在核验…",
        pending: Some(PendingOpen::Uninstall("example.content-reader".into())),
    };
    assert!(!cancel.is_cancelled());
    assert_eq!(
        loading.pending.take(),
        Some(PendingOpen::Uninstall("example.content-reader".into()))
    );
    assert_eq!(loading.pending, None);
    for next in [
        PendingOpen::PackageReview,
        PendingOpen::InputArchive {
            revision: 17,
            row: 1,
        },
        PendingOpen::Bundled("iris.guides".into()),
        PendingOpen::Enable("example.viewer".into()),
        PendingOpen::Select("example.slate-minimal".into()),
    ] {
        loading.pending = Some(next.clone());
        assert_eq!(loading.pending, Some(next));
    }
    drop(loading);
    assert!(cancel.is_cancelled());
}

#[test]
fn a_hundred_records_reopen_only_the_approved_package_and_leave_it_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let (writer, client) = start_worker(tmp.path());
    let directory = root(&client);
    let (_, trust) = viewers::tests::installed(&directory);
    let path = directory.join("plugins");
    let original = fs::read(path.join("sample.viewer.json")).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    for i in 1..100 {
        let id = format!("sample.sleeper{i:02}");
        record["id"] = id.clone().into();
        fs::write(
            path.join(format!("{id}.json")),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
    let mut checked = PluginCenter::with_trust(ProfileMode::Normal, trust);
    assert!(refresh(&client, &mut checked, 1));
    let disabled = checked.snapshot(
        ProfileMode::Normal,
        Filters {
            status: Status::Disabled,
            ..Filters::default()
        },
        None,
    );
    assert_eq!(disabled.items.len(), 1);
    let item = disabled.current().unwrap();
    assert_eq!(item.owner.id(), "sample.viewer");
    assert!(
        activation_review(&checked, &disabled, "sample.viewer")
            .unwrap_err()
            .contains("打开文件后选择此查看器")
    );
    assert!(activation_review(&checked, &disabled, "other.viewer").is_err());
    assert!(item.permissions.iter().all(|(_, grant)| !grant.granted()));
    assert!(
        checked
            .inspect(|i, s| i.declarations().len() == 1 && s.is_empty())
            .unwrap()
    );
    assert!(!refresh(&client, &mut checked, 1) && checked.current(ProfileMode::Normal, &disabled));
    #[cfg(feature = "devtools")]
    {
        let scope = (client.profile_id(), client.session_id());
        assert!(disabled.offers.is_empty());
        assert!(checked.revoke_fixture(scope, &disabled));
        assert!(!checked.revoke_fixture(scope, &disabled));
        assert!(
            checked
                .inspect(|index, _| index.declarations().next().is_none())
                .unwrap()
        );
    }
    drop(checked);
    writer.shutdown().unwrap();

    let (writer, client) = start_worker(tmp.path());
    let mut center = PluginCenter::new(Mode::Normal);
    let start = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(start.items.is_empty() && start.offers.is_empty() && refresh(&client, &mut center, 0));
    let page = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert_eq!((page.items.len(), page.page().len()), (100, PAGE_SIZE));
    assert!(page.items.iter().all(|it| {
        it.status == Status::Unverified && !it.can_disable() && it.owner.registration().is_none()
    }));
    assert!(page.offers.is_empty());
    assert!(
        center
            .inspect(|i, s| i.declarations().len() == 0 && s.is_empty())
            .unwrap()
    );
    assert!(!refresh(&client, &mut center, 0) && center.current(ProfileMode::Normal, &page));
    assert_eq!(fs::read(path.join("sample.viewer.json")).unwrap(), original);
    writer.shutdown().unwrap();
}

#[test]
fn cancel_on_drop_aborts_source_provider_scan_when_task_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let (writer, client) = start_worker(tmp.path());
    let center = PluginCenter::new(Mode::Normal);
    let scope = (client.profile_id(), client.session_id());

    let token = CancelToken::new();
    let guard = CancelOnDrop(token.clone());
    assert!(!token.is_cancelled());

    // Dropping a future that owns `CancelOnDrop` (e.g., closing the Sources panel while
    // `scan_source_providers` is pending) cancels the token immediately before or mid-poll.
    let pending = async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    };
    assert!(!token.is_cancelled());
    drop(pending);
    assert!(token.is_cancelled());

    let request = center.scan_request(scope).unwrap();
    assert!(matches!(
        block_on(open_store(&client, request, &token)),
        Err(CANCELLED)
    ));
    writer.shutdown().unwrap();
}
