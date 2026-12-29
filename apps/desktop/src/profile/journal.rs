//! SQLite adapter for the existing profile writer. A caller retains an
//! active grant while the request is queued. No model work runs here.
use iris_data::db::{Change, Collection, Database, DbError};
use iris_plugin_host::jobs::{Error, Journal};

#[derive(Clone, Copy)]
pub(crate) enum Domain {
    Transcription,
    #[cfg(all(test, feature = "devtools"))]
    Model,
}

pub(crate) struct SqliteJournal<'db, 'profile, C> {
    db: &'db mut Database<'profile>,
    scope: (u64, u64),
    domain: Domain,
    active: C,
}

fn failure(error: DbError) -> Error {
    match error {
        DbError::Stale | DbError::Conflict => Error::Changed,
        DbError::ReadOnly => Error::Denied,
        DbError::Limit => Error::Budget,
        DbError::Busy => Error::Pending,
        _ => Error::Journal,
    }
}

impl<'db, 'profile, C: Fn() -> bool> SqliteJournal<'db, 'profile, C> {
    pub(crate) fn new(
        db: &'db mut Database<'profile>,
        scope: (u64, u64),
        domain: Domain,
        active: C,
    ) -> Self {
        Self {
            db,
            scope,
            domain,
            active,
        }
    }

    fn key(&self, profile: u64, id: u64) -> Result<String, Error> {
        if profile == 0
            || id == 0
            || self.scope.1 == 0
            || self.scope != (self.db.profile_id(), self.db.session_id())
            || profile != self.scope.0
            || !(self.active)()
        {
            return Err(Error::Denied);
        }
        let prefix = match self.domain {
            Domain::Transcription => "transcription",
            #[cfg(all(test, feature = "devtools"))]
            Domain::Model => "model-job",
        };
        Ok(format!("{prefix}/{id:016x}"))
    }
}

impl<C: Fn() -> bool> Journal for SqliteJournal<'_, '_, C> {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        let key = self.key(profile, id)?;
        let row = self.db.get(Collection::Queue, &key).map_err(failure)?;
        if !(self.active)() {
            return Err(Error::Denied);
        }
        Ok(row.map(|record| (record.revision, record.value)))
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        let key = self.key(profile, id)?;
        let active = &self.active;
        let revision = self
            .db
            .commit_checked(
                self.scope.1,
                &[Change {
                    collection: Collection::Queue,
                    key: &key,
                    expected,
                    value,
                }],
                || active().then_some(()).ok_or(DbError::ReadOnly),
            )
            .map_err(failure)?;
        // Revocation after SQLite committed cannot be reported as "not saved".
        if !(self.active)() {
            return Err(Error::Unknown);
        }
        Ok(revision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileWorker;
    use futures::executor::block_on;
    use iris_data::ProfileMode;
    use std::cell::Cell;

    #[test]
    fn stale_profiles_sessions_and_conflicting_writers_cannot_change_another_receipt() {
        let home = tempfile::tempdir().unwrap();
        let writer = block_on(ProfileWorker::start(
            home.path().to_owned(),
            ProfileMode::Normal,
        ))
        .unwrap();
        let client = writer.client();
        let (profile, session) = (client.profile_id(), client.session_id());
        let pending = client
            .submit(move |db| {
                let domain = Domain::Transcription;
                for scope in [
                    (profile, session.wrapping_add(1)),
                    (profile.wrapping_add(1), session),
                ] {
                    let mut stale = SqliteJournal::new(db, scope, domain, || true);
                    assert_eq!(stale.load(profile, 2), Err(Error::Denied));
                    assert_eq!(stale.commit(profile, 2, None, b"x"), Err(Error::Denied));
                }
                let before = db.revision().unwrap();
                let active = Cell::new(true);
                let mut revoked =
                    SqliteJournal::new(db, (profile, session), domain, || active.replace(false));
                assert_eq!(
                    revoked.commit(profile, 2, None, b"revoked"),
                    Err(Error::Denied)
                );
                assert_eq!(db.revision().unwrap(), before);
                assert_eq!(
                    db.get(Collection::Queue, "transcription/0000000000000002"),
                    Ok(None)
                );
                let checks = Cell::new(0);
                let mut lost = SqliteJournal::new(db, (profile, session), domain, || {
                    checks.set(checks.get() + 1);
                    checks.get() <= 2
                });
                assert_eq!(lost.commit(profile, 2, None, b"first"), Err(Error::Unknown));
                assert_eq!(lost.load(profile, 2), Err(Error::Denied));
                let mut current = SqliteJournal::new(db, (profile, session), domain, || true);
                assert_eq!(
                    current.commit(profile, 2, None, b"second"),
                    Err(Error::Changed)
                );
                let (revision, bytes) = current.load(profile, 2).unwrap().unwrap();
                assert_eq!(bytes, b"first");
                assert!(
                    current
                        .commit(profile, 2, Some(revision), b"second")
                        .unwrap()
                        > revision
                );
                #[cfg(feature = "devtools")]
                assert_eq!(
                    SqliteJournal::new(db, (profile, session), Domain::Model, || true)
                        .load(profile, 2),
                    Ok(None)
                );
            })
            .unwrap();
        block_on(pending.recv()).unwrap();
        writer.shutdown().unwrap();
    }
}
