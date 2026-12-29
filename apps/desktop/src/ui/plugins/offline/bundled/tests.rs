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
    for (text, fields) in details.iter().zip(&expected) {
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
    assert!(details[0].contains("已撤销，拒绝安装"));
    assert!(details[1].contains("缺少匹配的官方签名审批"));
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
        assert!(details[0].contains(reason));
        assert!(!details[0].contains("索引一致") && !details[0].contains("有效至"));
    }
}
