use super::*;
use iris_base::rt::CancelToken;
use iris_plugin_host::{ProfileMode, catalog::bundled::Bundled};
use std::fs;

#[test]
fn matching_local_claims_never_approve_or_run_the_distribution() {
    let inventory = Bundled::embedded(ProfileMode::Normal).unwrap();
    let package = &inventory.packages()[0];
    let manifest = package.manifest();
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = root.join("plugins");
    fs::create_dir(&store).unwrap();
    let path = store.join(format!("{}.json", manifest.id));
    let mut changed = package.sha256();
    changed[0] ^= 1;
    for (version, digest, expected) in [
        ("0.0.999", package.sha256(), "同名安装记录对应其他包"),
        (manifest.version.as_str(), changed, "同名安装记录对应其他包"),
        (
            manifest.version.as_str(),
            package.sha256(),
            "安装记录未通过核验",
        ),
    ] {
        let record = serde_json::json!({
            "id":manifest.id, "current":version, "previous":null, "pinned":true,
            "versions":{(version):digest},
            "source":{"publisher":"unreviewed", "repository":"not/a-proof", "official":true}
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &bytes).unwrap();
        let scan = center
            .scan_request((7, 8))
            .unwrap()
            .open(&root)
            .unwrap()
            .read(&CancelToken::new())
            .unwrap();
        assert!(center.reconcile(scan));
        let (status, approval, installed) = center.bundled_status(package);
        assert!(!installed);
        assert!(status.contains(expected), "{status}");
        assert_eq!(approval, Err(InstallError::Untrusted));
        assert!(status.contains("未授权，未运行"));
        assert!(!status.contains("unreviewed") && !status.contains("not/a-proof"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(center.sessions.is_empty() && center.index.declarations().next().is_none());
    }
}
