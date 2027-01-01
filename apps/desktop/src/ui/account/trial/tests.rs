use super::{Choice::*, Outcome::*, *};

fn send_favorite(client: &mut Client, now: Instant) {
    assert_eq!(client.act(Confirm, now), Rejected(Error::Stale));
    assert_eq!(client.act(CreateSpace, now), Created);
    assert_eq!(client.act(Samples, now), Edited);
    assert_eq!(client.act(Favorites, now), Selected);
    assert_eq!(client.act(Preview, now), Reviewed);
    assert!(
        client
            .summary(false, now)
            .contains("本机 4 · 远端 0 · 未选 3 · 冲突 0")
    );
    let space = client.active.space(now).unwrap();
    assert!(client.service.spaces[&space].data.rows.is_empty());
    assert_eq!(client.act(Confirm, now), EditHeld);
    let uploaded = &client.service.spaces[&space].data.rows;
    assert_eq!(uploaded.len(), 1);
    assert!(uploaded.contains_key(&id(11)));
}

#[test]
fn guest_queries_do_not_contact_even_the_mock_and_closed_openings_cannot_resume() {
    let now = Instant::now();
    assert!(Client::new(0, 2).is_none());
    assert!(Client::new(1, 0).is_none());
    let mut client = Client::new(1, 2).unwrap();
    assert!(client.owns(1, 2));
    assert!(!client.owns(1, 3));
    assert!(!client.owns(3, 2));
    assert!(client.summary(false, now).contains("访客 · 模拟请求 0"));
    assert!(
        client
            .summary(true, now)
            .contains("Guest · Mock requests 0")
    );
    for choice in [
        SignOut,
        ReadRepo,
        ReadSource,
        Confirm,
        Preview,
        Samples,
        Recover,
        CreateSpace,
        Backup,
        Restore,
        Clear,
        Close,
        ConfirmClose,
        ConfirmClear,
        ConfirmRevoke,
        ReturnEdit,
        ReturnLogin,
        Bind,
        Remove,
        RevokeRepo,
        RevokeSource,
    ] {
        assert!(!client.allows(choice, now));
        assert_eq!(client.act(choice, now), Rejected(Error::Stale));
    }
    assert_eq!(client.service.calls, 0);
    assert_eq!(client.act(Google, now), SessionOnly);
    send_favorite(&mut client, now);
    let authority = Authority::Iris(subject(Provider::Google));
    let lease = client.active.account.lease(authority, now).unwrap();
    let mut reopened = Client::new(1, 2).unwrap();
    assert_eq!(reopened.active.account.pending_count(now), None);
    assert_eq!(reopened.act(Google, now), SessionOnly);
    assert_eq!(reopened.active.account.pending_count(now), Some(0));
    assert!(!reopened.active.account.current(&lease, now));
    assert_eq!(reopened.act(ReturnEdit, now), Rejected(Error::Stale));
    drop(client);
    assert!(!reopened.active.account.current(&lease, now));
}

#[test]
fn late_login_and_favorite_do_not_relabel_a_as_b_or_silently_retry() {
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.act(GitHub, now), Rejected(Error::Stale));
    send_favorite(&mut client, now);
    assert_eq!(client.active.account.pending_count(now), Some(1));
    assert_eq!(client.act(Confirm, now), Rejected(Error::Stale));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert_eq!(client.active.account.pending_count(now), None);
    assert!(!client.summary(true, now).contains("pending"));
    assert!(!client.summary(false, now).contains("待确认"));
    assert_eq!(client.act(CancelLogin, now), LoginHeld);
    assert_eq!(client.act(GitHub, now), SessionOnly);
    assert_eq!(client.service.calls, 7);
    assert_eq!(client.act(ReturnLogin, now), Rejected(Error::Stale));
    assert_eq!(client.act(ReturnEdit, now), Rejected(Error::Stale));
    assert_eq!(client.service.calls, 7);
    assert!(client.active.account.identity(now).unwrap().space == subject(Provider::GitHub));
    assert!(client.summary(false, now).contains("B · GitHub · 待确认 0"));
    send_favorite(&mut client, now);
    assert_eq!(client.act(ReturnEdit, now), Committed);
    assert_eq!(client.active.account.pending_count(now), Some(0));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.service.calls, 12);
    assert!(client.summary(true, now).contains("A · Google · 1 pending"));
    assert_eq!(client.act(Recover, now), Recovered);
    assert_eq!(client.act(Favorites, now), Selected);
    assert_eq!(client.act(Preview, now), Reviewed);
    assert_eq!(client.active.account.pending_count(now), Some(1));
    // A's original transfer was accepted. Reconcile without a second send.
    assert_eq!(client.act(Confirm, now), Merged);
    assert_eq!(client.service.calls, 14);
    assert_eq!(
        client.service.spaces[&subject(Provider::Google)]
            .data
            .revision,
        id(2)
    );
    assert_eq!(client.active.account.pending_count(now), Some(0));
    assert_eq!(client.act(ReturnEdit, now), Rejected(Error::Stale));
}

#[test]
fn grants_have_separate_lifetimes_and_do_not_replace_a_sign_in_method() {
    let (a, first_address) = provider_record(Provider::Google);
    let (b, other_address) = provider_record(Provider::GitHub);
    assert_ne!(a, b);
    assert_eq!(first_address, other_address);
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(GrantSource, now), SessionOnly);
    assert_eq!(client.act(GrantRepo, now), SessionOnly);
    assert!(client.active.account.identity(now).is_none());
    let guest = client
        .active
        .account
        .lease(Authority::External(source()), now)
        .unwrap();
    assert_eq!(client.act(GitHub, now), SessionOnly);
    assert!(!client.active.account.current(&guest, now));
    let iris = client
        .active
        .account
        .lease(Authority::Iris(subject(Provider::GitHub)), now)
        .unwrap();
    let web = client
        .active
        .account
        .lease(Authority::External(source()), now)
        .unwrap();
    assert_eq!(client.act(ReadRepo, now), RepoRead);
    let repo = client
        .active
        .account
        .lease(Authority::External(repository()), now)
        .unwrap();
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert_eq!(client.act(ReadRepo, now), Rejected(Error::Stale));
    assert_eq!(client.act(ReadSource, now), SourceRead);
    assert!(client.active.account.current(&web, now));
    assert!(
        client
            .summary(true, now)
            .contains("Repository off · Source on")
    );
    assert_eq!(client.act(GrantRepo, now), SessionOnly);
    assert!(
        client
            .active
            .checked_slot(
                &client.service,
                &repo,
                Authority::External(repository()),
                now
            )
            .is_err()
    );
    assert_eq!(client.act(RevokeSource, now), Revoked);
    assert!(!client.active.account.current(&web, now));
    assert!(
        client
            .summary(false, now)
            .contains("私库已授权 · 来源未授权")
    );
    assert_eq!(client.act(Bind, now), Rejected(Error::OwnedElsewhere));
    assert!(!client.summary(false, now).contains(first_address));
    assert!(!client.summary(true, now).contains(first_address));
    assert_eq!(client.act(Remove, now), Rejected(Error::LastProvider));
    assert_eq!(client.service.calls, 9);
    assert!(client.active.account.current(&iris, now));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert!(!client.active.account.current(&iris, now));
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert!(!client.active.granted(repository(), now));
}

#[test]
fn expired_snapshot_never_clears_the_pending_change() {
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(Google, now), SessionOnly);
    send_favorite(&mut client, now);
    let later = now + LIFETIME;
    assert_eq!(client.active.account.pending_count(later), None);
    assert_eq!(client.act(ReturnEdit, later), Rejected(Error::Stale));
    assert_eq!(client.act(Google, later), SessionOnly);
    assert_eq!(client.active.account.pending_count(later), Some(1));
}

#[test]
fn each_action_has_a_stable_control_and_translated_labels() {
    let mut ids = std::collections::BTreeSet::new();
    for choice in Choice::ALL {
        assert!(ids.insert(choice.id()));
        let (zh, en) = choice.names();
        assert!(!zh.is_ascii());
        assert!(!en.is_empty() && en.replace('·', "").is_ascii());
    }
    for result in [
        SystemStored,
        SessionOnly,
        SignedOut,
        Revoked,
        LoginHeld,
        EditHeld,
        Committed,
        Rejected(Error::Stale),
        Rejected(Error::LastProvider),
        Rejected(Error::OwnedElsewhere),
    ] {
        assert_ne!(result.text(true), result.text(false));
    }
}

#[test]
fn vault_wired_trial_exercises_system_retention_and_stale_delete_protection() {
    use crate::ui::account::TestVault;

    let now = Instant::now();
    let shared = TestVault::default();
    let mut client = Client::with_vault(1, 2, Box::new(shared.clone())).unwrap();
    // Construction never probes or writes to the vault.
    assert!(shared.is_empty());

    assert_eq!(client.act(Google, now), SystemStored);
    let iris_lease = client
        .active
        .account
        .lease(Authority::Iris(subject(Provider::Google)), now)
        .unwrap();
    assert_eq!(iris_lease.retention(), Retention::System);
    let iris_slot = client
        .active
        .account
        .resolve(&iris_lease, Authority::Iris(subject(Provider::Google)), now)
        .unwrap();
    assert_eq!(
        shared.load(iris_slot).unwrap().map(|(rev, _)| rev),
        Some(iris_slot.credential)
    );

    // Grant & revoke external repo and source independently.
    assert_eq!(client.act(GrantRepo, now), SystemStored);
    assert_eq!(client.act(GrantSource, now), SystemStored);
    assert_eq!(shared.len(), 3);
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert_eq!(client.act(RevokeSource, now), Revoked);
    assert_eq!(shared.len(), 1);

    // Simulate a newer login overwriting the same slot before this client signs out.
    let newer_slot = Slot {
        credential: id(999),
        ..iris_slot
    };
    shared.store(newer_slot, b"newer-session-secret").unwrap();
    assert_eq!(client.act(SignOut, now), Rejected(Error::VaultConflict));
    // Newer login's secret survived the stale SignOut!
    assert_eq!(
        shared.load(newer_slot),
        Ok(Some((id(999), b"newer-session-secret".to_vec())))
    );
    // Matching deletion clears it cleanly.
    assert_eq!(shared.remove_if_matches(newer_slot), Ok(true));
    assert!(shared.is_empty());
}

fn seeded(now: Instant) -> Client {
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(Google, now), SessionOnly);
    assert!(client.active.key(now).is_err());
    assert_eq!(client.act(CreateSpace, now), Created);
    assert_eq!(client.act(Samples, now), Edited);
    assert_eq!(client.act(SelectAll, now), Selected);
    assert_eq!(client.act(Preview, now), Reviewed);
    assert_eq!(client.act(Bookmarks, now), Selected);
    assert_eq!(client.act(Confirm, now), Rejected(Error::Stale));
    assert_eq!(client.act(Bookmarks, now), Selected);
    assert_eq!(client.act(Preview, now), Reviewed);
    assert_eq!(client.act(Confirm, now), EditHeld);
    assert_eq!(client.active.account.pending_count(now), Some(4));
    assert_eq!(client.act(ReturnEdit, now), Committed);
    assert_eq!(client.active.account.pending_count(now), Some(0));
    client
}

fn paired(now: Instant) -> Client {
    let mut client = seeded(now);
    assert_eq!(client.act(SwitchDevice, now), Switched);
    assert_eq!(client.act(Google, now), SessionOnly);
    assert!(client.summary(false, now).contains("设备 2 · 未解锁"));
    for action in [SelectAll, Samples, Preview, Confirm, Restore, CreateSpace] {
        assert_eq!(client.act(action, now), Rejected(Error::Stale));
    }
    assert_eq!(client.act(SwitchDevice, now), Switched);
    assert_eq!(client.act(ApprovePeer, now), Approved);
    assert_eq!(client.act(SwitchDevice, now), Switched);
    assert!(client.summary(false, now).contains("设备 2 · 已解锁"));
    client
}

#[test]
fn two_devices_read_four_encrypted_records_and_keep_a_deliberate_rewatch() {
    use records::Body;
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    let first = c.service.calls;
    assert_eq!(c.act(Samples, now), Edited);
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.service.calls, first + 2, "two bounded pages");
    let text = c.summary(false, now);
    assert!(text.contains("本机 4 · 远端 4 · 未选 0 · 冲突 1"));
    assert!(text.contains("进度 · 本机 5:00 · 远端 60:00"));
    assert_eq!(c.act(Confirm, now), Rejected(Error::Stale));
    assert_eq!(c.act(KeepBoth, now), Preserved);
    assert_eq!(c.service.calls, first + 2);
    assert!(c.summary(false, now).contains("保留副本 1"));
    let saved = &c.active.edits.replicas[&space].items[&id(14)];
    assert!(matches!(
        saved.doc.body,
        Body::Progress {
            millis: 300_000,
            ..
        }
    ));
    assert!(matches!(
        saved.alternate.as_ref().unwrap().body,
        Body::Progress {
            millis: 3_600_000,
            ..
        }
    ));
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(KeepLocal, now), EditHeld);
    assert_eq!(c.active.account.pending_count(now), Some(1));
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert!(
        c.summary(true, now)
            .contains("Progress · This device 60:00 · Remote 5:00")
    );
    assert_eq!(c.act(TakeRemote, now), Merged);
    assert_eq!(c.service.spaces[&space].data.rows.len(), 4);
    for d in [&c.active, &c.other] {
        let rows = &d.edits.replicas[&space].items;
        assert_eq!(rows.len(), 4);
        assert!(
            rows.values()
                .all(|r| r.change.is_none() && r.alternate.is_none())
        );
        assert!(matches!(
            rows[&id(14)].doc.body,
            Body::Progress {
                millis: 300_000,
                ..
            }
        ));
        let Body::NamedList { entries, .. } = &rows[&id(13)].doc.body else {
            panic!()
        };
        assert_eq!(entries.as_slice(), &[(id(31), id(11)), (id(32), id(11))]);
    }
}

#[test]
fn switching_accounts_while_a_receipt_is_held_does_not_block_the_other_owner() {
    let now = Instant::now();
    let mut c = Client::new(1, 2).unwrap();
    assert_eq!(c.act(Google, now), SessionOnly);
    send_favorite(&mut c, now);
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(GitHub, now), SessionOnly);
    send_favorite(&mut c, now);
    assert_eq!(c.active.edits.waiting.len(), 2);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.act(ReturnEdit, now), Rejected(Error::Stale));
    assert_eq!(c.active.account.pending_count(now), Some(0));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.active.account.pending_count(now), Some(1));
}

#[test]
fn device_revocation_rotates_keys_and_survives_restoring_an_old_backup() {
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    let peer = c.active.local.device;
    let old = c.active.key(now).unwrap().clone();
    let expired = c.recovery[&space].clone();
    let stale = c
        .active
        .access(&c.service, Authority::Iris(space), now)
        .unwrap();
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert!(c.summary(false, now).contains("本机 0 · 远端 4"));
    assert_eq!(c.act(Confirm, now), Merged);
    assert_eq!(c.active.edits.replicas[&space].items.len(), 4);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Backup, now), BackedUp);
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.act(ConfirmRevoke, now), Rejected(Error::Stale));
    assert_eq!(c.act(RevokePeer, now), WarnRevoke);
    assert_eq!(c.act(ConfirmClear, now), Rejected(Error::Stale));
    assert_eq!(c.act(ConfirmRevoke, now), DeviceRevoked);
    assert!(c.service.pull(stale, None, now).is_err());
    assert_eq!(c.act(Restore, now), Restored);
    let store = &c.service.spaces[&space];
    assert!(!store.devices.contains(&peer));
    assert!(store.data.rows[&id(11)].deleted);
    for row in store.data.rows.values() {
        assert!(old.open(space, row).is_err());
        assert!(c.active.key(now).unwrap().open(space, row).is_ok());
    }
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert!(c.active.account.identity(now).is_none());
    assert_eq!(c.active.edits.replicas[&space].items.len(), 4);
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.recover(expired, now), Err(Error::Stale));
    assert_eq!(c.act(Preview, now), Rejected(Error::Stale));
}

#[test]
fn recovery_code_is_single_use_and_clearing_cloud_is_separate_from_closing_an_account() {
    let now = Instant::now();
    let mut c = seeded(now);
    let space = c.active.space(now).unwrap();
    let first = c.recovery[&space].clone();
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.act(Recover, now), Rejected(Error::Stale));
    assert_eq!(c.act(ConfirmCode, now), Rejected(Error::Stale));
    assert_eq!(c.act(SupplyCode, now), WarnCode);
    assert_eq!(c.act(Cancel, now), Cancelled);
    assert!(c.active.key(now).is_err());
    assert_eq!(c.act(ConfirmCode, now), Rejected(Error::Stale));
    assert_eq!(c.act(SupplyCode, now), WarnCode);
    assert_eq!(c.act(ConfirmCode, now), Recovered);
    assert_eq!(c.recover(first, now), Err(Error::Stale));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Google, now), SessionOnly);
    c.recovery.clear();
    assert_eq!(c.act(Recover, now), Rejected(Error::Stale));
    assert!(!c.allows(ApprovePeer, now));
    assert_eq!(c.act(Clear, now), WarnClear);
    assert_eq!(c.act(Cancel, now), Cancelled);
    assert_eq!(c.act(ConfirmClear, now), Rejected(Error::Stale));
    assert!(c.service.spaces.contains_key(&space));
    assert_eq!(c.act(Clear, now), WarnClear);
    assert_eq!(c.act(ConfirmClear, now), Cleared);
    assert!(!c.service.spaces.contains_key(&space));
    assert!(c.active.account.identity(now).is_none());
    assert_eq!(c.active.edits.replicas[&space].items.len(), 4);
    assert_eq!(c.act(Google, now), SessionOnly);
    let next = c.active.space(now).unwrap();
    assert!(next.account == space.account && next != space);
    assert_eq!(c.act(CreateSpace, now), Created);
    assert!(c.service.spaces[&next].data.rows.is_empty());
    assert!(c.active.edits.replicas[&next].items.is_empty());
    assert_eq!(c.act(Close, now), WarnClose);
    assert_eq!(c.act(ConfirmClose, now), AccountRemoved);
    assert_eq!(c.act(Google, now), Rejected(Error::Disabled));
    assert!(c.service.spaces.is_empty());
    assert_eq!(c.active.edits.replicas[&space].items.len(), 4);
    assert_eq!(c.act(GitHub, now), SessionOnly);
}

#[test]
fn a_stale_remote_or_corrupt_input_cannot_overwrite_either_copy() {
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Confirm, now), Rejected(Error::Stale));
    let store = c.service.spaces.get_mut(&space).unwrap();
    store.data.rows.get_mut(&id(11)).unwrap().deleted = false;
    assert_eq!(c.act(Preview, now), Rejected(Error::WrongTarget));
    assert_eq!(c.act(Confirm, now), Rejected(Error::Stale));
    assert!(c.active.edits.replicas[&space].items.is_empty());
}

#[test]
fn quota_blocks_only_growth_pause_prevents_late_ack_and_a_recheck_does_not_resend() {
    let now = Instant::now();
    let mut c = Client::new(1, 2).unwrap();
    assert_eq!(c.act(Google, now), SessionOnly);
    send_favorite(&mut c, now);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(Pause, now), Paused);
    assert_eq!(c.act(ReturnEdit, now), Rejected(Error::Stale));
    assert_eq!(c.active.account.pending_count(now), Some(1));
    assert_eq!(c.act(Limit, now), AtLimit);
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert!(c.summary(false, now).contains("用量已达 80%"));
    assert_eq!(c.act(Confirm, now), AtLimit);
    assert_eq!(c.active.account.pending_count(now), Some(3));
    assert_eq!(c.service.spaces[&space].data.revision, id(2));
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.active.account.pending_count(now), Some(3));
    assert_eq!(c.service.spaces[&space].quota().used, 0);
    assert_eq!(c.act(LiftLimit, now), LimitLifted);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert_eq!(c.active.account.pending_count(now), Some(0));
    assert_eq!(c.service.spaces[&space].data.rows.len(), 4);
}

#[test]
fn submitted_changes_are_idempotent_only_for_the_same_device_and_batch() {
    use iris_app::account::sync::PreviewError;
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    let from = c
        .other
        .access(&c.service, Authority::Iris(space), now)
        .unwrap();
    let other = c
        .active
        .access(&c.service, Authority::Iris(space), now)
        .unwrap();
    let rows: Vec<_> = c.service.spaces[&space]
        .data
        .rows
        .values()
        .cloned()
        .collect();
    assert_eq!(
        c.service.submit(other, id(1), rows.clone(), now).err(),
        Some(PreviewError::WrongOwner)
    );
    let ack = c.service.submit(from, id(1), rows.clone(), now).unwrap();
    assert_eq!(ack.revision, id(2));
    assert_eq!(
        c.service.submit(from, id(1), rows[1..].to_vec(), now).err(),
        Some(PreviewError::Stale)
    );
    assert_eq!(c.service.spaces[&space].data.revision, id(2));
}

#[test]
fn an_expired_cursor_forces_a_complete_comparison_without_reviving_deletes() {
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), Merged);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Backup, now), BackedUp);
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    let after_retention = now + Duration::from_secs(31 * 86_400);
    assert_eq!(c.act(SwitchDevice, after_retention), Switched);
    assert_eq!(c.act(Google, after_retention), SessionOnly);
    assert_eq!(c.act(SupplyCode, after_retention), WarnCode);
    assert_eq!(c.act(ConfirmCode, after_retention), Recovered);
    assert_eq!(c.act(SelectAll, after_retention), Selected);
    assert_eq!(c.act(Preview, after_retention), Reviewed);
    assert!(
        c.summary(false, after_retention)
            .contains("游标已过期，已全量比对")
    );
    assert_eq!(c.act(Confirm, after_retention), Merged);
    assert!(c.service.spaces[&space].backup.is_none());
    assert!(
        c.active.edits.replicas[&space].items[&id(11)]
            .doc
            .record()
            .value
            .is_none()
    );
}

#[test]
fn explicit_linking_adds_a_second_login_but_never_opens_the_repository_or_unlocks_data() {
    let now = Instant::now();
    let mut c = seeded(now);
    let space = c.active.space(now).unwrap();
    let old = c
        .active
        .access(&c.service, Authority::Iris(space), now)
        .unwrap();
    assert_eq!(c.act(Bind, now), Rejected(Error::OwnedElsewhere));
    assert_eq!(c.act(LinkFree, now), SessionOnly);
    assert!(!c.service.authorized(old, now));
    assert!(c.active.account.identity(now).unwrap().methods == Methods::Both);
    assert!(!c.allows(ReadRepo, now));
    assert!(c.summary(true, now).contains("A · Google + GitHub"));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(GitHub, now), SessionOnly);
    assert!(c.active.space(now).unwrap() != space);
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(LinkedLogin, now), SessionOnly);
    assert!(c.active.space(now).unwrap() == space);
    assert!(c.active.key(now).is_err());
    assert_eq!(c.act(Recover, now), Recovered);
    assert_eq!(c.act(UnlinkFree, now), SessionOnly);
    assert_eq!(c.act(Remove, now), Rejected(Error::LastProvider));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(LinkedLogin, now), Rejected(Error::Stale));
    assert_eq!(c.act(Google, now), SessionOnly);
    assert!(c.active.space(now).unwrap() == space);
}

#[test]
fn changed_quota_requires_review_even_if_no_records_changed() {
    let now = Instant::now();
    let mut c = Client::new(1, 2).unwrap();
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.act(CreateSpace, now), Created);
    assert_eq!(c.act(Samples, now), Edited);
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    let space = c.active.space(now).unwrap();
    let revision = c.active.edits.replicas[&space].revision;
    c.service.spaces.get_mut(&space).unwrap().limit = 0;
    assert_eq!(c.act(Confirm, now), Rejected(Error::Stale));
    assert!(c.active.edits.replicas[&space].revision == revision);
    assert!(c.service.spaces[&space].data.rows.is_empty());
    assert!(c.active.edits.waiting.is_empty());
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), AtLimit);
}

#[test]
fn another_device_cannot_inherit_a_new_recovery_code_after_revocation() {
    let now = Instant::now();
    let mut c = paired(now);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(RevokePeer, now), WarnRevoke);
    assert_eq!(c.act(ConfirmRevoke, now), DeviceRevoked);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.act(Recover, now), Rejected(Error::Stale));
    assert!(c.active.key(now).is_err());
    assert_eq!(c.act(ConfirmCode, now), Rejected(Error::Stale));
    assert_eq!(c.act(SupplyCode, now), WarnCode);
    assert_eq!(c.act(Cancel, now), Cancelled);
    assert!(c.active.key(now).is_err());
    assert!(
        !c.service.spaces[&c.active.space(now).unwrap()]
            .devices
            .contains(&c.active.local.device)
    );
}

#[test]
fn another_device_must_refresh_its_identity_after_a_provider_change() {
    let now = Instant::now();
    let mut c = paired(now);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(LinkFree, now), SessionOnly);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert!(!c.allows(LinkFree, now));
    assert!(c.active.account.identity(now).is_none());
    assert_eq!(c.act(LinkedLogin, now), SessionOnly);
    assert!(c.allows(UnlinkFree, now));
    assert!(c.active.key(now).is_err());
}

#[test]
fn offline_logout_is_local_first_and_reconnect_withdraws_only_the_requested_grants() {
    let now = Instant::now();
    let mut c = Client::new(1, 2).unwrap();
    assert_eq!(c.act(Google, now), SessionOnly);
    send_favorite(&mut c, now);
    assert_eq!(c.act(GrantRepo, now), SessionOnly);
    assert_eq!(c.act(GrantSource, now), SessionOnly);
    let space = c.active.space(now).unwrap();
    let selected = c
        .active
        .access(&c.service, Authority::Iris(space), now)
        .unwrap();
    let repo = c
        .active
        .access(&c.service, Authority::External(repository()), now)
        .unwrap();
    let web = c
        .active
        .access(&c.service, Authority::External(source()), now)
        .unwrap();
    assert_eq!(
        c.service.withdraw(&Rc::new(selected)),
        Err(Error::WrongTarget)
    );
    let calls = c.service.calls;
    assert_eq!(c.act(Disconnect, now), Disconnected);
    assert_eq!(c.act(RevokeRepo, now), WithdrawalPending);
    assert_eq!(c.act(SignOut, now), WithdrawalPending);
    assert!(c.summary(false, now).contains("远端撤销待确认"));
    assert!(c.summary(true, now).contains("Remote revocation pending"));
    assert_eq!(c.active.vault.session.len(), 1);
    assert!(c.active.account.identity(now).is_none());
    assert!(!c.active.granted(repository(), now));
    assert!(c.active.granted(source(), now));
    for action in [
        ReadSource,
        ReadRepo,
        ReturnEdit,
        Google,
        GitHub,
        Recover,
        ExportPreview,
    ] {
        assert_eq!(c.act(action, now), Rejected(Error::Stale));
    }
    assert_eq!(c.service.calls, calls);
    assert!(c.service.authorized(selected, now));
    assert!(c.service.authorized(repo, now));
    assert_eq!(c.act(Reconnect, now), Reconnected);
    assert_eq!(c.service.calls, calls + 2);
    assert!(!c.service.authorized(selected, now));
    assert!(!c.service.authorized(repo, now));
    assert!(c.service.authorized(web, now));
    assert!(!c.summary(false, now).contains("远端撤销待确认"));
    assert_eq!(c.act(GitHub, now), SessionOnly);
    assert_eq!(c.active.account.pending_count(now), Some(0));
    assert_eq!(c.act(ExportPreview, now), Rejected(Error::Stale));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.active.account.pending_count(now), Some(1));
    assert_eq!(c.act(Recover, now), Recovered);
    assert_eq!(c.act(Favorites, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), Merged);
    assert_eq!(c.active.account.pending_count(now), Some(0));
    assert_eq!(c.service.spaces[&space].data.revision, id(2));
}

#[test]
fn a_lost_device_keeps_readable_local_work_but_cannot_resume_after_revocation() {
    let now = Instant::now();
    let mut c = paired(now);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), Merged);
    assert_eq!(c.act(Disconnect, now), Disconnected);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(RevokePeer, now), WarnRevoke);
    assert_eq!(c.act(ConfirmRevoke, now), DeviceRevoked);
    let calls = c.service.calls;
    let head = c.service.spaces[&space].data.revision;
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert!(c.active.key(now).is_ok());
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert!(c.summary(false, now).contains("本机待合并 1"));
    assert_eq!(c.act(ExportPreview, now), ExportReady);
    for action in [
        Preview,
        Confirm,
        Recover,
        ApprovePeer,
        Restore,
        RevokePeer,
        Clear,
        Close,
    ] {
        assert_eq!(c.act(action, now), Rejected(Error::Stale));
    }
    assert_eq!(c.service.calls, calls);
    assert_eq!(c.act(Reconnect, now), AccessLost);
    assert!(c.active.account.identity(now).is_none());
    assert!(c.active.key(now).is_err());
    assert_eq!(c.act(Google, now), SessionOnly);
    assert_eq!(c.act(Recover, now), Rejected(Error::Stale));
    assert_eq!(c.act(Preview, now), Rejected(Error::Stale));
    assert_eq!(c.act(ExportPreview, now), ExportReady);
    assert_eq!(c.service.spaces[&space].data.revision, head);
    assert!(!c.service.spaces[&space].data.rows[&id(11)].deleted);
    assert!(
        c.active.edits.replicas[&space].items[&id(11)]
            .doc
            .record()
            .value
            .is_none()
    );
}

#[test]
fn an_offline_export_contains_both_rewatch_positions_and_no_service_state() {
    let now = Instant::now();
    let mut c = paired(now);
    assert_eq!(c.act(Samples, now), Edited);
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(KeepBoth, now), Preserved);
    assert_eq!(c.act(Limit, now), AtLimit);
    assert_eq!(c.act(Disconnect, now), Disconnected);
    let calls = c.service.calls;
    assert_eq!(c.act(ExportPreview, now), ExportReady);
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("synthetic-local.json");
    c.active
        .export(
            c.active.space(now).unwrap(),
            now,
            std::fs::File::create_new(&output).unwrap(),
        )
        .unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row.as_object().unwrap().len(), 2);
        assert_eq!(row["document"].as_object().unwrap().len(), 2);
        assert!(row["document"]["object"].is_number());
        assert!(row["document"]["body"].is_object());
    }
    assert_eq!(rows[3]["document"]["body"]["Progress"]["millis"], 300_000);
    assert_eq!(
        rows[3]["alternate"]["body"]["Progress"]["millis"],
        3_600_000
    );
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.service.calls, calls);
    assert_eq!(c.act(Reconnect, now), Reconnected);
    assert_eq!(c.act(Preview, now), Rejected(Error::Stale));
    assert_eq!(c.act(Favorites, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    let space = c.active.space(now).unwrap();
    assert!(c.service.spaces[&space].data.rows[&id(11)].deleted);
    assert_eq!(c.act(SignOut, now), SignedOut);
    c.recovery.clear();
    assert_eq!(c.act(Google, now), SessionOnly);
    assert!(c.active.key(now).is_err());
    assert_eq!(c.act(ExportPreview, now), ExportReady);
    assert!(!c.allows(SupplyCode, now));
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert_eq!(c.act(GitHub, now), SessionOnly);
    let mut empty = Vec::new();
    assert_eq!(
        c.active.export(space, now, &mut empty),
        Err(Error::Disabled)
    );
    assert!(empty.is_empty());
}

#[test]
fn archive_can_be_reviewed_after_clearing_or_closing_but_not_after_switching_owner() {
    let now = Instant::now();
    let mut c = seeded(now);
    let first = c.active.space(now).unwrap();
    assert!(!c.allows(RetainedPreview, now));
    assert_eq!(c.act(Clear, now), WarnClear);
    assert_eq!(c.act(ConfirmClear, now), Cleared);
    assert_eq!(c.act(RetainedPreview, now), RetainedReady);
    assert_eq!(
        c.act(RetainedPreview, now + LIFETIME),
        Rejected(Error::Stale)
    );
    assert_eq!(c.act(Google, now + LIFETIME), SessionOnly);
    let now = now + LIFETIME;
    assert_eq!(c.act(RetainedPreview, now), RetainedReady);
    assert_eq!(c.act(ExportPreview, now), Rejected(Error::Stale));
    let next = c.active.space(now).unwrap();
    assert_eq!(c.act(CreateSpace, now), Created);
    assert_eq!(c.act(Samples, now), Edited);
    assert_eq!(c.act(Close, now), WarnClose);
    assert_eq!(c.act(ConfirmClose, now), AccountRemoved);
    let calls = c.service.calls;
    assert_eq!(c.act(RetainedPreview, now), RetainedReady);
    for space in [first, next] {
        let mut stream = Vec::new();
        c.active.export(space, now, &mut stream).unwrap();
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&stream).unwrap();
        assert_eq!(rows.len(), 4);
    }
    assert_eq!(c.service.calls, calls);
    assert!(c.service.spaces.is_empty());
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert!(!c.allows(RetainedPreview, now));
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(GitHub, now), SessionOnly);
    assert!(!c.allows(RetainedPreview, now));
    let mut stream = Vec::new();
    assert_eq!(
        c.active.export(first, now, &mut stream),
        Err(Error::Disabled)
    );
    assert!(stream.is_empty());
    assert_eq!(c.act(SignOut, now), SignedOut);
    assert!(!c.allows(RetainedPreview, now));
}

#[test]
fn an_idle_backup_expires_even_when_no_client_moves_the_cursor() {
    let now = Instant::now();
    let mut c = seeded(now);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(Backup, now), BackedUp);
    let store = c.service.spaces.get_mut(&space).unwrap();
    let end = now + Duration::from_secs(30 * 86_400);
    assert!(store.can_restore(end - Duration::from_secs(1)));
    assert!(!store.can_restore(end));
    assert_eq!(store.restore(end - Duration::from_secs(1)), Ok(()));
    assert_eq!(store.restore(end), Err(Error::Stale));
    assert!(store.backup.is_none());
    assert_eq!(store.data.rows.len(), 4);
}

#[test]
fn budget_pressure_preserves_deletions_and_requires_a_fresh_review_after_rate_limiting() {
    let now = Instant::now();
    let mut c = Client::new(1, 2).unwrap();
    assert_eq!(c.act(Google, now), SessionOnly);
    send_favorite(&mut c, now);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    let space = c.active.space(now).unwrap();
    assert_eq!(c.act(SelectAll, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Pressure, now), BudgetWarning);
    assert!(c.summary(false, now).contains("预算预警"));
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), RateLimited);
    assert_eq!(c.active.account.pending_count(now), Some(3));
    assert_eq!(c.service.spaces[&space].data.rows.len(), 1);
    assert_eq!(c.act(ExportPreview, now), ExportReady);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(GitHub, now), SessionOnly);
    assert_eq!(c.act(CreateSpace, now), NewSpacePaused);
    assert_eq!(c.service.spaces.len(), 1);
    assert_eq!(c.act(SwitchDevice, now), Switched);
    assert_eq!(c.act(Pause, now), Paused);
    assert_eq!(c.act(RemoveFavorite, now), Edited);
    assert_eq!(c.act(Favorites, now), Selected);
    assert_eq!(c.act(Preview, now), Reviewed);
    assert_eq!(c.act(Confirm, now), EditHeld);
    assert_eq!(c.act(ReturnEdit, now), Committed);
    assert!(c.service.spaces[&space].data.rows[&id(11)].deleted);
    assert_eq!(c.active.account.pending_count(now), Some(3));
    let end = now + Duration::from_secs(30);
    assert!(
        c.summary(true, end - Duration::from_secs(1))
            .contains("Budget warning")
    );
    assert!(!c.summary(true, end).contains("Budget warning"));
    assert_eq!(c.act(Confirm, end), Rejected(Error::Stale));
    assert_eq!(c.act(SelectAll, end), Selected);
    assert_eq!(c.act(Preview, end), Reviewed);
    assert_eq!(c.act(Confirm, end), EditHeld);
    assert_eq!(c.act(ReturnEdit, end), Committed);
    assert_eq!(c.active.account.pending_count(end), Some(0));
    assert_eq!(c.service.spaces[&space].data.rows.len(), 4);
    assert_eq!(c.act(SwitchDevice, end), Switched);
    assert_eq!(c.act(CreateSpace, end), Created);
}
