//! Four distinct local clients, one paired space. These are synthetic
//! client-side snapshots, not a service storing plaintext records.
use super::*;
use crate::account::sync::{Batch, Cost, Delivery, Quota};

struct Client {
    account: Account,
    local: Stamp,
    now: Instant,
}

impl Client {
    fn open(device: u64, now: Instant) -> Self {
        let owner = Local {
            device: id(device),
            profile: id(100 + device),
            ..local()
        };
        let mut account = Account::for_profile(
            ProfileMode::Normal,
            owner,
            id(200 + device),
            Some(space(10).service),
        );
        assert_eq!(account.pending_count(now), None);
        let _lease = login(&mut account, 10, now);
        Self {
            account,
            local: Stamp {
                local: owner,
                ..at(4)
            },
            now,
        }
    }

    fn snapshot<'a>(&self, revision: u64, rows: &'a [RemoteRow]) -> Snapshot<'a, RemoteRow> {
        Snapshot {
            stamp: Stamp {
                revision: id(revision),
                ..self.local
            },
            rows,
            coverage: Coverage::Full,
        }
    }

    fn review(
        &self,
        rows: &[LocalRow],
        remote: Snapshot<'_, RemoteRow>,
    ) -> Result<Preview, PreviewError> {
        let lease = self
            .account
            .lease(Authority::Iris(self.local.space), self.now)
            .unwrap();
        preview(
            &self.account,
            lease,
            CATEGORIES,
            Snapshot {
                stamp: self.local,
                rows,
                coverage: Coverage::Full,
            },
            remote,
            self.now,
        )
    }

    fn approve(&mut self, plan: Preview, head: Stamp, costs: &[Cost]) -> Batch {
        plan.confirm_pending(
            &mut self.account,
            self.local,
            head,
            self.now,
            Quota { used: 8, limit: 16 },
            costs,
        )
        .unwrap()
    }

    fn send(&self, batch: Batch, head: Stamp, expected: &[Id]) -> (Delivery, Response<Vec<Id>>) {
        batch
            .dispatch(&self.account, self.local, head, self.now, |slot, ids| {
                assert!(slot.local == self.local.local);
                assert!(slot.authority == Authority::Iris(self.local.space));
                assert_eq!(ids, expected);
                ids.to_vec()
            })
            .unwrap()
    }
}

fn cost(change: u64, previous: u64, next: u64) -> Cost {
    Cost {
        change: id(change),
        previous,
        next,
    }
}

fn published(record: Record, revision: u64) -> RemoteRow {
    RemoteRow {
        record,
        revision: id(revision),
    }
}

// A deliberate rewind remains selectable in both directions. The later
// snapshot is shared with the two offline clients only after acknowledgement.
fn rewatch(windows: &mut Client, mac: &mut Client, baseline: RemoteRow) -> RemoteRow {
    let now = windows.now;
    let hour = edit(progress(1, 3_600_000), 11);
    let rewind = edit(progress(2, 300_000), 12);
    let initial = [baseline, baseline];
    let first = windows.snapshot(2, &initial);
    assert!(matches!(
        mac.review(&[rewind], first),
        Err(PreviewError::WrongOwner)
    ));
    let plan = windows.review(&[hour, hour], first).unwrap();
    let summary = plan.review(&windows.account, now).unwrap();
    assert_eq!((summary.local_count, summary.remote_count), (1, 1));
    let batch = windows.approve(plan, first.stamp, &[cost(11, 0, 1)]);
    let (delivery, reply) = windows.send(batch, first.stamp, &[id(11)]);
    delivery
        .acknowledge(
            &mut windows.account,
            windows.local,
            first.stamp,
            now,
            reply,
            |ids| ids == [id(11)],
        )
        .unwrap();
    let watched = published(hour.record, 3);

    let incoming = [baseline, watched, watched];
    let head = mac.snapshot(3, &incoming);
    let plan = mac.review(&[rewind], head).unwrap();
    assert_eq!(plan.review(&mac.account, now).unwrap().conflicts(), 1);
    let cursor = plan
        .merge(&mut mac.account, mac.local, head.stamp, now, &[], |rows| {
            assert_eq!(rows.len(), 2);
            assert!(rows[1].local == rewind && rows[1].alternate == Some(watched));
            Some(id(5))
        })
        .unwrap();
    mac.local.revision = id(5);
    assert!(
        cursor
            .resume(&mac.account, mac.local, CATEGORIES, now)
            .unwrap()
            == head.stamp
    );
    let choice = [(rewind.record.key, Resolution::Local { change: id(13) })];
    let rebased = LocalRow {
        base: Some(watched.revision),
        change: Some(id(13)),
        ..rewind
    };
    let plan = mac.review(&[rewind], head).unwrap();
    plan.merge(
        &mut mac.account,
        mac.local,
        head.stamp,
        now,
        &choice,
        |rows| {
            assert!(rows[1].local == rebased && rows[1].alternate.is_none());
            Some(id(6))
        },
    )
    .unwrap();
    // Choosing this position created a new local change even though the
    // offline client never attempted to send the earlier edit.
    assert_eq!(mac.account.pending_count(now), Some(1));
    assert!(
        cursor
            .resume(&mac.account, mac.local, CATEGORIES, now)
            .is_err()
    );
    mac.local.revision = id(6);
    let plan = mac.review(&[rebased], head).unwrap();
    let batch = mac.approve(plan, head.stamp, &[cost(13, 1, 1)]);
    let (delivery, reply) = mac.send(batch, head.stamp, &[id(13)]);
    delivery
        .acknowledge(&mut mac.account, mac.local, head.stamp, now, reply, |ids| {
            ids == [id(13)]
        })
        .unwrap();
    assert_eq!(mac.account.pending_count(now), Some(0));
    let chosen = published(rewind.record, 4);

    let saved = LocalRow {
        record: hour.record,
        base: Some(watched.revision),
        change: None,
    };
    let latest = [baseline, chosen];
    let head = windows.snapshot(4, &latest);
    let plan = windows.review(&[saved], head).unwrap();
    let conflict = &plan.review(&windows.account, now).unwrap().rows[1];
    assert_eq!(conflict.decision, Decision::Conflict);
    assert!(conflict.local == Some(saved) && conflict.remote == Some(chosen));
    plan.merge(
        &mut windows.account,
        windows.local,
        head.stamp,
        now,
        &[(saved.record.key, Resolution::Remote)],
        |rows| {
            assert!(rows[1].local.record == rewind.record);
            assert_eq!(rows[1].local.change, None);
            Some(id(5))
        },
    )
    .unwrap();
    chosen
}

#[test]
fn four_clients_reconcile_offline_favorites_after_rewatch_and_a_lost_reply() {
    let now = Instant::now();
    let [mut windows, mut mac, mut wayland, mut x11] =
        [1, 2, 3, 4].map(|device| Client::open(device, now));
    let baseline = published(favorite(true), 2);
    let mut second = favorite(true);
    second.key.id = id(9);
    let remove = LocalRow {
        base: Some(baseline.revision),
        ..edit(favorite(false), 21)
    };
    let restore = LocalRow {
        base: Some(baseline.revision),
        ..edit(favorite(true), 31)
    };
    let edits = [remove, edit(second, 22)];
    let offline = [restore, edit(second, 32)];
    let initial = [baseline];
    let old = wayland.snapshot(2, &initial);
    let costs = [cost(21, 1, 0), cost(22, 0, 1)];
    let plan = wayland.review(&edits, old).unwrap();
    let held = wayland.approve(plan, old.stamp, &costs);
    wayland.account.pause_sync();
    assert_eq!(wayland.account.pending_count(now), Some(2));
    assert!(matches!(
        held.dispatch(
            &wayland.account,
            wayland.local,
            old.stamp,
            now,
            |_, _| panic!()
        ),
        Err(PreviewError::Stale)
    ));
    let chosen = rewatch(&mut windows, &mut mac, baseline);
    let current = [baseline, chosen];
    let head = wayland.snapshot(4, &current);
    let expired = Snapshot {
        coverage: Coverage::CursorExpired,
        ..head
    };
    assert!(matches!(
        wayland.review(&edits, expired),
        Err(PreviewError::FullSnapshotRequired)
    ));
    let plan = wayland.review(&edits, head).unwrap();
    let batch = wayland.approve(plan, head.stamp, &costs);
    let (delivery, reply) = wayland.send(batch, head.stamp, &[id(21), id(22)]);
    assert!(wayland.account.logout().is_some());
    let _other = login(&mut wayland.account, 11, now);
    assert_eq!(wayland.account.pending_count(now), Some(0));
    assert!(matches!(
        delivery.acknowledge(
            &mut wayland.account,
            wayland.local,
            head.stamp,
            now,
            reply,
            |_| panic!()
        ),
        Err(PreviewError::Stale)
    ));
    assert!(wayland.account.logout().is_some());
    let _original = login(&mut wayland.account, 10, now);
    assert_eq!(wayland.account.pending_count(now), Some(2));

    // The original attempt had reached its destination. A fresh full pull
    // can confirm both changes without dispatching a duplicate.
    let tombstone = published(remove.record, 5);
    let added = published(second, 6);
    let received = [chosen, tombstone, added, added];
    let head = wayland.snapshot(6, &received);
    let plan = wayland.review(&edits, head).unwrap();
    let check = plan.review(&wayland.account, now).unwrap();
    assert_eq!(check.remote_count, 3);
    assert_eq!(check.conflicts(), 0);
    plan.merge(
        &mut wayland.account,
        wayland.local,
        head.stamp,
        now,
        &[],
        |rows| {
            assert!(rows.iter().all(|row| row.local.change.is_none()));
            Some(id(5))
        },
    )
    .unwrap();
    assert_eq!(wayland.account.pending_count(now), Some(0));

    let head = x11.snapshot(6, &received);
    let plan = x11.review(&offline, head).unwrap();
    let summary = plan.review(&x11.account, now).unwrap();
    assert_eq!(summary.conflicts(), 1);
    assert_eq!(summary.rows[0].decision, Decision::Conflict);
    assert_eq!(summary.rows[1].decision, Decision::Equivalent);
    plan.merge(&mut x11.account, x11.local, head.stamp, now, &[], |rows| {
        assert_eq!(rows.len(), 3);
        assert!(rows[0].local == restore && rows[0].alternate == Some(tombstone));
        assert!(rows[1].local.record == second && rows[1].local.change.is_none());
        assert!(rows[2].local.record == chosen.record);
        Some(id(5))
    })
    .unwrap();
}
