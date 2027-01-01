mod devices;
mod reconnect;

use super::*;
use crate::account::sync::{
    Category, Coverage, Decision, Key, LocalRow, Preview, PreviewError, Record, RemoteRow,
    Resolution, Snapshot, Stamp, Value, preview,
};

const CATEGORIES: &[Category] = &[Category::Favorite, Category::Progress];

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
    preview(
        a,
        a.lease(Authority::Iris(space(10)), now).unwrap(),
        CATEGORIES,
        Snapshot {
            stamp: at(4),
            rows: local,
            coverage: Coverage::Full,
        },
        Snapshot {
            stamp: at(8),
            rows: remote,
            coverage: Coverage::Full,
        },
        now,
    )
}

fn deliver(
    a: &mut Account,
    left: &[LocalRow],
    right: &[RemoteRow],
    now: Instant,
    quota: crate::account::sync::Quota,
    costs: &[crate::account::sync::Cost],
    expected: &[Id],
) {
    let batch = compare(a, left, right, now)
        .unwrap()
        .confirm_pending(a, at(4), at(8), now, quota, costs)
        .unwrap();
    let (delivery, ack) = batch
        .dispatch(a, at(4), at(8), now, |_, ids| ids.to_vec())
        .unwrap();
    delivery
        .acknowledge(a, at(4), at(8), now, ack, |ids| ids == expected)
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
    use crate::account::sync::{Cost, Quota};
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [
        local_row(favorite(false), Some(6), Some(7)),
        local_row(progress(4, 3_000), None, Some(8)),
    ];
    let right = [remote_row(favorite(true), 6)];
    let erase = Cost {
        change: id(7),
        previous: 10,
        next: 0,
    };
    let grow = Cost {
        change: id(8),
        previous: 0,
        next: 5,
    };
    let over = || Quota {
        used: 103,
        limit: 100,
    };
    let approve = |a: &mut Account, costs: &[Cost]| {
        compare(a, &left, &right, now)
            .unwrap()
            .confirm_pending(a, at(4), at(8), now, over(), costs)
    };
    for costs in [
        vec![grow],
        vec![erase, erase],
        vec![
            erase,
            Cost {
                change: id(9),
                ..grow
            },
        ],
        vec![Cost { next: 1, ..erase }, grow],
        vec![
            Cost {
                previous: 104,
                ..erase
            },
            grow,
        ],
        vec![erase, Cost { next: 0, ..grow }],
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
            ids.to_vec()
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
    deliver(&mut a, &left, &right, now, over(), &[grow, erase], &[id(7)]);
    assert_eq!(a.pending_count(now), Some(1));
    assert_eq!(
        compare(&a, &left[1..], &[], now)
            .unwrap()
            .confirm_pending(
                &mut a,
                at(4),
                at(8),
                now,
                Quota {
                    used: u64::MAX - 1,
                    limit: u64::MAX
                },
                &[grow]
            )
            .err(),
        Some(PreviewError::OverQuota)
    );
    assert_eq!(a.pending_count(now), Some(1));
    deliver(
        &mut a,
        &left[1..],
        &[],
        now,
        Quota {
            used: 93,
            limit: 100,
        },
        &[grow],
        &[grow.change],
    );
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn successful_delivery_fences_a_second_preview_of_the_same_change() {
    use crate::account::sync::{Cost, Quota};
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let left = [local_row(favorite(true), None, Some(11))];
    let stale = compare(&a, &left, &[], now).unwrap();
    let costs = [Cost {
        change: id(11),
        previous: 0,
        next: 40,
    }];
    let quota = || Quota {
        used: 60,
        limit: 100,
    };
    deliver(&mut a, &left, &[], now, quota(), &costs, &[id(11)]);
    assert!(stale.review(&a, now).is_none());
    assert_eq!(
        stale
            .confirm_pending(&mut a, at(4), at(8), now, quota(), &costs)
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
            Snapshot {
                stamp: at(5),
                rows: &[],
                coverage: Coverage::Full,
            },
            Snapshot {
                stamp: at(7),
                rows: &[],
                coverage: Coverage::Full,
            },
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
    use crate::account::sync::{Cost, Quota};
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let edits = [
        local_row(favorite(true), None, Some(3)),
        local_row(progress(1, 60_000), None, Some(4)),
    ];
    let costs = [3, 4].map(|n| Cost {
        change: id(n),
        previous: 0,
        next: 2,
    });
    let approved = compare(&a, &edits, &[], now)
        .unwrap()
        .confirm_pending(
            &mut a,
            at(4),
            at(8),
            now,
            Quota {
                used: u64::MAX - 3,
                limit: u64::MAX,
            },
            &costs,
        )
        .unwrap();
    let (pending, reply) = approved
        .dispatch(&a, at(4), at(8), now, |_, ids| {
            assert_eq!(ids, [id(3)]);
            ids.to_vec()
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
