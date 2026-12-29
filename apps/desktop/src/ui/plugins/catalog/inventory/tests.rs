use super::*;
use crate::ui::plugins::catalog::{Change, Filters, PAGE_SIZE};
use iris_plugin_host::Capability;
use std::fs;

#[test]
fn retirement_drops_every_matching_session_but_not_a_peer_with_the_same_plugin_id() {
    use iris_plugin_host::grants::Scope;
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let mut peer = PluginCenter::for_profile(ProfileMode::Normal);
    let manifest =
        include_bytes!("../../../../../../../examples/plugins/content-reader/plugin.json");
    let owner = center.index.register(manifest).unwrap();
    let other = peer.index.register(manifest).unwrap();
    let mut sessions = vec![
        super::super::Session::enabled(owner.clone(), Scope::normal(1, 1, 1, 1)),
        super::super::Session::enabled(other.clone(), Scope::normal(2, 1, 1, 1)),
        super::super::Session::enabled(owner.clone(), Scope::normal(1, 2, 1, 1)),
    ];
    sessions[2].disable();
    let survivor = sessions[1].identity();
    retire(&mut center.index, &mut sessions, &owner);
    assert!(center.index.get(&owner).is_none());
    assert_eq!(sessions.len(), 1);
    assert!(survivor.belongs_to(&sessions[0]) && sessions[0].is_enabled(&other));
    assert!(peer.index.get(&other).is_some());
}

#[test]
fn an_untrusted_listing_cannot_disable_or_revoke_a_registered_plugin_with_its_id() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let owner = center
        .edit(|index, sessions| {
            let owner = index
                .register(include_bytes!(
                    "../../../../../../../examples/plugins/content-reader/plugin.json"
                ))
                .unwrap();
            sessions.push(super::super::Session::enabled(
                owner.clone(),
                iris_plugin_host::grants::Scope::normal(1, 1, 1, 1),
            ));
            owner
        })
        .unwrap();
    let directory: Rc<[Item]> = vec![Item {
        configurable: false,
        owner: Target::Listing(owner.id().to_owned()),
        detail: None,
        tags: vec![Tag::Tool],
        status: Status::Compatible,
        permissions: vec![(Capability::UiSidebar, Grant::Hint)],
    }]
    .into();
    let list = center.project(
        ProfileMode::Normal,
        Filters::default(),
        None,
        Some(directory.clone()),
    );
    assert!(!list.current().unwrap().can_disable());
    assert!(!center.apply(ProfileMode::Normal, &list, Change::Disable));
    assert!(!center.apply(
        ProfileMode::Normal,
        &list,
        Change::Revoke(Capability::UiSidebar)
    ));
    assert!(
        center
            .inspect(|_, sessions| sessions[0].is_enabled(&owner))
            .unwrap()
    );
    let filter = Filters {
        tag: Tag::Tool,
        status: Status::Granted,
    };
    assert!(
        center
            .project(ProfileMode::Normal, filter, None, Some(directory.clone()))
            .items
            .is_empty()
    );
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        let hidden = center.project(mode, Filters::default(), None, Some(directory.clone()));
        assert!(hidden.items.is_empty() && hidden.directory.is_none());
        assert!(
            PluginCenter::for_profile(mode)
                .scan_request((1, 1))
                .is_none()
        );
    }
}

#[test]
fn a_short_release_is_the_only_untrusted_version_text_exposed() {
    assert_eq!(version_label("0.0.6", true), "版本 0.0.6 · 已固定");
    for text in [
        "0.0.1+private",
        "/private/plugin",
        "token=example",
        "1.2.3.4",
        "12.45.",
    ] {
        assert_eq!(version_label(text, false), "本机选择记录");
    }
}

#[test]
fn discovery_uses_the_current_schema_without_granting_any_hints() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/registry.json")
        .canonicalize()
        .unwrap();
    let items = discover(&path, ProfileMode::Normal).unwrap();
    assert!(items.len() > PAGE_SIZE);
    let theme = items
        .iter()
        .find(|item| item.owner.id() == "community.slate")
        .unwrap();
    assert_eq!(theme.tags, [Tag::Theme]);
    assert_eq!(theme.permissions, [(Capability::UiTheme, Grant::Hint)]);
    assert!(theme.status == Status::Compatible);
    assert!(items.iter().all(|i| i.owner.registration().is_none()));
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        assert!(discover(&path, mode).is_err());
    }
}

#[test]
fn normal_store_is_read_only_and_untrusted_records_do_not_register() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let read = |center: &PluginCenter| {
        center
            .scan_request((7, 8))
            .unwrap()
            .open(&root)
            .unwrap()
            .read(&CancelToken::new())
            .unwrap()
    };
    let store = root.join("plugins");
    assert!(!center.reconcile(read(&center)));
    assert!(!store.exists());
    assert!(center.scan_request((7, 9)).is_none());
    assert!(center.scan_request((9, 8)).is_none());
    fs::create_dir(&store).unwrap();
    let selected = store.join("demo.local.json");
    let data = serde_json::json!({
        "id":"demo.local", "current":"0.0.2", "previous":null, "pinned":true,
        "versions":{"0.0.2": vec![1u8;32]},
        "source":{"publisher":"unreviewed","repository":"secret/repository","official":false},
    });
    let bytes = serde_json::to_vec(&data).unwrap();
    fs::write(&selected, &bytes).unwrap();
    assert!(center.reconcile(read(&center)));
    let summary = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let record = summary.current().unwrap();
    assert_eq!(record.owner.id(), "demo.local");
    assert_eq!(record.detail.as_deref(), Some("版本 0.0.2 · 已固定"));
    assert!(record.status == Status::Unverified && record.permissions.is_empty());
    assert!(record.owner.registration().is_none());
    assert!(!center.apply(ProfileMode::Normal, &summary, Change::Disable));
    assert!(
        center
            .inspect(|index, sessions| index.declarations().len() == 0 && sessions.is_empty())
            .unwrap()
    );
    assert!(!center.reconcile(read(&center)));
    assert!(center.current(ProfileMode::Normal, &summary));
    assert_eq!(fs::read(&selected).unwrap(), bytes);
    let token = CancelToken::new();
    token.cancel();
    assert!(
        center
            .scan_request((7, 8))
            .unwrap()
            .open(&root)
            .unwrap()
            .read(&token)
            .is_err()
    );
    let other = tempfile::tempdir().unwrap();
    assert!(
        center
            .scan_request((7, 8))
            .unwrap()
            .open(&other.path().canonicalize().unwrap())
            .is_err()
    );
    fs::remove_file(&selected).unwrap();
    assert!(center.reconcile(read(&center)));
    assert!(!center.current(ProfileMode::Normal, &summary));
    assert!(
        center
            .snapshot(ProfileMode::Normal, Filters::default(), None)
            .items
            .is_empty()
    );
}
