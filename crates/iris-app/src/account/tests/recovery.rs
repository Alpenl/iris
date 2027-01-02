mod devices;
mod reconnect;

use super::*;
use crate::account::sync::{
    Category, Cost, Coverage, Decision, Key, LocalRow, Preview, PreviewError, Quota, Record,
    RemoteRow, Resolution, Snapshot, Stamp, Value, preview,
};

const CATEGORIES: &[Category] = &[Category::Favorite, Category::Progress];

fn cost(change: u64, previous: u64, next: u64) -> Cost {
    Cost {
        change: id(change),
        previous,
        next,
    }
}

fn quota(used: u64, limit: u64) -> Quota {
    Quota { used, limit }
}

fn snap<T>(stamp: Stamp, rows: &[T]) -> Snapshot<'_, T> {
    Snapshot {
        stamp,
        rows,
        coverage: Coverage::Full,
    }
}

fn at(revision: u64) -> Stamp {
    Stamp {
        local: local(),
        space: space(10),
        revision: id(revision),
    }
}

fn favorite(value: bool) -> Record {
    Record {
        key: Key {
            category: Category::Favorite,
            id: id(1),
        },
        value: value.then_some(Value::Favorite),
    }
}

fn progress(session: u64, millis: u64) -> Record {
    Record {
        key: Key {
            category: Category::Progress,
            id: id(2),
        },
        value: Some(Value::Progress {
            session: id(session),
            millis,
        }),
    }
}

fn edit(record: Record, change: u64) -> LocalRow {
    local_row(record, None, Some(change))
}

fn local_row(record: Record, base: Option<u64>, change: Option<u64>) -> LocalRow {
    LocalRow {
        record,
        base: base.map(id),
        change: change.map(id),
    }
}

fn remote_row(record: Record, revision: u64) -> RemoteRow {
    RemoteRow {
        record,
        revision: id(revision),
    }
}

fn compare(
    a: &Account,
    local: &[LocalRow],
    remote: &[RemoteRow],
    now: Instant,
) -> Result<Preview, PreviewError> {
    compare_at(a, local, snap(at(8), remote), now)
}

fn compare_at(
    a: &Account,
    local: &[LocalRow],
    remote: Snapshot<'_, RemoteRow>,
    now: Instant,
) -> Result<Preview, PreviewError> {
    preview(
        a,
        a.lease(Authority::Iris(space(10)), now).unwrap(),
        CATEGORIES,
        snap(at(4), local),
        remote,
        now,
    )
}

fn deliver(
    a: &mut Account,
    left: &[LocalRow],
    right: Snapshot<'_, RemoteRow>,
    now: Instant,
    quota: Quota,
    costs: &[Cost],
    expected: &[Id],
) {
    let head = right.stamp;
    let batch = compare_at(a, left, right, now)
        .unwrap()
        .confirm_pending(a, at(4), head, now, quota, costs)
        .unwrap();
    let (delivery, ack) = batch
        .dispatch(a, at(4), head, now, |_, ids| {
            accepted(head.revision.get() + 1, ids)
        })
        .unwrap();
    delivery
        .acknowledge(a, at(4), head, now, ack, |ack| ack.changes == expected)
        .unwrap();
}

#[test]
fn preserve_both_sessions_fence_old_snapshots_and_revoke_cursors() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [
        local_row(favorite(true), Some(2), None),
        local_row(progress(2, 300_000), Some(2), Some(3)),
    ];
    let right = [
        remote_row(favorite(false), 5),
        remote_row(progress(1, 3_600_000), 6),
    ];
    let failed = compare(&a, &left, &right, now).unwrap();
    assert_eq!(
        failed.merge(&mut a, at(4), at(8), now, &[], |_| None).err(),
        Some(PreviewError::CommitFailed)
    );
    let plan = compare(&a, &left, &right, now).unwrap();
    let cursor = plan
        .merge(&mut a, at(4), at(8), now, &[], |rows| {
            assert_eq!(rows.len(), 2);
            assert!(rows[0].local.record == favorite(false) && rows[0].local.base == Some(id(5)));
            assert!(rows[1].local == left[1] && rows[1].alternate == Some(right[1]));
            Some(id(5))
        })
        .unwrap();
    assert!(cursor.resume(&a, at(5), CATEGORIES, now).unwrap() == at(8));
    assert!(cursor.resume(&a, at(6), CATEGORIES, now).is_err());
    assert!(
        cursor
            .resume(&a, at(5), &[Category::NamedList], now)
            .is_err()
    );
    let stale = compare(&a, &left, &right, now).unwrap();
    a.pause_sync();
    assert!(cursor.resume(&a, at(5), CATEGORIES, now).is_err());
    assert!(stale.review(&a, now).is_none());
    assert!(
        stale
            .merge(&mut a, at(4), at(8), now, &[], |_| panic!())
            .is_err()
    );
    assert!(a.identity(now).is_some());
}

#[test]
fn a_resolution_must_be_explicit_and_rebased_with_a_fresh_change_id() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [local_row(progress(2, 300_000), Some(2), Some(3))];
    let right = [remote_row(progress(1, 3_600_000), 6)];
    let key = left[0].record.key;
    for choice in [
        vec![(key, Resolution::Local { change: id(3) })],
        vec![(favorite(true).key, Resolution::Remote)],
        vec![(key, Resolution::Remote), (key, Resolution::Remote)],
    ] {
        let plan = compare(&a, &left, &right, now).unwrap();
        assert!(
            plan.merge(&mut a, at(4), at(8), now, &choice, |_| panic!())
                .is_err()
        );
    }
    let plan = compare(&a, &left, &right, now).unwrap();
    let cursor = plan
        .merge(
            &mut a,
            at(4),
            at(8),
            now,
            &[(key, Resolution::Local { change: id(9) })],
            |rows| {
                assert!(rows[0].local.record == left[0].record && rows[0].alternate.is_none());
                assert_eq!(
                    (rows[0].local.base, rows[0].local.change),
                    (Some(id(6)), Some(id(9)))
                );
                Some(id(5))
            },
        )
        .unwrap();
    let chosen = [LocalRow {
        base: Some(id(6)),
        change: Some(id(9)),
        ..left[0]
    }];
    let reviewed = compare(&a, &chosen, &right, now).unwrap();
    assert_eq!(
        reviewed.review(&a, now).unwrap().rows[0].decision,
        Decision::OfferLocal
    );
    assert!(a.logout().is_some());
    let _other = login(&mut a, 11, now);
    assert!(cursor.resume(&a, at(5), CATEGORIES, now).is_err());
    assert!(a.logout().is_some());
    let _fresh = login(&mut a, 10, now);
    assert!(cursor.resume(&a, at(5), CATEGORIES, now).is_err());
}

#[test]
fn missing_remote_data_is_not_a_deletion_or_permission_to_resurrect() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let deleted = local_row(favorite(false), Some(5), None);
    let old = remote_row(favorite(true), 4);
    assert_eq!(
        compare(&a, &[deleted], &[old], now).err(),
        Some(PreviewError::Stale)
    );
    let later = RemoteRow {
        revision: id(6),
        ..old
    };
    let preview = compare(&a, &[deleted], &[later], now).unwrap();
    assert_eq!(
        preview.review(&a, now).unwrap().rows[0].decision,
        Decision::Conflict
    );
    compare(&a, &[deleted], &[], now)
        .unwrap()
        .merge(&mut a, at(4), at(8), now, &[], |rows| {
            assert!(rows[0].local == deleted);
            Some(id(5))
        })
        .unwrap();
}

#[test]
fn quota_defers_only_growth_and_rechecks_the_exact_active_bytes() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [
        local_row(favorite(false), Some(6), Some(7)),
        local_row(progress(4, 3_000), None, Some(8)),
    ];
    let right = [remote_row(favorite(true), 6)];
    let (erase, grow) = (cost(7, 10, 0), cost(8, 0, 5));
    let over = || quota(103, 100);
    let approve = |a: &mut Account, costs: &[Cost]| {
        compare(a, &left, &right, now)
            .unwrap()
            .confirm_pending(a, at(4), at(8), now, over(), costs)
    };
    for costs in [
        vec![grow],
        vec![erase, erase],
        vec![erase, cost(9, 0, 5)],
        vec![cost(7, 10, 1), grow],
        vec![cost(7, 104, 0), grow],
        vec![erase, cost(8, 0, 0)],
    ] {
        assert_eq!(
            approve(&mut a, &costs).err(),
            Some(PreviewError::InconsistentRecord)
        );
        assert_eq!(a.pending_count(now), Some(0));
    }
    let batch = approve(&mut a, &[grow, erase]).unwrap();
    let (delivery, response) = batch
        .dispatch(&a, at(4), at(8), now, |_, ids| {
            assert_eq!(ids, [erase.change]);
            accepted(9, ids)
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(2));
    a.pause_sync();
    assert!(
        delivery
            .acknowledge(&mut a, at(4), at(8), now, response, |_| panic!())
            .is_err()
    );
    assert_eq!(a.pending_count(now), Some(2));
    deliver(
        &mut a,
        &left,
        snap(at(8), &right),
        now,
        over(),
        &[grow, erase],
        &[id(7)],
    );
    assert_eq!(a.pending_count(now), Some(1));
    assert_eq!(
        compare(&a, &left[1..], &[], now).err(),
        Some(PreviewError::Stale)
    );
    let deleted = [remote_row(favorite(false), 9)];
    let after_delete = snap(at(9), &deleted);
    let near_max = quota(u64::MAX - 1, u64::MAX);
    assert_eq!(
        compare_at(&a, &left[1..], after_delete, now)
            .unwrap()
            .confirm_pending(&mut a, at(4), at(9), now, near_max, &[grow])
            .err(),
        Some(PreviewError::OverQuota)
    );
    assert_eq!(a.pending_count(now), Some(1));
    deliver(
        &mut a,
        &left[1..],
        after_delete,
        now,
        quota(93, 100),
        &[grow],
        &[grow.change],
    );
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn successful_delivery_fences_a_second_preview_of_the_same_change() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [local_row(favorite(true), None, Some(11))];
    let stale = compare(&a, &left, &[], now).unwrap();
    let costs = [cost(11, 0, 40)];
    let q = || quota(60, 100);
    deliver(&mut a, &left, snap(at(8), &[]), now, q(), &costs, &[id(11)]);
    assert!(stale.review(&a, now).is_none());
    assert_eq!(
        stale
            .confirm_pending(&mut a, at(4), at(8), now, q(), &costs)
            .err(),
        Some(PreviewError::Stale)
    );
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn accepting_a_snapshot_rejects_a_late_full_pull_even_with_no_overlapping_keys() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let older = |a: &Account| {
        preview(
            a,
            a.lease(Authority::Iris(space(10)), now).unwrap(),
            CATEGORIES,
            snap(at(5), &[]),
            snap(at(7), &[]),
            now,
        )
    };
    let newer = compare(&a, &[], &[remote_row(favorite(false), 8)], now).unwrap();
    let late = older(&a).unwrap();
    newer
        .merge(&mut a, at(4), at(8), now, &[], |rows| {
            assert!(rows[0].local.record == favorite(false) && rows[0].local.base == Some(id(8)));
            Some(id(5))
        })
        .unwrap();
    assert!(late.review(&a, now).is_none());
    assert_eq!(older(&a).err(), Some(PreviewError::Stale));
    assert_eq!(
        compare(&a, &[], &[remote_row(favorite(true), 9)], now).err(),
        Some(PreviewError::Stale)
    );
}

#[test]
fn resolving_a_parked_edit_clears_only_the_committed_change() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let edits = [
        local_row(favorite(true), None, Some(3)),
        local_row(progress(1, 60_000), None, Some(4)),
    ];
    let costs = [3, 4].map(|n| cost(n, 0, 2));
    let approved = compare(&a, &edits, &[], now)
        .unwrap()
        .confirm_pending(
            &mut a,
            at(4),
            at(8),
            now,
            quota(u64::MAX - 3, u64::MAX),
            &costs,
        )
        .unwrap();
    let (pending, reply) = approved
        .dispatch(&a, at(4), at(8), now, |_, ids| {
            assert_eq!(ids, [id(3)]);
            accepted(9, ids)
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(2));
    let remote = [remote_row(progress(2, 5_000), 6)];
    let decisions = [(edits[1].record.key, Resolution::Remote)];
    assert_eq!(
        compare(&a, &edits, &remote, now)
            .unwrap()
            .merge(&mut a, at(4), at(8), now, &decisions, |_| None)
            .err(),
        Some(PreviewError::CommitFailed)
    );
    assert_eq!(a.pending_count(now), Some(2));
    compare(&a, &edits, &remote, now)
        .unwrap()
        .merge(&mut a, at(4), at(8), now, &decisions, |rows| {
            assert!(
                rows[0].local == edits[0]
                    && rows[1].local.change.is_none()
                    && rows[1].local.record == remote[0].record
            );
            Some(id(5))
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
    assert_eq!(
        pending.acknowledge(&mut a, at(4), at(8), now, reply, |_| panic!()),
        Err(PreviewError::Stale)
    );
    assert_eq!(a.pending_count(now), Some(1));
}

#[test]
fn merge_clears_stale_outbox_pending_when_row_local_missing_or_unchanged_on_convergence() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);

    // 1. Park two pending edits in account.outbox.pending via confirm_pending (OverQuota).
    let fav_edit = local_row(favorite(true), None, Some(3));
    let prog_edit = local_row(progress(1, 60_000), None, Some(4));
    let costs = [cost(3, 0, 20), cost(4, 0, 20)];
    assert_eq!(
        compare(&a, &[fav_edit, prog_edit], &[], now)
            .unwrap()
            .confirm_pending(&mut a, at(4), at(8), now, quota(0, 10), &costs)
            .err(),
        Some(PreviewError::OverQuota)
    );
    assert_eq!(a.pending_count(now), Some(2));

    // 2. Local favorite was cleared (row.local == None) while remote has favorite -> TakeRemote;
    //    local progress was rolled back to change == None matching remote -> Equivalent.
    let local_after_rollback = [local_row(progress(1, 60_000), Some(6), None)];
    let remote = [
        remote_row(favorite(true), 5),
        remote_row(progress(1, 60_000), 6),
    ];
    let plan = compare(&a, &local_after_rollback, &remote, now).unwrap();
    let review = plan.review(&a, now).unwrap();
    assert_eq!(review.rows[0].decision, Decision::TakeRemote);
    assert!(review.rows[0].local.is_none());
    assert_eq!(review.rows[1].decision, Decision::Equivalent);
    assert_eq!(review.rows[1].local.and_then(|l| l.change), None);
    plan.merge(&mut a, at(4), at(8), now, &[], |_| Some(id(5)))
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));

    // 3. Also cover TakeRemote when row.local is Some(change: None) with older base,
    //    while preserving an unrelated OfferLocal pending item.
    let fav_edit2 = local_row(favorite(true), None, Some(10));
    let prog_edit2 = local_row(progress(2, 120_000), None, Some(11));
    assert_eq!(
        compare_at(&a, &[fav_edit2, prog_edit2], snap(at(9), &[]), now)
            .unwrap()
            .confirm_pending(
                &mut a,
                at(4),
                at(9),
                now,
                quota(0, 10),
                &[cost(10, 0, 20), cost(11, 0, 20)],
            )
            .err(),
        Some(PreviewError::OverQuota)
    );
    assert_eq!(a.pending_count(now), Some(2));
    // Favorite rolled back locally to base=5, change=None while remote is rev=9 (TakeRemote);
    // Progress remains OfferLocal with pending change 11.
    let local_mixed = [local_row(favorite(true), Some(5), None), prog_edit2];
    let remote_newer = [remote_row(favorite(false), 9)];
    let plan2 = compare_at(&a, &local_mixed, snap(at(9), &remote_newer), now).unwrap();
    let review2 = plan2.review(&a, now).unwrap();
    assert_eq!(review2.rows[0].decision, Decision::TakeRemote);
    assert_eq!(review2.rows[1].decision, Decision::OfferLocal);
    plan2
        .merge(&mut a, at(4), at(9), now, &[], |_| Some(id(6)))
        .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
}
