//! Exercise the normal installer with an independent, test-only approval.
//! No dev profile, fixture decoder, preview runner or GUI is involved.
mod sample;

use super::*;
use crate::ui::plugins::{Filters, Grant, PluginCenter, Snapshot, Status, offline::ordinary};
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::LocalApproval,
    grants::{Access, Requester, Scope as GrantScope},
    session::Session,
};
use sample::*;
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const ID: &str = "sample.offline";
const BASE_VERSION: &str = "0.0.1";
const UPDATE_VERSION: &str = "0.0.2";

#[test]
fn approval_times_are_unambiguous_at_calendar_boundaries() {
    for (seconds, expected) in [
        (0, "1970-01-01 00:00:00 UTC"),
        (951_782_400, "2000-02-29 00:00:00 UTC"),
        (1_709_251_199, "2024-02-29 23:59:59 UTC"),
        (4_107_542_400, "2100-03-01 00:00:00 UTC"),
    ] {
        assert_eq!(utc(UNIX_EPOCH + Duration::from_secs(seconds)), expected);
    }
    assert_eq!(
        grouped("0123456789abcdeffedcba9876543210"),
        "0123456789abcdef fedcba9876543210"
    );
    let unicode_pub = format!("{}中文发布者名称测试字符串", "a".repeat(15));
    let g = grouped(&unicode_pub);
    assert!(!g.contains('\u{FFFD}') && g.replace(' ', "") == unicode_pub);
}

#[test]
fn update_distinguishes_removed_permissions_and_changes_to_existing_access() {
    let mut changes = catalog::Changes {
        added_permissions: vec![],
        network_changed: false,
        local_files_changed: false,
        subtitle_transfer_changed: false,
        dependencies_changed: false,
    };
    let before = [Capability::ReadState, Capability::Notifications];
    assert!(update_summary(&changes, &before, &before).contains("未变化"));
    changes.network_changed = true;
    changes.local_files_changed = true;
    changes.subtitle_transfer_changed = true;
    changes.dependencies_changed = true;
    let summary = update_summary(&changes, &before, &[Capability::ReadState]);
    assert!(summary.contains("移除权限 · 发送通知"));
    assert!(summary.contains("声明变化 · 网络访问、本地文件、字幕传输、可选依赖"));
    assert!(!summary.contains("读取播放状态") && !summary.contains("未变化"));
}

struct Case {
    profile: Profile,
    _directory: tempfile::TempDir,
    release: PathBuf,
    trust: LocalTrust,
    center: PluginCenter,
}

impl Case {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let release = root.join("release");
        fs::create_dir(&release).unwrap();
        let trust = LocalTrust::default();
        let center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        let mut case = Self {
            profile,
            _directory: directory,
            release,
            trust,
            center,
        };
        case.scan();
        case
    }

    fn scope(&self) -> Scope {
        (self.profile.id(), self.profile.session_id())
    }

    fn scan(&mut self) {
        let scan = self
            .center
            .scan_request(self.scope())
            .unwrap()
            .open(self.profile.root().unwrap())
            .unwrap()
            .read(&CancelToken::new())
            .unwrap();
        self.center.reconcile(scan);
    }

    fn page(&self) -> Snapshot {
        self.center
            .snapshot(ProfileMode::Normal, Filters::default(), None)
    }

    fn path(&self, version: &str) -> PathBuf {
        self.release.join(format!("{ID}-v{version}.irisplugin"))
    }

    fn issue(&self, version: &str) -> LocalApproval {
        let (archive, sha256, signature) = match version {
            BASE_VERSION => (BASE, BASE_SHA, BASE_SIG),
            UPDATE_VERSION => (UPDATE, UPDATE_SHA, UPDATE_SIG),
            _ => panic!("no such test release"),
        };
        let sums = format!("{}  {ID}-v{version}.irisplugin\n", hex_encode(&sha256));
        fs::write(self.release.join("SHA256SUMS"), sums).unwrap();
        fs::write(self.release.join("SHA256SUMS.sig"), signature).unwrap();
        fs::write(self.path(version), archive).unwrap();
        let now = SystemTime::now();
        LocalApproval {
            public_key: TEST_PUBLIC_KEY,
            repository: "trusted/offline".into(),
            plugin_id: ID.into(),
            version: version.into(),
            sha256,
            host_version: env!("CARGO_PKG_VERSION").into(),
            approved_at: now - Duration::from_secs(30),
            valid_until: now + Duration::from_secs(3600),
            allow_rollback: false,
        }
    }

    fn approve(&self, version: &str) {
        self.trust
            .approve_local(self.issue(version), &self.release)
            .unwrap();
    }

    fn review(&self, version: &str) -> Result<Review> {
        self.review_input(Input::Archive(self.path(version)))
    }

    fn review_input(&self, input: Input) -> Result<Review> {
        let (store, trust) = self.center.installer(self.scope(), &self.page()).unwrap();
        let cancel = CancelToken::new();
        Source::open(&self.profile, self.scope(), store, trust, &cancel)?.review(input, &cancel)
    }

    fn rollback(&self) -> Result<Review> {
        let selected = self
            .center
            .selected_release(self.scope(), &self.page())
            .unwrap();
        self.review_input(Input::Rollback(Box::new(selected)))
    }

    fn manage(&self, action: Management) -> Review {
        let page = self.page();
        let selected = self.center.selected_release(self.scope(), &page).unwrap();
        let (store, trust) = self.center.installer(self.scope(), &page).unwrap();
        Review::manage(self.scope(), store.unwrap(), trust, selected, action)
    }

    fn apply(&mut self, review: Review) {
        let page = self.page();
        if let Some(prior) = review.prior() {
            let key = self.scope();
            assert!(
                self.center
                    .retire_selection(key, &page, prior, review.revoking())
            );
            assert!(!self.center.current(ProfileMode::Normal, &page));
            assert!(self.center.selected_release(key, &page).is_none());
            if let Some(owner) = page.current().and_then(|item| item.owner.registration()) {
                assert!(self.center.installation(key, owner).is_none());
                assert!(
                    self.center
                        .inspect(|_, sessions| sessions.iter().all(|s| {
                            !s.is_enabled(owner) && !s.has_grant(owner, Capability::Notifications)
                        }))
                        .unwrap()
                );
            }
        }
        review.apply(&self.profile, &CancelToken::new()).unwrap();
        self.scan();
    }
}

#[test]
fn picker_cannot_use_package_keys_directory_hints_or_another_profile() {
    let case = Case::new();
    let (page, scope) = (case.page(), case.scope());
    assert!(ordinary(false, &page) && !ordinary(true, &page));
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let restricted = case.center.snapshot(mode, Filters::default(), None);
        assert!(
            !ordinary(false, &restricted) && case.center.installer(scope, &restricted).is_none()
        );
    }
    let catalog = case.center.project(
        ProfileMode::Normal,
        Filters::default(),
        None,
        Some([].into()),
    );
    assert!(!ordinary(false, &catalog) && case.center.installer(scope, &catalog).is_none());
    assert!(
        case.center
            .installer((scope.0, scope.1 + 1), &page)
            .is_none()
    );

    let mut decision = case.issue(BASE_VERSION);
    fs::write(
        case.release.join("approval.json"),
        serde_json::to_vec(&TEST_PUBLIC_KEY).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        case.review(BASE_VERSION),
        Err(InstallError::Untrusted)
    ));
    decision.valid_until = SystemTime::now() - Duration::from_secs(1);
    assert!(matches!(
        case.trust.approve_local(decision, &case.release),
        Err(InstallError::Expired)
    ));
    assert!(case.review(BASE_VERSION).is_err());
    case.approve(BASE_VERSION);
    let review = case.review(BASE_VERSION).unwrap();
    let summary = review.summary();
    for s in [
        "trusted/offline",
        "公钥 SHA-256",
        "包 SHA-256",
        "审批时间",
        "发送通知",
        "未联网",
    ] {
        assert!(summary.contains(s));
    }
    for bad in [case.release.to_str().unwrap(), "新增权限", "变化未知"] {
        assert!(!summary.contains(bad));
    }
    assert_eq!(
        review.apply(&Case::new().profile, &CancelToken::new()),
        Err(InstallError::Stale)
    );
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        case.review(BASE_VERSION)
            .unwrap()
            .apply(&case.profile, &cancel),
        Err(InstallError::Stale)
    );
    let old = case.review(BASE_VERSION).unwrap();
    fs::write(case.path(BASE_VERSION), UPDATE).unwrap();
    assert!(old.apply(&case.profile, &CancelToken::new()).is_err());
    assert!(matches!(
        case.review(BASE_VERSION),
        Err(InstallError::Untrusted)
    ));
    assert!(case.page().items.is_empty());
}

#[test]
fn changed_approval_or_revocation_between_confirmation_and_write_is_rejected() {
    let case = Case::new();
    let mut decision = case.issue(BASE_VERSION);
    case.trust
        .approve_local(decision.clone(), &case.release)
        .unwrap();
    let reviewed = case.review(BASE_VERSION).unwrap();
    decision.approved_at += Duration::from_secs(2);
    decision.valid_until += Duration::from_secs(2);
    case.trust.approve_local(decision, &case.release).unwrap();
    let token = CancelToken::new();
    assert_eq!(
        reviewed.apply(&case.profile, &token),
        Err(InstallError::Stale)
    );
    let reviewed = case.review(BASE_VERSION).unwrap();
    case.trust.revoke_version(ID, BASE_VERSION);
    assert_eq!(
        reviewed.apply(&case.profile, &token),
        Err(InstallError::Revoked)
    );
    let store = InstallStore::open(
        &case.profile.root().unwrap().join("plugins"),
        ProfileMode::Normal,
    )
    .unwrap();
    assert!(store.selections().unwrap().is_empty());
}

#[test]
fn a_reviewed_update_preserves_the_recovery_suspension_without_loading_the_old_package() {
    let mut case = Case::new();
    case.approve(BASE_VERSION);
    case.apply(case.review(BASE_VERSION).unwrap());
    let key = case.scope();
    let active = case.page();
    let (store, _) = case.center.installer(key, &active).unwrap();
    let store = store.unwrap();
    let selected = case.center.selected_release(key, &active).unwrap();
    store.set_suspended(&selected, true).unwrap();
    case.scan();
    let paused = case.page();
    assert!(paused.current().unwrap().owner.registration().is_none());
    assert!(paused.offers.is_empty());
    case.approve(UPDATE_VERSION);
    let update = case.review(UPDATE_VERSION).unwrap();
    let summary = update.summary();
    assert!(summary.contains("仍将停用") && summary.contains("读取播放状态"));
    case.apply(update);
    let updated = case.page();
    let selected = case.center.selected_release(key, &updated).unwrap();
    assert_eq!(selected.version(), UPDATE_VERSION);
    assert!(selected.suspended() && updated.offers.is_empty());
    assert!(updated.current().unwrap().owner.registration().is_none());
    assert!(store.current(ID, &case.trust).unwrap().is_none());
    store.set_suspended(&selected, false).unwrap();
    case.scan();
    let resumed = case.page();
    assert_eq!(resumed.current().unwrap().status, Status::Disabled);
    assert!(
        resumed
            .current()
            .unwrap()
            .permissions
            .iter()
            .all(|(_, g)| !g.granted())
    );
}

#[test]
fn rollback_only_uses_the_previous_archive_after_a_fresh_explicit_approval() {
    let mut case = Case::new();
    case.approve(BASE_VERSION);
    case.apply(case.review(BASE_VERSION).unwrap());
    assert!(matches!(case.rollback(), Err(InstallError::NoRollback)));
    case.approve(UPDATE_VERSION);
    case.apply(case.review(UPDATE_VERSION).unwrap());
    assert!(matches!(case.rollback(), Err(InstallError::NoRollback)));

    let mut permit = case.issue(BASE_VERSION);
    permit.allow_rollback = true;
    case.trust
        .approve_local(permit.clone(), &case.release)
        .unwrap();
    let declined = case.rollback().unwrap();
    let original = declined.prior().unwrap().clone();
    assert_eq!(declined.labels(), ("核对版本回退", "仅回退，不授权"));
    let summary = declined.summary();
    assert!(summary.contains("从 0.0.2 回退") && summary.contains("移除权限 · 读取播放状态"));
    drop(declined);
    case.scan();
    assert_eq!(
        case.rollback().unwrap().prior().unwrap().version(),
        UPDATE_VERSION
    );
    case.apply(case.manage(Management::Pin));
    assert!(matches!(case.rollback(), Err(InstallError::Pinned)));
    case.apply(case.manage(Management::Pin));
    assert!(matches!(
        case.review_input(Input::Rollback(Box::new(original))),
        Err(InstallError::Stale)
    ));

    let pending = case.rollback().unwrap();
    permit.approved_at += Duration::from_secs(1);
    permit.allow_rollback = false;
    case.trust
        .approve_local(permit.clone(), &case.release)
        .unwrap();
    assert_eq!(
        pending.apply(&case.profile, &CancelToken::new()),
        Err(InstallError::Stale)
    );
    assert!(matches!(case.rollback(), Err(InstallError::NoRollback)));
    permit.approved_at += Duration::from_secs(1);
    permit.allow_rollback = true;
    case.trust.approve_local(permit, &case.release).unwrap();
    case.apply(case.rollback().unwrap());
    let restored = case.page();
    assert_eq!(
        case.center
            .selected_release(case.scope(), &restored)
            .unwrap()
            .version(),
        BASE_VERSION
    );
    let item = restored.current().unwrap();
    assert_eq!(item.status, Status::Disabled);
    assert!(item.permissions.iter().all(|(_, g)| !g.granted()));

    case.apply(case.review(UPDATE_VERSION).unwrap());
    let pending = case.rollback().unwrap();
    case.trust.revoke_version(ID, BASE_VERSION);
    assert_eq!(
        pending.apply(&case.profile, &CancelToken::new()),
        Err(InstallError::Revoked)
    );
    assert!(matches!(case.rollback(), Err(InstallError::Revoked)));
    assert_eq!(
        case.center
            .selected_release(case.scope(), &case.page())
            .unwrap()
            .version(),
        UPDATE_VERSION
    );
}

#[test]
fn install_pin_uninstall_and_reinstall_leave_no_session_or_grant() {
    let mut case = Case::new();
    case.approve(BASE_VERSION);
    case.apply(case.review(BASE_VERSION).unwrap());
    let first = case.page();
    let row = first.current().unwrap();
    assert!(
        row.status == Status::Disabled
            && row.permissions == [(Capability::Notifications, Grant::None)]
    );
    let work = case.profile.root().unwrap().join("user-work");
    fs::write(&work, b"preserved").unwrap();
    case.apply(case.manage(Management::Pin));
    case.approve(UPDATE_VERSION);
    assert!(matches!(
        case.review(UPDATE_VERSION),
        Err(InstallError::Pinned)
    ));

    let old = case
        .page()
        .current()
        .unwrap()
        .owner
        .registration()
        .unwrap()
        .clone();
    let key = case.scope();
    case.center
        .edit(|index, sessions| {
            let mut s = Session::enabled(old.clone(), GrantScope::normal(key.0, 1, 1, 0));
            let a = Access::local(Capability::Notifications, Requester::User, 1, 0);
            s.grant(
                index,
                Requester::User,
                a,
                Instant::now() + Duration::from_secs(30),
            )
            .unwrap();
            sessions.push(s);
        })
        .unwrap();
    assert!(case.page().current().unwrap().status == Status::Enabled);
    let remove = case.manage(Management::Uninstall);
    assert!(remove.summary().contains("用户作品"));
    let prior = remove.prior().unwrap().clone();
    case.apply(remove);
    assert!(case.page().items.is_empty());
    case.scan();
    assert!(
        case.page().items.is_empty()
            && matches!(case.review(UPDATE_VERSION), Err(InstallError::Pinned))
    );
    case.apply(case.review(BASE_VERSION).unwrap());
    let fresh = case.page();
    let selected = case.center.selected_release(key, &fresh).unwrap();
    assert!(selected.pinned() && !selected.same_selection(&prior));
    assert!(!case.center.retire_selection(key, &fresh, &prior, true));
    let current = fresh.current().unwrap();
    assert_ne!(current.owner.registration(), Some(&old));
    assert!(
        current.status == Status::Disabled
            && current.permissions == [(Capability::Notifications, Grant::None)]
    );
    assert_eq!(fs::read(work).unwrap(), b"preserved");
}

#[test]
fn declining_added_permissions_keeps_the_old_version_and_blocks_survive_reopening() {
    let mut case = Case::new();
    case.approve(BASE_VERSION);
    case.apply(case.review(BASE_VERSION).unwrap());
    case.approve(UPDATE_VERSION);
    let pending = case.review(UPDATE_VERSION).unwrap();
    let summary = pending.summary();
    assert!(
        summary.contains("从 0.0.1 更新")
            && !summary.contains("移除权限")
            && !summary.contains("变化未知")
    );
    assert!(summary.lines().any(|l| l == "新增权限 · 读取播放状态"));
    assert!(summary.lines().any(|l| l.starts_with("声明权限 · ")
        && l.contains("发送通知")
        && l.contains("读取播放状态")));
    drop(pending);
    case.scan();
    assert_eq!(
        case.center
            .selected_release(case.scope(), &case.page())
            .unwrap()
            .version(),
        BASE_VERSION
    );

    let archived = case
        .profile
        .root()
        .unwrap()
        .join("plugins")
        .join(hex_encode(&BASE_SHA))
        .join("package.irisplugin");
    let held = case.release.join("held.irisplugin");
    fs::rename(&archived, &held).unwrap();
    let summary = case.review(UPDATE_VERSION).unwrap().summary();
    assert!(summary.contains("权限和依赖变化未知") && summary.contains("读取播放状态"));
    for bad in [
        "新增权限",
        "未变化",
        case.profile.root().unwrap().to_str().unwrap(),
    ] {
        assert!(!summary.contains(bad));
    }
    fs::rename(&held, &archived).unwrap();
    case.apply(case.review(UPDATE_VERSION).unwrap());
    assert!(
        case.page()
            .current()
            .unwrap()
            .permissions
            .iter()
            .all(|(_, g)| *g == Grant::None)
    );
    case.apply(case.manage(Management::Revoke));
    let denied = case.page();
    let item = denied.current().unwrap();
    assert!(item.status == Status::Unverified && item.owner.registration().is_none());
    assert!(item.detail.as_ref().unwrap().contains("已撤销"));
    assert!(
        !case
            .manage(Management::Uninstall)
            .summary()
            .contains("trusted/offline")
    );
    case.apply(case.manage(Management::Uninstall));
    case.trust = LocalTrust::default();
    case.center = PluginCenter::with_trust(ProfileMode::Normal, case.trust.clone());
    case.scan();
    assert!(matches!(
        case.trust
            .approve_local(case.issue(UPDATE_VERSION), &case.release),
        Err(InstallError::Revoked)
    ));
    assert!(matches!(
        case.review(UPDATE_VERSION),
        Err(InstallError::Revoked)
    ));
    assert!(case.page().items.is_empty());
}
