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

#[test]
fn opening_a_fresh_profile_needs_no_scan_job_or_installation_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let writer = block_on(ProfileWorker::start(
        tmp.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = writer.client();
    let mut center = PluginCenter::new(Mode::Normal);
    let path = root(&client).join("plugins");
    assert!(!path.exists());
    let Opened::Empty(empty) = scan(&client, &center) else {
        panic!("nothing to dispatch to the archive worker")
    };
    assert_eq!(empty.reopens, 0);
    assert!(!center.reconcile(empty));
    assert!(!path.exists());
    let first = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(first.items.is_empty() && first.offers.is_empty());
    assert!(
        center
            .installer((client.profile_id(), client.session_id()), &first)
            .is_some()
    );

    fs::create_dir(&path).unwrap();
    assert!(!refresh(&client, &mut center, 0));
    assert!(center.current(ProfileMode::Normal, &first));
    assert!(
        center
            .inspect(|index, sessions| { index.declarations().len() == 0 && sessions.is_empty() })
            .unwrap()
    );
    assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    writer.shutdown().unwrap();
    let cancel = CancelToken::new();
    let scope = (client.profile_id(), client.session_id());
    drop(Loading {
        cancel: cancel.clone(),
        scope: Some(scope),
        label: "",
    });
    let request = center.scan_request(scope).unwrap();
    assert!(matches!(
        block_on(open_store(&client, request, &cancel)),
        Err(CANCELLED)
    ));
}

#[test]
fn a_hundred_records_reopen_only_the_approved_package_and_leave_it_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let writer = block_on(ProfileWorker::start(
        tmp.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = writer.client();
    let directory = root(&client);
    // Reuse one existing signed installation. The other 99 records refer
    // to the same digest under unapproved identities. None can claim it.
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
    assert!(item.permissions.iter().all(|(_, grant)| !grant.granted()));
    assert!(
        checked
            .inspect(|index, sessions| index.declarations().len() == 1 && sessions.is_empty())
            .unwrap()
    );
    assert!(!refresh(&client, &mut checked, 1));
    assert!(checked.current(ProfileMode::Normal, &disabled));
    drop(checked);
    writer.shutdown().unwrap();

    // Reopening the ordinary profile never restores the test approval.
    let writer = block_on(ProfileWorker::start(
        tmp.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = writer.client();
    let mut center = PluginCenter::new(Mode::Normal);
    let start = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(start.items.is_empty() && start.offers.is_empty());
    assert!(refresh(&client, &mut center, 0));
    let page = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert_eq!(page.items.len(), 100);
    assert_eq!(page.page().len(), PAGE_SIZE);
    assert!(
        page.items
            .iter()
            .all(|item| item.status == Status::Unverified
                && !item.can_disable()
                && item.owner.registration().is_none())
    );
    assert!(page.offers.is_empty());
    assert!(
        center
            .inspect(|index, sessions| index.declarations().len() == 0 && sessions.is_empty())
            .unwrap()
    );
    assert!(!refresh(&client, &mut center, 0));
    assert!(center.current(ProfileMode::Normal, &page));

    assert_eq!(fs::read(path.join("sample.viewer.json")).unwrap(), original);
    writer.shutdown().unwrap();
}
