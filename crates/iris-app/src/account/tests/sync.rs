//! Fixtures represent already paired, local records. No service or media I/O.
use super::*;
use crate::account::sync::{
    Category, Cost, Coverage, Decision, Key, LocalRow, PreviewError, Quota, Record, RemoteRow,
    Snapshot, Stamp, Value, preview,
};

const EMPTY: Quota = Quota {
    used: 0,
    limit: 100,
};

fn new_change(n: u64) -> [Cost; 1] {
    [Cost {
        change: id(n),
        previous: 0,
        next: 1,
    }]
}

fn stamp(account: u64, revision: u64) -> Stamp {
    Stamp {
        local: local(),
        space: space(account),
        revision: id(revision),
    }
}

fn snap<T>(stamp: Stamp, rows: &[T]) -> Snapshot<'_, T> {
    Snapshot {
        stamp,
        rows,
        coverage: Coverage::Full,
    }
}

fn record(kind: Category, n: u64, value: Option<Value>) -> Record {
    Record {
        key: Key {
            category: kind,
            id: id(n),
        },
        value,
    }
}

fn edited(record: Record) -> LocalRow {
    LocalRow {
        record,
        base: Some(id(1)),
        change: Some(record.key.id),
    }
}

fn remote(record: Record) -> RemoteRow {
    RemoteRow {
        record,
        revision: id(2),
    }
}

fn fav(n: u64) -> Record {
    record(Category::Favorite, n, Some(Value::Favorite))
}

fn fav_row(n: u64, base: Option<u64>, change: u64) -> LocalRow {
    LocalRow {
        record: fav(n),
        base: base.map(id),
        change: Some(id(change)),
    }
}

fn lease_for(a: &Account, who: u64, now: Instant) -> Lease {
    a.lease(Authority::Iris(space(who)), now).unwrap()
}

fn preview_favs(
    a: &Account,
    who: u64,
    (ours, theirs): (Stamp, Stamp),
    local: &[LocalRow],
    remote: &[RemoteRow],
    now: Instant,
) -> crate::account::sync::Preview {
    preview(
        a,
        lease_for(a, who, now),
        &[Category::Favorite],
        snap(ours, local),
        snap(theirs, remote),
        now,
    )
    .unwrap()
}

fn approve_favs(
    a: &mut Account,
    who: u64,
    stamps: (Stamp, Stamp),
    local: &[LocalRow],
    remote: &[RemoteRow],
    change: u64,
    now: Instant,
) -> Result<crate::account::sync::Batch, PreviewError> {
    preview_favs(a, who, stamps, local, remote, now).confirm_pending(
        a,
        stamps.0,
        stamps.1,
        now,
        EMPTY,
        &new_change(change),
    )
}

#[test]
fn old_sync_reply_and_confirmation_cannot_follow_a_b_a_or_cross_queues() {
    let now = Instant::now();
    let mut a = profile();
    let first = login(&mut a, 10, now);
    let saved = edited(record(Category::Bookmark, 1, Some(Value::Bookmark(id(31)))));
    let rows = [saved];
    let (local, cloud) = (snap(stamp(10, 3), &rows), snap(stamp(10, 8), &[]));
    let plan = preview(&a, first, &[Category::Bookmark], local, cloud, now).unwrap();
    let in_flight = lease_for(&a, 10, now);
    assert!(a.logout().is_some());
    let second = login(&mut a, 11, now);
    assert!(plan.review(&a, now).is_none());
    assert_eq!(
        preview(&a, second, &[Category::Bookmark], local, cloud, now).err(),
        Some(PreviewError::WrongOwner)
    );
    assert!(a.logout().is_some());
    let _fresh = login(&mut a, 10, now);
    assert!(plan.review(&a, now).is_none());
    assert_eq!(
        preview(&a, in_flight, &[Category::Bookmark], local, cloud, now).err(),
        Some(PreviewError::WrongOwner)
    );
    assert!(
        plan.confirm(&a, local.stamp, cloud.stamp, now, |_| panic!())
            .is_err()
    );
    assert!(rows == [saved]);
}

#[test]
fn progress_and_delete_edit_conflicts_keep_both_sides_and_deduplicate_favorites() {
    let now = Instant::now();
    let mut a = profile();
    let login = login(&mut a, 10, now);
    let watched = |n, millis| {
        record(
            Category::Progress,
            2,
            Some(Value::Progress {
                session: id(n),
                millis,
            }),
        )
    };
    let (rewind, hour, favorite) = (watched(2, 300_000), watched(1, 3_600_000), fav(1));
    let deleted = record(Category::NamedList, 3, None);
    let changed = record(Category::NamedList, 3, Some(Value::NamedList(id(7))));
    let private = record(Category::Bookmark, 4, Some(Value::Bookmark(id(6))));
    let local = [
        edited(favorite),
        edited(rewind),
        edited(deleted),
        edited(private),
        edited(favorite),
    ];
    let cloud = [
        remote(hour),
        remote(favorite),
        remote(changed),
        remote(favorite),
    ];
    let plan = preview(
        &a,
        login,
        &[Category::Favorite, Category::Progress, Category::NamedList],
        snap(stamp(10, 3), &local),
        snap(stamp(10, 4), &cloud),
        now,
    )
    .unwrap();
    let summary = plan.review(&a, now).unwrap();
    assert_eq!(
        (summary.local_count, summary.remote_count, summary.omitted),
        (4, 3, 1)
    );
    assert!(summary.space == space(10));
    assert!(!summary.selected.contains(&Category::Bookmark));
    assert_eq!(summary.conflicts(), 2);
    assert_eq!(summary.rows.len(), 3);
    let item = |key| summary.rows.iter().find(|row| row.key() == key).unwrap();
    assert_eq!(item(favorite.key).decision, Decision::Equivalent);
    for (left, right) in [(rewind, hour), (deleted, changed)] {
        let row = item(left.key);
        assert_eq!(row.decision, Decision::Conflict);
        assert!(row.local.unwrap().record == left && row.remote.unwrap().record == right);
    }
    assert_eq!(
        plan.confirm(&a, stamp(10, 3), stamp(10, 4), now, |items| items.len()),
        Ok(3)
    );
}

#[test]
fn no_implicit_deletions_and_only_explicit_tombstones_match_the_observed_revision() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let gone = record(Category::Favorite, 1, None);
    let cloud = [remote(fav(1))];
    let st = (stamp(10, 1), stamp(10, 2));
    let view = preview_favs(&a, 10, st, &[], &cloud, now);
    assert_eq!(
        view.review(&a, now).unwrap().rows[0].decision,
        Decision::TakeRemote
    );
    assert!(
        view.confirm(&a, stamp(10, 3), stamp(10, 2), now, |_| panic!())
            .is_err()
    );
    for (base, decision) in [
        (None, Decision::Conflict),
        (Some(id(1)), Decision::Conflict),
        (Some(id(2)), Decision::OfferLocal),
    ] {
        let pending = [LocalRow {
            record: gone,
            base,
            change: Some(id(2)),
        }];
        let view = preview_favs(&a, 10, st, &pending, &cloud, now);
        assert_eq!(view.review(&a, now).unwrap().rows[0].decision, decision);
    }
}

#[test]
fn incomplete_history_invalid_rows_and_reused_change_ids_stop_a_merge() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let (live, other) = (fav(1), fav(2));
    let wrong = record(Category::NamedList, 3, Some(Value::Favorite));
    let dup = LocalRow {
        change: Some(id(1)),
        ..edited(other)
    };
    let make = |rows: &[LocalRow], coverage| {
        let mut remote = snap(stamp(10, 4), &[]);
        remote.coverage = coverage;
        preview(
            &a,
            lease_for(&a, 10, now),
            &[Category::Favorite, Category::NamedList],
            snap(stamp(10, 2), rows),
            remote,
            now,
        )
    };
    for coverage in [Coverage::CursorExpired, Coverage::Partial] {
        assert_eq!(
            make(&[], coverage).err(),
            Some(PreviewError::FullSnapshotRequired)
        );
    }
    let broken = record(Category::Favorite, 1, None);
    for bad in [
        vec![edited(wrong)],
        vec![edited(live), dup],
        vec![edited(live), edited(broken)],
    ] {
        assert!(make(&bad, Coverage::Full).is_err());
    }
}

#[test]
fn quota_allows_reduction_while_full_and_never_overflows() {
    let quota = Quota {
        used: 103,
        limit: 100,
    };
    assert!(quota.warn());
    for (old, new, ok) in [(0, 1, false), (1, 0, true), (1, 1, true), (104, 0, false)] {
        assert_eq!(quota.can_replace(old, new), ok);
    }
    let near = Quota {
        used: u64::MAX - 1,
        limit: u64::MAX,
    };
    assert!(near.warn() && near.can_replace(0, 1) && !near.can_replace(0, 2));
    assert!(
        Quota {
            used: 80,
            limit: 100
        }
        .warn()
    );
    assert!(
        !Quota {
            used: 80,
            limit: 101
        }
        .warn()
    );
}

#[test]
fn unrelated_grants_and_expired_sessions_cannot_read_or_confirm_preview() {
    let now = Instant::now();
    let mut a = profile();
    let iris = login(&mut a, 10, now);
    let external = authorize(&mut a, source(9), now);
    let (ours, theirs) = (snap(stamp(10, 3), &[]), snap(stamp(10, 4), &[]));
    assert_eq!(
        preview(&a, external, &[Category::Progress], ours, theirs, now).err(),
        Some(PreviewError::WrongOwner)
    );
    let plan = preview(&a, iris, &[Category::Progress], ours, theirs, now).unwrap();
    assert!(plan.review(&profile(), now).is_none());
    assert!(plan.review(&a, later(now)).is_none());
    assert!(
        plan.confirm(&a, ours.stamp, theirs.stamp, later(now), |_| panic!())
            .is_err()
    );
}

#[test]
fn selections_and_revision_headers_are_rechecked_and_a_missing_remote_never_resurrects_an_item() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let rows = [edited(fav(1))];
    let (ours, theirs) = (snap(stamp(10, 3), &rows), snap(stamp(10, 4), &[]));
    assert_eq!(
        preview(&a, lease_for(&a, 10, now), &[], ours, theirs, now).err(),
        Some(PreviewError::EmptySelection)
    );
    let mut foreign = theirs;
    foreign.stamp.local.channel = id(711);
    assert_eq!(
        preview(
            &a,
            lease_for(&a, 10, now),
            &[Category::Favorite],
            ours,
            foreign,
            now
        )
        .err(),
        Some(PreviewError::WrongOwner)
    );
    let view = preview(
        &a,
        lease_for(&a, 10, now),
        &[Category::Favorite],
        ours,
        theirs,
        now,
    )
    .unwrap();
    assert_eq!(
        view.review(&a, now).unwrap().rows[0].decision,
        Decision::Unpaired
    );
    assert!(
        view.confirm(&a, ours.stamp, stamp(10, 19), now, |_| panic!())
            .is_err()
    );
}

#[test]
fn pending_ids_never_follow_a_different_login_or_a_replayed_approval() {
    let now = Instant::now();
    let mut account = profile();
    assert_eq!(account.pending_count(now), None);
    let _lease = login(&mut account, 10, now);
    let rows = [fav_row(1, None, 1)];
    let st = (stamp(10, 3), stamp(10, 8));
    let plan = preview_favs(&account, 10, st, &rows, &[], now);
    assert_eq!(account.pending_count(now), Some(0));
    let approved = plan
        .confirm_pending(&mut account, st.0, st.1, now, EMPTY, &new_change(1))
        .unwrap();
    assert_eq!(account.pending_count(now), Some(1));
    assert!(account.logout().is_some());
    let _second = login(&mut account, 11, now);
    assert_eq!(account.pending_count(now), Some(0));
    assert!(
        approved
            .dispatch(&account, st.0, st.1, now, |_, _| panic!())
            .is_err()
    );
    assert!(account.logout().is_some());
    let _current = login(&mut account, 10, now);
    assert_eq!(account.pending_count(now), Some(1));
    let first = approve_favs(&mut account, 10, st, &rows, &[], 1, now).unwrap();
    let (inflight, response) = first
        .dispatch(&account, st.0, st.1, now, |_, ids| {
            assert_eq!(ids, [id(1)]);
            ids.to_vec()
        })
        .unwrap();
    let next = approve_favs(&mut account, 10, st, &rows, &[], 1, now).unwrap();
    assert!(
        inflight
            .acknowledge(&mut account, st.0, st.1, now, response, |_| panic!())
            .is_err()
    );
    let (inflight, response) = next
        .dispatch(&account, st.0, st.1, now, |_, ids| ids.to_vec())
        .unwrap();
    assert!(
        inflight
            .acknowledge(&mut account, st.0, st.1, now, response, |_| false)
            .is_err()
    );
    assert_eq!(account.pending_count(now), Some(1));
}

#[test]
fn queued_identity_and_receipts_must_match_before_a_local_commit() {
    let now = Instant::now();
    let mut account = profile();
    let _lease = login(&mut account, 10, now);
    let st = (stamp(10, 1), stamp(10, 2));
    let approve =
        |a: &mut Account, key, base| approve_favs(a, 10, st, &[fav_row(key, base, 7)], &[], 7, now);
    assert_eq!(
        approve(&mut account, 1, Some(1)).err(),
        Some(PreviewError::NoPendingChanges)
    );
    assert_eq!(account.pending_count(now), Some(0));

    let batch = approve(&mut account, 1, None).unwrap();
    assert!(
        batch
            .dispatch(&account, st.0, stamp(10, 3), now, |_, _| panic!())
            .is_err()
    );
    assert_eq!(
        approve(&mut account, 2, None).err(),
        Some(PreviewError::InconsistentRecord)
    );
    for receipt in [&[][..], &[id(8)], &[id(7), id(7)]] {
        let batch = approve(&mut account, 1, None).unwrap();
        let (delivery, receipt) = batch
            .dispatch(&account, st.0, st.1, now, |_, _| receipt)
            .unwrap();
        assert_eq!(
            delivery.acknowledge(&mut account, st.0, st.1, now, receipt, |_| panic!()),
            Err(PreviewError::InconsistentRecord)
        );
        assert_eq!(account.pending_count(now), Some(1));
    }
    let batch = approve(&mut account, 1, None).unwrap();
    assert!(
        batch
            .dispatch(&account, st.0, st.1, later(now), |_, _| panic!())
            .is_err()
    );
    assert_eq!(account.pending_count(later(now)), None);
}

#[test]
fn a_reused_change_number_cannot_replace_or_clear_a_parked_edit_after_switching_back() {
    let now = Instant::now();
    let mut account = profile();
    let st = |who| (stamp(who, 4), stamp(who, 8));
    let plan = |a: &Account, who, base, remote_value| {
        let observed = RemoteRow {
            record: record(Category::Favorite, 7, remote_value),
            revision: id(base),
        };
        preview_favs(
            a,
            who,
            st(who),
            &[fav_row(7, Some(base), 7)],
            &[observed],
            now,
        )
    };
    let approve = |a: &mut Account, who, base| {
        let (ours, theirs) = st(who);
        plan(a, who, base, None).confirm_pending(a, ours, theirs, now, EMPTY, &new_change(7))
    };
    // The two principals can independently edit the same record with the
    // same change number. Neither can rebase the other's parked change.
    for (who, base) in [(10, 2), (11, 3)] {
        login(&mut account, who, now);
        assert_eq!(account.pending_count(now), Some(0));
        approve(&mut account, who, base).unwrap();
        assert_eq!(account.pending_count(now), Some(1));
        assert!(account.logout().is_some());
    }
    login(&mut account, 10, now);
    let (ours, theirs) = st(10);
    let batch = approve(&mut account, 10, 2).unwrap();
    let mut committed = false;
    let merged = plan(&account, 10, 3, Some(Value::Favorite)).merge(
        &mut account,
        ours,
        theirs,
        now,
        &[],
        |_| {
            committed = true;
            Some(id(5))
        },
    );
    assert_eq!(account.pending_count(now), Some(1));
    assert!(!committed && merged.err() == Some(PreviewError::InconsistentRecord));
    assert_eq!(
        plan(&account, 10, 3, None).confirm(&account, ours, theirs, now, |_| panic!()),
        Err(PreviewError::InconsistentRecord)
    );
    assert_eq!(
        approve(&mut account, 10, 3).err(),
        Some(PreviewError::InconsistentRecord)
    );
    // An invalid review must not retire the still-valid approval either.
    let (delivery, reply) = batch
        .dispatch(&account, ours, theirs, now, |_, ids| ids.to_vec())
        .unwrap();
    delivery
        .acknowledge(&mut account, ours, theirs, now, reply, |ids| ids == [id(7)])
        .unwrap();
    assert_eq!(account.pending_count(now), Some(0));
    assert!(account.logout().is_some());
    login(&mut account, 11, now);
    assert_eq!(account.pending_count(now), Some(1));
}

#[test]
fn guest_and_two_accounts_keep_late_successes_grants_and_unsent_edits_separate() {
    let now = Instant::now();
    let mut service = Service::default();
    let start = |client: &mut Account, server: &mut Service, provider, who| {
        let request = client.begin(Action::Login(provider), now, later(now))?;
        client.accept_callback(&request, provider, now)?;
        let response = client.exchange(&request, now, |r| server.reply(r, provider, who, now))?;
        Ok::<_, Error>((request, response))
    };
    let mut offline = Account::for_profile(ProfileMode::Normal, local(), id(4), None);
    assert_eq!(
        start(&mut offline, &mut service, GOOGLE, 10).err(),
        Some(Error::Disabled)
    );
    assert!(
        offline.pending_count(now).is_none() && service.exchanges == 0 && service.saved.is_empty()
    );

    let mut client = profile();
    let mut sent = Vec::new();
    let mut send = |client: &mut Account, who| {
        let st = (stamp(who, 4), stamp(who, 8));
        client.lease(Authority::Iris(space(who)), now)?;
        let batch = approve_favs(client, who, st, &[fav_row(who, None, 7)], &[], 7, now).unwrap();
        Some(
            batch
                .dispatch(client, st.0, st.1, now, |slot, ids| {
                    sent.push((slot.authority, ids.to_vec()));
                    ids.to_vec()
                })
                .unwrap(),
        )
    };
    assert!(send(&mut client, 10).is_none());
    let first = client
        .begin(Action::Login(GOOGLE), now, later(now))
        .unwrap();
    service
        .answer(&mut client, &first, GOOGLE, 10, now)
        .unwrap();
    let (repo, media) = (
        authorize(&mut client, repository(), now),
        authorize(&mut client, source(9), now),
    );
    let (delivery_a, ack_a) = send(&mut client, 10).unwrap();
    assert_eq!(client.pending_count(now), Some(1));
    assert!(client.logout().is_some());
    assert!(!repo.live(now) && !media.live(now) && client.pending_count(now).is_none());

    // Both exchanges succeed at the mock service with the same email and
    // opaque credential number. Deliver A's result to B's new attempt first.
    let (cancelled, late) = start(&mut client, &mut service, GOOGLE, 10).unwrap();
    assert!(client.logout().is_none());
    let (current, actual) = start(&mut client, &mut service, GITHUB, 11).unwrap();
    assert!(!cancelled.live(now));
    assert_eq!(
        client.finish_response(&current, late, now, |_| panic!()),
        Err(Error::Stale)
    );
    assert!(current.live(now));
    assert_eq!(
        client.finish_response(&current, actual, now, |slot| {
            assert!(slot.authority == Authority::Iris(space(11)));
            Err(VaultError::Unavailable)
        }),
        Ok(Retention::SessionOnly)
    );
    assert_eq!((service.exchanges, service.saved.len()), (3, 1));
    assert_eq!(client.pending_count(now), Some(0));
    assert!(send(&mut client, 10).is_none());

    let src = Authority::External(source(9));
    let current_source = client.lease(src, now).unwrap();
    assert!(client.resolve(&media, src, now).is_none());
    assert!(
        client
            .resolve(&current_source, Authority::Iris(space(11)), now)
            .is_none()
    );
    assert!(client.revoke(repository()).is_some());
    assert!(
        client
            .lease(Authority::External(repository()), now)
            .is_none()
    );
    assert!(client.resolve(&current_source, src, now).is_some());

    let (delivery_b, ack_b) = send(&mut client, 11).unwrap();
    assert!(sent == [10, 11].map(|who| (Authority::Iris(space(who)), vec![id(7)])));
    assert_eq!(
        delivery_a.acknowledge(
            &mut client,
            stamp(10, 4),
            stamp(10, 8),
            now,
            ack_a,
            |_| panic!()
        ),
        Err(PreviewError::Stale)
    );
    assert_eq!(client.pending_count(now), Some(1));
    delivery_b
        .acknowledge(&mut client, stamp(11, 4), stamp(11, 8), now, ack_b, |ids| {
            ids == [id(7)]
        })
        .unwrap();
    assert_eq!(client.pending_count(now), Some(0));
    assert!(client.logout().is_some());
    let back = client
        .begin(Action::Login(GOOGLE), now, later(now))
        .unwrap();
    service.answer(&mut client, &back, GOOGLE, 10, now).unwrap();
    assert_eq!(client.pending_count(now), Some(1));
    assert!(
        client
            .lease(Authority::External(repository()), now)
            .is_none()
    );
}
