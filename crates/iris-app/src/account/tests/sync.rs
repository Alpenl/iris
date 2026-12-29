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

fn snapshot<T>(stamp: Stamp, rows: &[T]) -> Snapshot<'_, T> {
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

#[test]
fn old_sync_reply_and_confirmation_cannot_follow_a_b_a_or_cross_queues() {
    let now = Instant::now();
    let mut a = profile();
    let first = login(&mut a, 10, now);
    let saved = edited(record(Category::Bookmark, 1, Some(Value::Bookmark(id(31)))));
    let rows = [saved];
    let local = snapshot(stamp(10, 3), &rows);
    let cloud = snapshot(stamp(10, 8), &[]);
    let plan = preview(&a, first, &[Category::Bookmark], local, cloud, now).unwrap();
    let in_flight = a.lease(Authority::Iris(space(10)), now).unwrap();
    assert!(a.logout().is_some());
    let second = login(&mut a, 11, now);
    assert!(plan.review(&a, now).is_none());
    assert!(matches!(
        preview(&a, second, &[Category::Bookmark], local, cloud, now),
        Err(PreviewError::WrongOwner)
    ));
    assert!(a.logout().is_some());
    let _fresh = login(&mut a, 10, now);
    assert!(plan.review(&a, now).is_none());
    assert!(matches!(
        preview(&a, in_flight, &[Category::Bookmark], local, cloud, now),
        Err(PreviewError::WrongOwner)
    ));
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
    let watched = |n, ms| {
        record(
            Category::Progress,
            2,
            Some(Value::Progress {
                session: id(n),
                millis: ms,
            }),
        )
    };
    let rewind = watched(2, 300_000);
    let hour = watched(1, 3_600_000);
    let favorite = record(Category::Favorite, 1, Some(Value::Favorite));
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
        snapshot(stamp(10, 3), &local),
        snapshot(stamp(10, 4), &cloud),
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
    let rows = &summary.rows;
    assert_eq!(rows.len(), 3);
    let item = |key| rows.iter().find(|row| row.key() == key).unwrap();
    assert_eq!(item(favorite.key).decision, Decision::Equivalent);
    for (left, right) in [(rewind, hour), (deleted, changed)] {
        let row = item(left.key);
        assert_eq!(row.decision, Decision::Conflict);
        assert!(row.local.unwrap().record == left);
        assert!(row.remote.unwrap().record == right);
    }
    let result = plan.confirm(&a, stamp(10, 3), stamp(10, 4), now, |items| items.len());
    assert_eq!(result, Ok(3));
}

#[test]
fn no_implicit_deletions_and_only_explicit_tombstones_match_the_observed_revision() {
    let now = Instant::now();
    let mut a = profile();
    let lease = login(&mut a, 10, now);
    let live = record(Category::Favorite, 1, Some(Value::Favorite));
    let gone = record(Category::Favorite, 1, None);
    let cloud = [remote(live)];
    let view = preview(
        &a,
        lease,
        &[Category::Favorite],
        snapshot(stamp(10, 1), &[]),
        snapshot(stamp(10, 2), &cloud),
        now,
    )
    .unwrap();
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
        let lease = a.lease(Authority::Iris(space(10)), now).unwrap();
        let view = preview(
            &a,
            lease,
            &[Category::Favorite],
            snapshot(stamp(10, 1), &pending),
            snapshot(stamp(10, 2), &cloud),
            now,
        )
        .unwrap();
        assert_eq!(view.review(&a, now).unwrap().rows[0].decision, decision);
    }
}

#[test]
fn incomplete_history_invalid_rows_and_reused_change_ids_stop_a_merge() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let live = record(Category::Favorite, 1, Some(Value::Favorite));
    let other = record(Category::Favorite, 2, Some(Value::Favorite));
    let wrong = record(Category::NamedList, 3, Some(Value::Favorite));
    let dup = LocalRow {
        change: Some(id(1)),
        ..edited(other)
    };
    let make = |rows: &[LocalRow], coverage| {
        let mut remote = snapshot(stamp(10, 4), &[]);
        remote.coverage = coverage;
        preview(
            &a,
            a.lease(Authority::Iris(space(10)), now).unwrap(),
            &[Category::Favorite, Category::NamedList],
            snapshot(stamp(10, 2), rows),
            remote,
            now,
        )
    };
    for coverage in [Coverage::CursorExpired, Coverage::Partial] {
        assert!(matches!(
            make(&[], coverage),
            Err(PreviewError::FullSnapshotRequired)
        ));
    }
    assert!(make(&[edited(wrong)], Coverage::Full).is_err());
    assert!(make(&[edited(live), dup], Coverage::Full).is_err());
    let broken = record(Category::Favorite, 1, None);
    assert!(make(&[edited(live), edited(broken)], Coverage::Full).is_err());
}

#[test]
fn quota_allows_reduction_while_full_and_never_overflows() {
    let quota = Quota {
        used: 103,
        limit: 100,
    };
    assert!(quota.warn());
    assert!(!quota.can_replace(0, 1));
    assert!(quota.can_replace(1, 0));
    assert!(quota.can_replace(1, 1));
    assert!(!quota.can_replace(104, 0));
    let near = Quota {
        used: u64::MAX - 1,
        limit: u64::MAX,
    };
    assert!(near.warn());
    assert!(near.can_replace(0, 1));
    assert!(!near.can_replace(0, 2));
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
    let ours = snapshot(stamp(10, 3), &[]);
    let theirs = snapshot(stamp(10, 4), &[]);
    assert!(matches!(
        preview(&a, external, &[Category::Progress], ours, theirs, now),
        Err(PreviewError::WrongOwner)
    ));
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
    let lease = || a.lease(Authority::Iris(space(10)), now).unwrap();
    let rows = [edited(record(Category::Favorite, 1, Some(Value::Favorite)))];
    let ours = snapshot(stamp(10, 3), &rows);
    let theirs = snapshot(stamp(10, 4), &[]);
    assert!(matches!(
        preview(&a, lease(), &[], ours, theirs, now),
        Err(PreviewError::EmptySelection)
    ));
    let mut foreign = theirs;
    foreign.stamp.local.channel = id(711);
    assert!(matches!(
        preview(&a, lease(), &[Category::Favorite], ours, foreign, now),
        Err(PreviewError::WrongOwner)
    ));
    let preview = preview(&a, lease(), &[Category::Favorite], ours, theirs, now).unwrap();
    assert_eq!(
        preview.review(&a, now).unwrap().rows[0].decision,
        Decision::Unpaired
    );
    assert!(
        preview
            .confirm(&a, ours.stamp, stamp(10, 19), now, |_| panic!())
            .is_err()
    );
}

#[test]
fn pending_ids_never_follow_a_different_login_or_a_replayed_approval() {
    let now = Instant::now();
    let mut account = profile();
    assert_eq!(account.pending_count(now), None);
    let lease = login(&mut account, 10, now);
    let rows = [LocalRow {
        record: record(Category::Favorite, 1, Some(Value::Favorite)),
        base: None,
        change: Some(id(1)),
    }];
    let local = snapshot(stamp(10, 3), &rows);
    let remote = snapshot(stamp(10, 8), &[]);
    let plan = preview(&account, lease, &[Category::Favorite], local, remote, now).unwrap();
    assert_eq!(account.pending_count(now), Some(0));
    let approved = plan
        .confirm_pending(
            &mut account,
            local.stamp,
            remote.stamp,
            now,
            EMPTY,
            &new_change(1),
        )
        .unwrap();
    assert_eq!(account.pending_count(now), Some(1));
    assert!(account.logout().is_some());
    let _second = login(&mut account, 11, now);
    assert_eq!(account.pending_count(now), Some(0));
    assert!(
        approved
            .dispatch(&account, local.stamp, remote.stamp, now, |_, _| panic!())
            .is_err()
    );
    assert!(account.logout().is_some());
    let current = login(&mut account, 10, now);
    assert_eq!(account.pending_count(now), Some(1));
    let approve = |account: &mut Account, lease| {
        preview(account, lease, &[Category::Favorite], local, remote, now)
            .unwrap()
            .confirm_pending(
                account,
                local.stamp,
                remote.stamp,
                now,
                EMPTY,
                &new_change(1),
            )
            .unwrap()
    };
    let first = approve(&mut account, current);
    let (inflight, response) = first
        .dispatch(&account, local.stamp, remote.stamp, now, |_, ids| {
            assert_eq!(ids, [id(1)]);
            ids.to_vec()
        })
        .unwrap();
    let fresh = account.lease(Authority::Iris(space(10)), now).unwrap();
    let next = approve(&mut account, fresh);
    assert!(
        inflight
            .acknowledge(
                &mut account,
                local.stamp,
                remote.stamp,
                now,
                response,
                |_| panic!()
            )
            .is_err()
    );
    let (inflight, response) = next
        .dispatch(&account, local.stamp, remote.stamp, now, |_, ids| {
            ids.to_vec()
        })
        .unwrap();
    assert!(
        inflight
            .acknowledge(
                &mut account,
                local.stamp,
                remote.stamp,
                now,
                response,
                |_| false
            )
            .is_err()
    );
    assert_eq!(account.pending_count(now), Some(1));
}

#[test]
fn queued_identity_and_receipts_must_match_before_a_local_commit() {
    let now = Instant::now();
    let mut account = profile();
    let _lease = login(&mut account, 10, now);
    let ours = stamp(10, 1);
    let theirs = stamp(10, 2);
    let approve = |account: &mut Account, key, base| {
        let rows = [LocalRow {
            record: record(Category::Favorite, key, Some(Value::Favorite)),
            change: Some(id(7)),
            base,
        }];
        let lease = account.lease(Authority::Iris(ours.space), now).unwrap();
        preview(
            account,
            lease,
            &[Category::Favorite],
            snapshot(ours, &rows),
            snapshot(theirs, &[]),
            now,
        )
        .unwrap()
        .confirm_pending(account, ours, theirs, now, EMPTY, &new_change(7))
    };
    assert!(matches!(
        approve(&mut account, 1, Some(id(1))),
        Err(PreviewError::NoPendingChanges)
    ));
    assert_eq!(account.pending_count(now), Some(0));

    let batch = approve(&mut account, 1, None).unwrap();
    assert!(
        batch
            .dispatch(&account, ours, stamp(10, 3), now, |_, _| panic!())
            .is_err()
    );
    assert!(matches!(
        approve(&mut account, 2, None),
        Err(PreviewError::InconsistentRecord)
    ));
    for receipt in [&[][..], &[id(8)], &[id(7), id(7)]] {
        let batch = approve(&mut account, 1, None).unwrap();
        let (delivery, receipt) = batch
            .dispatch(&account, ours, theirs, now, |_, _| receipt)
            .unwrap();
        assert_eq!(
            delivery.acknowledge(&mut account, ours, theirs, now, receipt, |_| panic!()),
            Err(PreviewError::InconsistentRecord)
        );
        assert_eq!(account.pending_count(now), Some(1));
    }
    let batch = approve(&mut account, 1, None).unwrap();
    assert!(
        batch
            .dispatch(&account, ours, theirs, later(now), |_, _| panic!())
            .is_err()
    );
    assert_eq!(account.pending_count(later(now)), None);
}
