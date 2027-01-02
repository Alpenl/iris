use super::*;
use crate::ui::plugins::{Filters, offline::ordinary};
use iris_plugin_host::catalog::LocalTrust;

#[test]
fn ordinary_profiles_can_inspect_without_enabling_plugins() {
    let trust = LocalTrust::default();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let scope = (7, 8);
    let scan = center
        .scan_request(scope)
        .unwrap()
        .open(&root)
        .unwrap()
        .read(&CancelToken::new())
        .unwrap();
    assert!(!center.reconcile(scan));
    let snapshot = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(ordinary(false, &snapshot));
    assert!(!ordinary(true, &snapshot));
    assert!(center.installer(scope, &snapshot).is_some());
    assert!(center.installer((7, 9), &snapshot).is_none());
    let mut listing = snapshot.clone();
    listing.directory = Some(Vec::new().into());
    assert!(!ordinary(false, &listing));
    assert!(center.installer(scope, &listing).is_none());
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let snapshot = center.snapshot(mode, Filters::default(), None);
        assert!(center.bundled_summaries(mode, false).is_empty());
        assert!(
            PluginCenter::for_profile(mode)
                .bundled_summaries(ProfileMode::Normal, true)
                .is_empty()
        );
        assert!(!ordinary(false, &snapshot));
        assert!(center.installer(scope, &snapshot).is_none());
    }
    let inventory = inspect(&CancelToken::new()).unwrap();
    let expected = inventory
        .packages()
        .iter()
        .map(|package| {
            let manifest = package.manifest();
            [
                manifest.id.clone(),
                format!("版本 {}", manifest.version),
                format!("API {}", manifest.api_version.as_ref().unwrap()),
                grouped(&hex_encode(&package.sha256())),
                grouped(&hex_encode(&package.content_sha256())),
            ]
        })
        .collect::<Vec<_>>();
    let details = describe(&center, Ok(inventory));
    assert_eq!(details.len(), 2);
    for (row, fields) in details.iter().zip(&expected) {
        assert!(row.candidate().is_none());
        let text = row.label();
        for field in fields {
            assert!(text.contains(field));
        }
        assert!(text.contains("播放器随附") && text.contains("声明权限"));
        assert!(text.contains("缺少匹配的官方签名审批，拒绝安装"));
        assert!(text.contains("未联网查询最新撤销状态"));
        assert!(text.contains("未安装此包，未授权，未运行"));
        assert!(!text.contains("已授权") && !text.contains("运行中"));
    }
    let inventory = inspect(&CancelToken::new()).unwrap();
    let first = inventory.packages()[0].manifest();
    trust.revoke_version(&first.id, &first.version);
    let details = describe(&center, Ok(inventory));
    assert!(details[0].label().contains("已撤销，拒绝安装"));
    assert!(details[1].label().contains("缺少匹配的官方签名审批"));
    assert!(center.current(ProfileMode::Normal, &snapshot));
    assert!(!root.join("plugins").exists());
    center.edit(|_, _| ()).unwrap();
    assert!(center.installer(scope, &snapshot).is_none());
    assert!(
        center
            .inspect(|index, sessions| index.declarations().next().is_none() && sessions.is_empty())
            .unwrap()
    );
}

#[test]
fn cancellation_and_catalog_failures_never_show_partial_success() {
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        inspect(&cancel).err(),
        Some(CatalogError::Install(InstallError::Stale))
    );
    let center = PluginCenter::for_profile(ProfileMode::Normal);
    for (error, reason) in [
        (CatalogError::InvalidChecksums, "摘要不匹配"),
        (CatalogError::InvalidDirectory, "随附索引无效"),
        (CatalogError::Mismatch, "随附索引无效"),
        (CatalogError::IncompatibleApi, "不支持"),
        (CatalogError::Install(InstallError::Archive), "无法核验"),
    ] {
        let details = describe(&center, Err(error));
        assert_eq!(details.len(), 1);
        assert!(details[0].id().is_none() && details[0].candidate().is_none());
        assert!(details[0].label().contains(reason));
        assert!(!details[0].label().contains("索引一致") && !details[0].label().contains("有效至"));
    }
}

#[test]
fn ordinary_delivery_requires_separate_install_activation_and_grant_then_respects_revocation() {
    use super::super::{
        SignedRelease,
        package::{Input, Management, Review, Source},
        restore_plugin_trust, restore_trust,
    };
    use crate::ui::plugins::{
        Change, Status,
        catalog::{Lease, Purpose},
        test_package::authority,
    };
    use iris_data::Profile;
    use iris_plugin_host::{
        Capability,
        grants::{Access, Requester, Scope},
        install::ReleaseVerifier,
    };
    use std::time::{Duration, Instant};

    let cancel = CancelToken::new();
    for package in inspect(&cancel).unwrap().packages() {
        let id = &package.manifest().id;
        let version = &package.manifest().version;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let scope = (profile.id(), profile.session_id());
        let issuer = authority::Issuer::new();
        let manifest = serde_json::to_vec(&issuer.claim(package)).unwrap();
        let signature = issuer.0.sign(&manifest);
        let signed = [SignedRelease {
            publisher_key: issuer.key(),
            manifest: &manifest,
            signature: signature.as_ref().try_into().unwrap(),
        }];
        let trust = restore_trust(&profile, &signed);
        assert!(trust.verify(id, version).unwrap().source.official);
        for normal in [false, true] {
            assert_eq!(
                restore_plugin_trust(&profile, normal)
                    .verify(id, version)
                    .err(),
                Some(InstallError::Untrusted)
            );
        }
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        let scan = |center: &mut PluginCenter| {
            let current = center
                .scan_request(scope)
                .unwrap()
                .open(profile.root().unwrap())
                .unwrap()
                .read(&cancel)
                .unwrap();
            center.reconcile(current);
            center.snapshot(ProfileMode::Normal, Filters::default(), None)
        };
        let empty = scan(&mut center);
        let rows = describe(&center, inspect(&cancel));
        assert_eq!(rows.iter().filter(|r| r.candidate().is_some()).count(), 1);
        let candidate = rows
            .iter()
            .find(|r| r.id() == Some(id))
            .unwrap()
            .candidate()
            .unwrap();
        let review = |center: &PluginCenter| {
            let (store, local) = center.installer(scope, &empty).unwrap();
            Source::open(&profile, scope, store, local, &cancel)
                .unwrap()
                .review(Input::Embedded(candidate.clone()), &cancel)
                .unwrap()
        };
        let declined = review(&center);
        assert_eq!(declined.labels(), ("核对离线安装", "仅安装，不授权"));
        assert_eq!(declined.installed_id(), Some(id.as_str()));
        let summary = declined.summary();
        for text in [
            "官方来源 · isolated/player",
            "审批时间",
            "声明权限",
            "可选依赖 · 无",
            "安装不会运行插件",
        ] {
            assert!(summary.contains(text), "{summary}");
        }
        assert!(!summary.contains("社区来源"));
        drop(declined);
        assert!(scan(&mut center).items.is_empty());
        review(&center).apply(&profile, &cancel).unwrap();
        let installed = scan(&mut center);
        let item = installed.current().unwrap();
        let owner = item.owner.registration().unwrap().clone();
        assert_eq!(item.owner.id(), id);
        assert_eq!(item.status, Status::Disabled);
        assert_eq!(
            crate::ui::plugins::loading::activation_review(&center, &installed, id),
            Ok(Action::ReviewRun)
        );
        assert!(item.permissions.iter().all(|(_, grant)| !grant.granted()));
        assert!(center.bundled_status(package).2);
        assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
        assert!(
            describe(&center, inspect(&cancel))
                .iter()
                .all(|row| row.candidate().is_none())
        );
        let offer = installed
            .offers
            .iter()
            .find(|offer| offer.purpose == Purpose::Notifications)
            .unwrap();
        let view = center.next_activation(&installed, scope, offer).unwrap();
        let access = Access::local(Capability::Notifications, Requester::User, view, 0);
        let (lease, session) = center
            .inspect(|index, _| {
                Lease::issue(
                    index,
                    &owner,
                    Scope::normal(scope.0, 1, view, 0),
                    Instant::now() + Duration::from_secs(30),
                    [access],
                )
            })
            .unwrap()
            .unwrap();
        center.publish_activation(view, &lease, session).unwrap();
        let active = scan(&mut center);
        assert!(active.current().unwrap().can_disable());
        assert!(crate::ui::plugins::loading::activation_review(&center, &active, id).is_err());
        for &(cap, grant) in &active.current().unwrap().permissions {
            assert_eq!(grant.granted(), cap == Capability::Notifications);
        }
        assert!(center.apply(
            ProfileMode::Normal,
            &active,
            Change::Revoke(Capability::Notifications)
        ));
        assert!(
            center
                .inspect(|index, sessions| sessions
                    .iter()
                    .all(|session| !lease.matches(index, session)))
                .unwrap()
        );
        let current = scan(&mut center);
        let selected = center.selected_release(scope, &current).unwrap();
        let (store, local) = center.installer(scope, &current).unwrap();
        let revoke = Review::manage(
            scope,
            store.unwrap(),
            local,
            selected.clone(),
            Management::Revoke,
        );
        assert!(center.retire_selection(scope, &current, &selected, revoke.revoking()));
        revoke.apply(&profile, &cancel).unwrap();
        let reopened = restore_trust(&profile, &signed);
        assert_eq!(
            issuer.approve(&reopened, &issuer.claim(package)),
            Err(InstallError::Revoked)
        );
        assert_eq!(
            package.check_release(&reopened).err(),
            Some(InstallError::Revoked)
        );
        let blocked = PluginCenter::with_trust(ProfileMode::Normal, reopened);
        assert!(
            describe(&blocked, inspect(&cancel))
                .iter()
                .all(|row| row.candidate().is_none())
        );
    }
}

#[test]
fn bundled_legacy_wasm_webdav_is_distinguished_from_script_source_provider_contract() {
    let center = PluginCenter::for_profile(ProfileMode::Normal);
    let inventory = inspect(&CancelToken::new()).unwrap();
    let webdav_pkg = inventory
        .packages()
        .iter()
        .find(|p| p.manifest().id == "iris.webdav")
        .expect("bundled iris.webdav");
    let guides_pkg = inventory
        .packages()
        .iter()
        .find(|p| p.manifest().id == "iris.guides")
        .expect("bundled iris.guides");

    // Frozen v0.0.13 Wasm archive is rejected by Next's script source-provider contract,
    // whereas the v0.0.14 script candidate under plugins/bundled/webdav satisfies it.
    assert!(!iris_plugin_host::webdav::declares_provider(
        webdav_pkg.manifest()
    ));
    let candidate_raw = include_bytes!("../../../../../../../plugins/bundled/webdav/plugin.json");
    let candidate_manifest = iris_plugin_host::manifest::parse_manifest(candidate_raw).unwrap();
    assert!(iris_plugin_host::webdav::declares_provider(
        &candidate_manifest
    ));
    assert!(legacy_wasm_source_provider(webdav_pkg.manifest()));
    assert!(!legacy_wasm_source_provider(guides_pkg.manifest()));
    assert!(!legacy_wasm_source_provider(&candidate_manifest));

    let rows = describe(&center, Ok(inventory));
    let webdav_row = rows.iter().find(|r| r.id() == Some("iris.webdav")).unwrap();
    let guides_row = rows.iter().find(|r| r.id() == Some("iris.guides")).unwrap();
    assert!(webdav_row.label().contains("来源兼容"));
    assert!(webdav_row.label().contains("0.0.14"));
    assert!(!guides_row.label().contains("来源兼容"));
}
