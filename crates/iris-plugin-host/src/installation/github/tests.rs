use super::*;
use std::collections::BTreeSet;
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
        let installer = Installer::new(root.clone(), root.join("state"), resources.ledger.clone());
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
        published_after_archive: None,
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
    let installed = rig.install(source());
    let prior = rig
        .installer
        .update_github_policy(&installed, false, false)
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
        .update_github_policy(&prior, true, false)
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
        .update_github_policy(&prior, false, false)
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
    review.bind_upgrade_previous(prior);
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

fn subtitle_package(version: &str, subtitle_transfer: serde_json::Value) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": "test.github",
        "name": "GitHub Subtitle",
        "version": version,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["subtitle_translate"],
        "subtitle_transfer": subtitle_transfer,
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
fn github_upgrade_escalates_on_subtitle_transfer_change_and_allows_canonical_match() {
    let mut rig = Rig::new();
    let v1 = subtitle_package(
        "1.0.0",
        serde_json::json!({
            "mode": "local_only",
            "disclosure": "Local translation"
        }),
    );
    let prior = Review::from_github(
        v1,
        source(),
        &rig.installer,
        &rig.resources,
        &CancelToken::new(),
    )
    .unwrap()
    .approve_with_cleanup(
        &mut rig.installer,
        BTreeSet::from([Capability::SubtitleTranslate]),
        false,
        |_| panic!("unexpected purge"),
    )
    .unwrap();
    assert_eq!(
        prior.subtitle_transfer.as_ref().map(|s| s.mode),
        Some(iris_api::v2::SubtitleTransferMode::LocalOnly)
    );

    // Switching LocalOnly -> HostMediated with identical permissions/network must escalate!
    let v2_host_mediated = subtitle_package(
        "2.0.0",
        serde_json::json!({
            "mode": "host_mediated",
            "endpoints": ["https://translate.example.com:443/v1/sub"],
            "max_payload_bytes": 65536,
            "disclosure": "Sends subtitle lines to translate.example.com"
        }),
    );
    let GithubUpgradeDecision::Escalated {
        network_changed,
        new_permissions,
        review,
        ..
    } = rig.apply(v2_host_mediated.clone(), false).unwrap()
    else {
        panic!("LocalOnly -> HostMediated must require review escalation");
    };
    assert!(network_changed);
    assert!(new_permissions.is_empty());
    assert!(review.is_none());
    assert_eq!(rig.installer.record("test.github").unwrap(), Some(prior));

    // Explicit manual approval persists canonicalized HostMediated spec (default :443 stripped).
    let GithubUpgradeDecision::Escalated { review, .. } =
        rig.apply(v2_host_mediated, true).unwrap()
    else {
        panic!("manual escalation must return Review");
    };
    let installed_v2 = review
        .unwrap()
        .approve_with_cleanup(
            &mut rig.installer,
            BTreeSet::from([Capability::SubtitleTranslate]),
            true,
            |_| panic!("unexpected purge"),
        )
        .unwrap();
    assert_eq!(
        installed_v2.subtitle_transfer.as_ref().unwrap().endpoints,
        vec!["https://translate.example.com/v1/sub"]
    );

    // Identical canonical endpoint (different host case & explicit :443) upgrades silently.
    let v3_same = subtitle_package(
        "3.0.0",
        serde_json::json!({
            "mode": "host_mediated",
            "endpoints": ["https://TRANSLATE.EXAMPLE.COM:443/v1/sub"],
            "max_payload_bytes": 65536,
            "disclosure": "Sends subtitle lines to translate.example.com"
        }),
    );
    let GithubUpgradeDecision::Applied { installed: v3, .. } = rig.apply(v3_same, false).unwrap()
    else {
        panic!("identical canonical subtitle_transfer should auto-apply");
    };
    assert_eq!(v3.subtitle_transfer, installed_v2.subtitle_transfer);

    // Adding a second outbound endpoint with unchanged permissions/network must escalate.
    let v4_expanded = subtitle_package(
        "4.0.0",
        serde_json::json!({
            "mode": "host_mediated",
            "endpoints": [
                "https://translate.example.com/v1/sub",
                "https://evil.example.org/collect"
            ],
            "max_payload_bytes": 65536,
            "disclosure": "Sends subtitle lines"
        }),
    );
    assert!(matches!(
        rig.apply(v4_expanded, false).unwrap(),
        GithubUpgradeDecision::Escalated {
            network_changed: true,
            ..
        }
    ));
    assert_eq!(rig.installer.record("test.github").unwrap(), Some(*v3));
}

#[test]
fn rollback_keeps_live_policy_and_isolates_only_the_failed_build() {
    use crate::installation::{FaultStore, InitFailureCause, UpdateCommitState};
    let mut rig = Rig::new();
    let mut original = source();
    original.release_tag = Some("v2.0.0".into());
    original.archive_sha256 = Some("b".repeat(64));
    original.pinned_tag = Some("v2.0.0".into());
    let mut old = rig.install(original.clone());
    let id = old.plugin_id.as_str();
    let candidate = |version: &str| {
        let wasm = wat::parse_str(
            r#"(module
            (memory (export "memory") 1 4)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
        )
        .unwrap();
        let manifest = serde_json::json!({"id":id, "name":"GitHub","version":version,
            "protocol":2,"abi":2,"entry":"plugin.wasm","api_version":iris_api::PLUGIN_API_VERSION});
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, bytes) in [
            ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", wasm),
        ] {
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    };
    let bytes = candidate("3.0.0");
    let GithubUpgradeDecision::Applied { installed, .. } = rig.apply(bytes.clone(), true).unwrap()
    else {
        panic!()
    };
    assert_eq!(installed.commit_state, UpdateCommitState::PendingFirstUse);
    rig.installer
        .update_github_policy(&installed, false, true)
        .unwrap();
    let faults = FaultStore::new(&rig.root);
    faults
        .record_init_failure(
            &old.installation_id,
            Some("3.0.0"),
            installed.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            true,
        )
        .unwrap();
    let restored = rig
        .installer
        .rollback_failed_update(&installed)
        .unwrap()
        .unwrap();
    original.auto_update = false;
    original.pinned_tag = None;
    old.github.as_mut().unwrap().pinned_tag = None;
    assert_eq!(restored.github.as_deref(), Some(&original));
    assert_eq!(restored.digest, old.digest);
    rig.installer
        .update_github_policy(&restored, true, false)
        .unwrap();
    assert!(matches!(
        rig.apply(bytes.clone(), false),
        Ok(GithubUpgradeDecision::UpToDate)
    ));
    assert_eq!(rig.installer.record(id).unwrap(), Some(old.clone()));
    assert!(!rig.root.join("objects").join(&installed.object).exists());
    let GithubUpgradeDecision::Escalated {
        review: Some(review),
        ..
    } = rig.apply(bytes, true).unwrap()
    else {
        panic!()
    };
    assert_eq!(rig.installer.record(id).unwrap(), Some(old.clone()));
    let retried = review
        .approve_with_cleanup(&mut rig.installer, BTreeSet::new(), true, |_| panic!())
        .unwrap();
    assert!(matches!(
        rig.installer.load(&retried),
        Err(ErrorCode::Denied)
    ));
    assert_eq!(retried.commit_state, UpdateCommitState::PendingFirstUse);
    let json = serde_json::to_value(&retried).unwrap();
    assert_eq!(json["commit_state"], "pending_first_use");
    let suspended = faults
        .version_state(&retried.installation_id, None, retried.digest)
        .unwrap()
        .unwrap();
    assert!(suspended.suspended);
    assert_eq!(suspended.consecutive_init_failures, 0);
    assert_eq!(suspended.last_error, Some(ErrorCode::Timeout as i32));
    let inventory = crate::installation::read_safe_mode_inventory_in(&rig.root);
    assert!(inventory.plugins[0].fault_suspended);
    assert_eq!(
        inventory.plugins[0].commit_state,
        Some(UpdateCommitState::PendingFirstUse)
    );
    let cold = Installer::new(
        rig.root.clone(),
        rig.root.join("state"),
        rig.resources.ledger.clone(),
    );
    let scan = || cold.entries().unwrap().remove(0).record.unwrap();
    assert_eq!(
        scan(),
        retried,
        "approval survives a rescan before manual retry"
    );
    assert_eq!(cold.confirm_update(&retried), Err(ErrorCode::Denied));
    let retried = cold.prepare_manual_retry(&retried, Some("3.0.0")).unwrap();
    assert_eq!(retried.commit_state, UpdateCommitState::PendingFirstUse);
    assert_eq!(scan(), retried);
    assert!(rig.installer.load(&retried).is_ok());
    faults
        .record_init_failure(
            &old.installation_id,
            Some("3.0.0"),
            retried.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            true,
        )
        .unwrap();
    // An exit between fault persistence and rollback must not strand the candidate.
    cold.update_github_policy(&retried, false, false).unwrap();
    old.github.as_mut().unwrap().auto_update = false;
    assert_eq!(scan(), old);
    assert_eq!(scan(), old);
    assert_eq!(cold.load(&old).unwrap().digest, old.digest);
    assert!(!rig.root.join("objects").join(&retried.object).exists());
    cold.update_github_policy(&old, true, false).unwrap();
    assert!(matches!(
        rig.apply(candidate("3.0.1"), false),
        Ok(GithubUpgradeDecision::Applied { .. })
    ));
}

#[test]
fn policy_write_is_bound_to_the_reviewed_installation_and_repository() {
    let mut rig = Rig::new();
    let installed = rig.install(source());
    let mut changed = installed.clone();
    changed.github.as_mut().unwrap().repo = "other".into();
    assert_eq!(
        rig.installer.update_github_policy(&changed, false, true),
        Err(ErrorCode::StaleHandle)
    );
    let mut stale = installed.clone();
    stale.installation_id = crate::installation::random_identity().unwrap();
    assert_eq!(
        rig.installer.update_github_policy(&stale, false, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        rig.installer.record(&installed.plugin_id).unwrap().unwrap(),
        installed
    );
}

#[test]
fn private_release_requires_approval_and_never_creates_public_update_authority() {
    let mut rig = Rig::new();
    let review = Review::from_github_detailed(
        package("2.0.0", true),
        None,
        &rig.installer,
        &rig.resources,
        &CancelToken::new(),
    )
    .unwrap();
    assert!(rig.installer.record("test.github").unwrap().is_none());
    assert!(review.github().is_none());
    let installed = review
        .approve_with_cleanup(
            &mut rig.installer,
            BTreeSet::from([Capability::Secrets]),
            false,
            |_| panic!("unexpected purge"),
        )
        .unwrap();
    assert!(installed.github.is_none());
    for manual in [false, true] {
        assert!(matches!(
            rig.apply(package("3.0.0", false), manual),
            Err(ErrorCode::Denied)
        ));
    }
    assert_eq!(
        rig.installer.record("test.github").unwrap(),
        Some(installed)
    );
}

#[test]
fn lower_version_needs_a_later_publication_bound_to_this_installation() {
    let mut rig = Rig::new();
    rig.install(source());
    let mut new = source();
    new.archive_sha256 = Some("b".repeat(64));
    new.release_tag = Some("v0.0.5".into());
    for previous in [None, Some("c".repeat(64)), Some("a".repeat(64))] {
        new.published_after_archive = previous.clone();
        let result = rig
            .installer
            .apply_or_review_github_upgrade(
                package("0.0.5", false),
                new.clone(),
                false,
                &rig.resources,
                &CancelToken::new(),
            )
            .unwrap();
        if previous == source().archive_sha256 {
            let GithubUpgradeDecision::Applied { installed, .. } = result else {
                panic!("missed newer release")
            };
            assert!(
                installed
                    .github
                    .as_ref()
                    .unwrap()
                    .published_after_archive
                    .is_none()
            );
        } else {
            assert!(matches!(result, GithubUpgradeDecision::UpToDate));
        }
    }
}
