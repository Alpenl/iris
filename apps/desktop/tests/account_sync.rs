//! An offline desktop composition test. The two SQLite files contain only
//! synthetic fixtures in their own business collections. No sync service,
//! application profile discovery or credential store is enabled.
use iris_app::account::{
    Account, Action, Authority, Granted, Id, Identity, Local, Methods, Provider, Reply, Space,
    VaultError,
    sync::{
        self, Category, Coverage, Cursor, Key, LocalRow, Merged, Preview, PreviewError, Record,
        RemoteRow, Snapshot, Stamp, Value,
    },
};
use iris_data::{
    Profile, ProfileMode,
    db::{Change, Collection, Database, DbError},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const SELECTED: &[Category] = &[Category::Favorite, Category::Progress];
const ITEM: &str = "fixture-paired-item";

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

fn stamp(db: &Database<'_>, device: u64, revision: u64) -> Stamp {
    Stamp {
        local: Local {
            channel: id(1),
            profile: id(db.profile_id()),
            device: id(device),
        },
        space: Space {
            service: id(7),
            account: id(10),
            space: id(90),
        },
        revision: id(revision),
    }
}

fn signed_in(db: &Database<'_>, local: Local, space: Space, now: Instant) -> Account {
    let mut account = Account::for_profile(
        ProfileMode::Normal,
        local,
        id(db.session_id()),
        Some(space.service),
    );
    let deadline = now + Duration::from_secs(30);
    let provider = Provider::Google;
    let request = account
        .begin(Action::Login(provider), now, deadline)
        .unwrap();
    account.accept_callback(&request, provider, now).unwrap();
    let reply = Reply {
        device: local.device,
        expires_at: deadline,
        credential: id(5),
        grant: Granted::Iris(Identity {
            space,
            methods: Methods::Only(provider),
        }),
    };
    account
        .finish(&request, Ok(reply), now, |_| Err(VaultError::Unavailable))
        .unwrap();
    account
}

// Fixture values describe a previously paired item, never a locator. Stored
// revisions and changes do not include login state or authority to resume.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct Favorite {
    present: bool,
    base: Id,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct Position {
    session: Id,
    millis: u64,
    base: Id,
    change: Option<Id>,
    alternate: Option<(Id, u64, Id)>,
    observed: Id,
}

fn write(
    db: &mut Database<'_>,
    favorite: Favorite,
    position: Position,
    expected: [Option<u64>; 2],
) -> Result<u64, DbError> {
    let favorite = serde_json::to_vec(&favorite).unwrap();
    let position = serde_json::to_vec(&position).unwrap();
    db.commit(
        db.session_id(),
        &[
            Change {
                collection: Collection::Library,
                key: ITEM,
                expected: expected[0],
                value: &favorite,
            },
            Change {
                collection: Collection::Progress,
                key: ITEM,
                expected: expected[1],
                value: &position,
            },
        ],
    )
}

fn read(db: &Database<'_>) -> (Favorite, Position) {
    let favorite = db.get(Collection::Library, ITEM).unwrap().unwrap();
    let position = db.get(Collection::Progress, ITEM).unwrap().unwrap();
    assert_eq!(favorite.revision, position.revision);
    (
        serde_json::from_slice(&favorite.value).unwrap(),
        serde_json::from_slice(&position.value).unwrap(),
    )
}

fn seed(db: &mut Database<'_>, device: u64, live: bool, millis: u64, base: u64) {
    let favorite = Favorite {
        present: live,
        base: id(base),
    };
    let position = Position {
        session: id(device),
        millis,
        base: id(base),
        change: Some(id(device + 100)),
        alternate: None,
        observed: id(base),
    };
    assert_eq!(write(db, favorite, position, [None, None]), Ok(1));
}

fn records(favorite: Favorite, position: Position) -> [Record; 2] {
    [
        Record {
            key: Key {
                category: Category::Favorite,
                id: id(11),
            },
            value: favorite.present.then_some(Value::Favorite),
        },
        Record {
            key: Key {
                category: Category::Progress,
                id: id(11),
            },
            value: Some(Value::Progress {
                session: position.session,
                millis: position.millis,
            }),
        },
    ]
}

struct Pair {
    ours: Stamp,
    theirs: Stamp,
    edits: [LocalRow; 2],
    received: [RemoteRow; 2],
}

impl Pair {
    fn read(first: &Database<'_>, second: &Database<'_>) -> Self {
        let (favorite, position) = read(first);
        let [item, progress] = records(favorite, position);
        let (other, rewatch) = read(second);
        let [deleted, peer] = records(other, rewatch);
        let ours = stamp(first, 101, first.revision().unwrap());
        Self {
            ours,
            theirs: Stamp {
                revision: rewatch.observed,
                ..ours
            },
            edits: [
                LocalRow {
                    record: item,
                    base: Some(favorite.base),
                    change: None,
                },
                LocalRow {
                    record: progress,
                    base: Some(position.base),
                    change: position.change,
                },
            ],
            received: [
                RemoteRow {
                    record: deleted,
                    revision: other.base,
                },
                RemoteRow {
                    record: peer,
                    revision: rewatch.base,
                },
            ],
        }
    }

    fn review(
        &self,
        account: &Account,
        now: Instant,
        coverage: Coverage,
    ) -> Result<Preview, PreviewError> {
        let lease = account
            .lease(Authority::Iris(account.identity(now).unwrap().space), now)
            .unwrap();
        sync::preview(
            account,
            lease,
            SELECTED,
            Snapshot {
                stamp: self.ours,
                rows: &self.edits,
                coverage: Coverage::Full,
            },
            Snapshot {
                stamp: self.theirs,
                rows: &self.received,
                coverage,
            },
            now,
        )
    }

    fn apply(
        &self,
        account: &mut Account,
        db: &mut Database<'_>,
        now: Instant,
        expected: u64,
    ) -> Result<Cursor, PreviewError> {
        let plan = self.review(account, now, Coverage::Full)?;
        let current = stamp(db, 101, db.revision().unwrap());
        plan.merge(account, current, self.theirs, now, &[], |rows| {
            let [favorite, progress] = rows else {
                panic!("selected pair required")
            };
            assert!(favorite.local.record.key.category == Category::Favorite);
            let item = Favorite {
                present: favorite.local.record.value.is_some(),
                base: favorite.local.base.unwrap(),
            };
            let position = position(progress, self.theirs.revision);
            let result = write(
                db,
                item,
                position,
                [Some(current.revision.get()), Some(expected)],
            );
            if expected != current.revision.get() {
                assert_eq!(result, Err(DbError::Conflict));
            }
            result.ok().map(id)
        })
    }
}

fn position(row: &Merged, observed: Id) -> Position {
    let Some(Value::Progress { session, millis }) = row.local.record.value else {
        panic!("missing progress")
    };
    let peer = row.alternate.unwrap();
    let Some(Value::Progress {
        session: other,
        millis: elapsed,
    }) = peer.record.value
    else {
        panic!("missing peer")
    };
    Position {
        session,
        millis,
        base: row.local.base.unwrap(),
        change: row.local.change,
        alternate: Some((other, elapsed, peer.revision)),
        observed,
    }
}

#[test]
fn stale_second_write_rolls_back_deletion_candidates_change_and_cursor_together() {
    let now = Instant::now();
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let profile = Profile::open(first.path(), ProfileMode::Normal).unwrap();
    let peer = Profile::open(second.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut peer_db = Database::open(&peer).unwrap();
    seed(&mut db, 101, true, 3_600_000, 2);
    seed(&mut peer_db, 102, false, 300_000, 6);
    let before = read(&db);
    let peer_before = read(&peer_db);
    let pair = Pair::read(&db, &peer_db);
    let mut account = signed_in(&db, pair.ours.local, pair.ours.space, now);
    assert!(matches!(
        pair.review(&account, now, Coverage::CursorExpired),
        Err(PreviewError::FullSnapshotRequired)
    ));
    assert!(matches!(
        pair.apply(&mut account, &mut db, now, 99),
        Err(PreviewError::CommitFailed)
    ));
    assert_eq!(db.revision(), Ok(1));
    assert_eq!(read(&db), before);
    let cursor = pair.apply(&mut account, &mut db, now, 1).unwrap();
    let current = stamp(&db, 101, 2);
    assert!(cursor.resume(&account, current, SELECTED, now).unwrap() == pair.theirs);
    assert!(matches!(
        pair.apply(&mut account, &mut db, now, 1),
        Err(PreviewError::Stale)
    ));
    let (favorite, progress) = read(&db);
    assert_eq!(favorite, peer_before.0);
    assert!(!favorite.present);
    assert_eq!(
        progress,
        Position {
            observed: id(6),
            alternate: Some((id(102), 300_000, id(6))),
            ..before.1
        }
    );
    assert_eq!(read(&peer_db), peer_before);
    assert_eq!(peer_db.revision(), Ok(1));

    let backup = first.path().join("offline.sqlite3");
    assert_eq!(db.backup(&backup), Ok(2));
    assert!(account.logout().is_some());
    drop(db);
    let detached = first.path().join("detached.sqlite3");
    fs::rename(profile.root().unwrap().join("library.sqlite3"), detached).unwrap();
    drop(profile);
    let reopened = Profile::open(first.path(), ProfileMode::Normal).unwrap();
    let restored = Database::restore(&reopened, &backup).unwrap();
    assert_eq!(restored.revision(), Ok(2));
    assert_eq!(read(&restored), (favorite, progress));
    let other = Space {
        account: id(11),
        ..current.space
    };
    let mut switched = signed_in(&restored, current.local, other, now);
    assert!(matches!(
        pair.review(&switched, now, Coverage::Full),
        Err(PreviewError::WrongOwner)
    ));
    assert_eq!(switched.pending_count(now), Some(0));
    assert!(cursor.resume(&switched, current, SELECTED, now).is_err());
    assert!(switched.logout().is_some());
    let fresh = signed_in(&restored, current.local, current.space, now);
    assert!(cursor.resume(&fresh, current, SELECTED, now).is_err());
    assert_eq!(read(&restored), (favorite, progress));
}

#[test]
fn restored_pre_delete_copy_requires_a_full_pull_and_cannot_publish_its_old_favorite() {
    let now = Instant::now();
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let profile = Profile::open(first.path(), ProfileMode::Normal).unwrap();
    let peer = Profile::open(second.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    seed(&mut db, 101, true, 3_600_000, 2);
    let backup = first.path().join("earlier.sqlite3");
    assert_eq!(db.backup(&backup), Ok(1));
    assert!(matches!(
        Database::restore(&peer, &backup),
        Err(DbError::Stale)
    ));
    let mut peer_db = Database::open(&peer).unwrap();
    seed(&mut peer_db, 102, false, 300_000, 6);
    let pair = Pair::read(&db, &peer_db);
    let mut account = signed_in(&db, pair.ours.local, pair.ours.space, now);
    let prior = pair.apply(&mut account, &mut db, now, 1).unwrap();
    assert!(!read(&db).0.present);
    let lease = account
        .lease(Authority::Iris(pair.ours.space), now)
        .unwrap();
    assert!(account.device_revoked(&lease, now).is_some());
    drop(db);
    fs::rename(
        profile.root().unwrap().join("library.sqlite3"),
        first.path().join("preserved.sqlite3"),
    )
    .unwrap();
    let mut restored = Database::restore(&profile, &backup).unwrap();
    assert!(read(&restored).0.present);
    assert!(account.identity(now).is_none());
    let mut fresh = signed_in(&restored, pair.ours.local, pair.ours.space, now);
    let recovery = Pair::read(&restored, &peer_db);
    assert!(matches!(
        recovery.review(&fresh, now, Coverage::Partial),
        Err(PreviewError::FullSnapshotRequired)
    ));
    let review = recovery.review(&fresh, now, Coverage::Full).unwrap();
    assert!(matches!(
        review.confirm_pending(
            &mut fresh,
            recovery.ours,
            recovery.theirs,
            now,
            sync::Quota {
                used: 100,
                limit: 100
            },
            &[]
        ),
        Err(PreviewError::NoPendingChanges)
    ));
    recovery.apply(&mut fresh, &mut restored, now, 1).unwrap();
    let current = stamp(&restored, 101, restored.revision().unwrap());
    assert!(prior.resume(&fresh, current, SELECTED, now).is_err());
    assert!(!read(&restored).0.present);
    assert_eq!(fresh.pending_count(now), Some(0));
}
