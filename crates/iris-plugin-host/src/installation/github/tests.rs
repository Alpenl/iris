use super::*;
use std::io::{Cursor, Write};

struct Rig {
    installer: Installer,
    resources: Resources,
    root: std::path::PathBuf,
}
impl Rig {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "iris-github-policy-{}",
            crate::installation::random_identity().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let resources = Resources::new().unwrap();
        let installer = Installer::new(root.clone(), resources.ledger.clone());
        Self {
            installer,
            resources,
            root,
        }
    }
    fn install(&mut self, source: GithubSourceRecord) -> Installed {
        Review::from_github(
            package("2.0.0", false),
            source,
            &self.installer,
            &self.resources,
            &CancelToken::new(),
        )
        .unwrap()
        .approve_with_cleanup(&mut self.installer, BTreeSet::new(), false, |_| {
            panic!("unexpected purge")
        })
        .unwrap()
    }
    fn apply(&self, bytes: Vec<u8>, manual: bool) -> Result<GithubUpgradeDecision, ErrorCode> {
        self.installer.apply_or_review_github_upgrade(
            bytes,
            source(),
            manual,
            &self.resources,
            &CancelToken::new(),
        )
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}
fn source() -> GithubSourceRecord {
    GithubSourceRecord {
        owner: "Owner".into(),
        repo: "Repo".into(),
        auto_update: true,
        pinned_tag: None,
        release_tag: Some("v3.0.0".into()),
        archive_sha256: Some("a".repeat(64)),
    }
}
fn package(version: &str, secrets: bool) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": "test.github", "name": "GitHub", "version": version,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2, "abi": 2, "entry": null,
        "permissions": if secrets { vec!["secrets"] } else { vec![] },
        "theme": {"name": "GitHub", "accent": "#4ea1ff"}
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.finish().unwrap().into_inner()
}
#[test]
fn github_automatic_policy_cancellation_and_manual_preservation() {
    for (auto_update, pinned_tag) in [
        (false, None),
        (true, Some("v2.0.0")),
        (false, Some("v2.0.0")),
    ] {
        let mut rig = Rig::new();
        rig.install(source());
        let mut prior = rig.installer.record("test.github").unwrap().unwrap();
        let gh = prior.github.as_mut().unwrap();
        gh.auto_update = auto_update;
        gh.pinned_tag = pinned_tag.map(str::to_owned);
        gh.release_tag = Some("v2.0.0".into());
        gh.archive_sha256 = Some("b".repeat(64));
        std::fs::write(
            rig.root.join("installed/test.github.json"),
            serde_json::to_vec(&prior).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            rig.apply(package("3.0.0", false), false),
            Err(ErrorCode::Cancelled)
        ));
        assert_eq!(
            rig.installer.record("test.github").unwrap(),
            Some(prior.clone())
        );
        let GithubUpgradeDecision::Applied { installed, .. } =
            rig.apply(package("3.0.0", false), true).unwrap()
        else {
            panic!("manual update not applied")
        };
        let gh = installed.github.as_ref().unwrap();
        assert_eq!(gh.auto_update, auto_update);
        assert_eq!(gh.pinned_tag.as_deref(), pinned_tag);
        assert_eq!(gh.release_tag, source().release_tag);
        assert_eq!(gh.archive_sha256, source().archive_sha256);
        assert_eq!(
            rig.installer.record("test.github").unwrap(),
            Some(*installed)
        );
    }
}
#[test]
fn github_unreadable_manifest_requires_review_even_for_downgrade() {
    for damage in ["missing", "corrupt", "digest"] {
        for version in ["1.0.0", "3.0.0"] {
            let mut rig = Rig::new();
            let prior = rig.install(source());
            let object = rig.root.join("objects").join(&prior.object);
            match damage {
                "missing" => std::fs::remove_file(object).unwrap(),
                "corrupt" => std::fs::write(object, b"corrupt").unwrap(),
                _ => std::fs::write(object, package("9.0.0", false)).unwrap(),
            }
            assert!(matches!(
                rig.apply(package("2.0.0", false), false).unwrap(),
                GithubUpgradeDecision::UpToDate
            ));
            let GithubUpgradeDecision::Escalated {
                prior_manifest_unavailable,
                review,
                ..
            } = rig.apply(package(version, false), false).unwrap()
            else {
                panic!("unreadable prior installed silently")
            };
            assert!(prior_manifest_unavailable);
            assert!(
                review.is_none(),
                "automatic escalation must not retain Review bytes/module"
            );
            assert_eq!(
                rig.installer.record("test.github").unwrap(),
                Some(prior.clone())
            );
            let GithubUpgradeDecision::Escalated {
                prior_manifest_unavailable: manual_unavail,
                review: manual_review,
                ..
            } = rig.apply(package(version, false), true).unwrap()
            else {
                panic!("unreadable prior installed silently on manual")
            };
            assert!(manual_unavail);
            assert_eq!(manual_review.unwrap().previous(), Some(&prior));
            assert_eq!(rig.installer.record("test.github").unwrap(), Some(prior));
        }
    }
}
#[test]
fn github_permission_review_preserves_policy_and_rejects_later_changes() {
    let mut rig = Rig::new();
    rig.install(source());
    let prior = rig
        .installer
        .update_github_policy("test.github", false, false)
        .unwrap();
    let GithubUpgradeDecision::Escalated {
        review,
        prior_manifest_unavailable,
        ..
    } = rig.apply(package("3.0.0", true), true).unwrap()
    else {
        panic!("expected review")
    };
    let review = review.expect("manual escalation builds Review");
    assert!(!prior_manifest_unavailable);
    assert!(!review.github().unwrap().auto_update);
    assert_eq!(review.previous(), Some(&prior));
    rig.installer
        .update_github_policy("test.github", true, false)
        .unwrap();
    assert_eq!(
        review.approve_with_cleanup(
            &mut rig.installer,
            BTreeSet::from([Capability::Secrets]),
            true,
            |_| panic!("unexpected purge"),
        ),
        Err(ErrorCode::StaleHandle)
    );
}
#[test]
fn github_review_construction_cannot_pair_old_policy_with_new_previous() {
    let mut rig = Rig::new();
    let prior = rig.install(source());
    let mut synthesized = prior.github.as_ref().unwrap().as_ref().clone();
    synthesized.release_tag = Some("v3.0.0".into());
    // Deterministically interleave a policy write before Review rereads previous.
    let changed = rig
        .installer
        .update_github_policy("test.github", false, false)
        .unwrap();
    let mut review = Review::from_github(
        package("3.0.0", true),
        synthesized,
        &rig.installer,
        &rig.resources,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(review.previous(), Some(&changed));
    review.bind_github_upgrade_previous(prior);
    assert_eq!(
        review.approve_with_cleanup(
            &mut rig.installer,
            BTreeSet::from([Capability::Secrets]),
            true,
            |_| panic!("unexpected purge"),
        ),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(rig.installer.record("test.github").unwrap(), Some(changed));
}
