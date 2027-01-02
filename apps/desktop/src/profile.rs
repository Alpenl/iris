//! One process-owned writer for a normal profile. Windows only hold clients.
//! Queue short reads and transactions here. Keep scans and decoding off this
//! thread, then check the window and load generation before submitting writes.
use async_channel::{Receiver, Sender, TrySendError};
use futures::channel::oneshot;
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use iris_data::{
    Profile, ProfileMode,
    backup::SelectiveRestore,
    config::{Change as Preference, Config, Preferences, Revision},
    db::{Database, DbError},
    import::{self, ImportError},
};
use std::{io, path::PathBuf, thread::JoinHandle};

#[cfg(test)]
pub(crate) mod journal;
#[cfg(test)]
mod tests;

const CAPACITY: usize = 16;
type Job = Box<dyn FnOnce(&mut Database<'_>, Option<&mut Config<'_>>) + Send>;
pub(crate) type PreferenceEdit = io::Result<(Revision, Preferences)>;
pub(crate) type PreferenceRestore = Result<(Revision, Preferences), DbError>;
pub(crate) type PreferenceImport = Result<(Revision, Preferences), ImportError>;
type Reply<T> = Result<T, SubmitError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitError {
    Disabled,
    Busy,
    Closed,
    Storage(DbError),
    Worker,
}

impl From<DbError> for SubmitError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy => Self::Busy,
            other => Self::Storage(other),
        }
    }
}

impl From<io::Error> for SubmitError {
    fn from(error: io::Error) -> Self {
        DbError::from(error).into()
    }
}

/// Dropping this value or its receive future cancels a queued operation.
/// Once started, a transaction completes even if its window has disappeared.
#[must_use = "retain the reply until the operation should run"]
pub(crate) struct Pending<T>(oneshot::Receiver<T>);

impl<T> Pending<T> {
    pub(crate) async fn recv(self) -> Reply<T> {
        self.0.await.map_err(|_| SubmitError::Closed)
    }
}

#[derive(Clone)]
pub(crate) struct ProfileClient {
    sender: Sender<Job>,
    persistent: bool,
    profile: u64,
    session: u64,
}

impl ProfileClient {
    /// Only a writable profile that survives this launcher session can
    /// retain a receipt for a separate file in a user-selected directory.
    pub(crate) fn persistent(&self) -> bool {
        self.persistent
    }

    pub(crate) fn profile_id(&self) -> u64 {
        self.profile
    }

    pub(crate) fn session_id(&self) -> u64 {
        self.session
    }

    /// Never wait for queue capacity. The caller owns any retry decision and
    /// must recheck the target before retrying an obsolete window operation.
    pub(crate) fn submit<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Database<'_>) -> T + Send + 'static,
    ) -> Reply<Pending<T>> {
        self.admit(Self::job(move |db, _| task(db)))
    }

    /// Windows hold only a revision and an owned snapshot. Edits and the
    /// last window's layout share the same Config and field history.
    pub(crate) fn edit_preferences(
        &self,
        base: Revision,
        changes: Vec<Preference>,
    ) -> Reply<Pending<PreferenceEdit>> {
        self.admit(Self::job(move |_, config| {
            let config = config.ok_or(io::ErrorKind::PermissionDenied)?;
            let revision = config.commit(base, &changes)?;
            Ok((revision, config.preferences().clone()))
        }))
    }

    pub(crate) fn restore_preferences(
        &self,
        base: Revision,
        review: SelectiveRestore,
    ) -> Reply<Pending<PreferenceRestore>> {
        self.admit(Self::job(move |db, config| {
            let config = config
                .filter(|writer| writer.revision() == base && review.report().settings)
                .ok_or(DbError::Stale)?;
            review.confirm(db, Some(config))?;
            Ok((config.revision(), config.preferences().clone()))
        }))
    }

    pub(crate) fn import_preferences(
        &self,
        base: Revision,
        mut review: import::Preview,
    ) -> Reply<Pending<PreferenceImport>> {
        self.admit(Self::job(move |_, config| {
            let config = config
                .filter(|writer| writer.revision() == base)
                .ok_or(ImportError::TargetChanged)?;
            review.confirm_active(config)?;
            Ok((config.revision(), config.preferences().clone()))
        }))
    }

    // The window has already opened. Closing it can drop the receiver, but
    // must not cancel this acknowledgement while the writer drains its jobs.
    pub(crate) fn acknowledge_startup(
        &self,
        ready: impl FnOnce(&Profile) -> io::Result<()> + Send + 'static,
    ) -> Reply<Pending<io::Result<()>>> {
        let (reply, pending) = oneshot::channel();
        let job: Job = Box::new(move |db, _| {
            let _ = reply.send(ready(db.profile()));
        });
        self.admit((job, Pending(pending)))
    }

    fn admit<T>(&self, (job, pending): (Job, Pending<T>)) -> Reply<Pending<T>> {
        self.sender.try_send(job).map_err(|error| match error {
            TrySendError::Full(_) => SubmitError::Busy,
            TrySendError::Closed(_) => SubmitError::Closed,
        })?;
        Ok(pending)
    }

    /// Only for a final checkpoint already serialized by the progress owner.
    /// Waiting for capacity yields to GPUI. A closing writer wakes waiters.
    pub(crate) async fn submit_wait<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Database<'_>) -> T + Send + 'static,
    ) -> Reply<Pending<T>> {
        let (job, pending) = Self::job(move |db, _| task(db));
        self.sender
            .send(job)
            .await
            .map_err(|_| SubmitError::Closed)?;
        Ok(pending)
    }

    fn job<T: Send + 'static>(
        task: impl FnOnce(&mut Database<'_>, Option<&mut Config<'_>>) -> T + Send + 'static,
    ) -> (Job, Pending<T>) {
        let (reply, pending) = oneshot::channel();
        let job: Job = Box::new(move |database, config| {
            if !reply.is_canceled() {
                let result = task(database, config);
                let _ = reply.send(result);
            }
        });
        (job, Pending(pending))
    }
}

// Keep stop ownership while the startup future is awaiting the initial read.
// Dropping the future must not leave a worker waiting for a client.
struct Service {
    sender: Sender<Job>,
    abort: CancelToken,
    thread: Option<JoinHandle<Reply<()>>>,
}

impl Service {
    fn cancel(&self) {
        self.abort.cancel();
        self.sender.close();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.cancel();
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

/// The launcher supplies work that must retain a borrow of this exact
/// profile until the writer exits. Only its owned snapshot crosses threads.
pub(crate) type Finish<'p> = Box<dyn FnOnce(Option<&mut Config<'p>>) -> io::Result<()> + 'p>;
type Prepare<T> = for<'p> fn(&'p Profile, Option<&Config<'p>>) -> (T, Option<Finish<'p>>);
type Ready<T> = (u64, u64, T);

pub(crate) enum Location {
    #[cfg(any(test, feature = "devtools"))]
    Temporary(PathBuf),
    Reserved {
        profile: Option<Box<Profile>>,
        initialize: bool,
    },
    Create {
        parent: PathBuf,
        portable: bool,
    },
    Reopen {
        parent: PathBuf,
        portable: bool,
        expected: Option<u64>,
        inspect: bool,
    },
}

#[cfg(test)]
impl From<PathBuf> for Location {
    fn from(parent: PathBuf) -> Self {
        Self::Temporary(parent)
    }
}

impl Location {
    fn profile(&mut self) -> io::Result<Profile> {
        match self {
            Self::Reserved { profile, .. } => profile
                .take()
                .map(|p| *p)
                .ok_or_else(|| io::ErrorKind::InvalidInput.into()),
            #[cfg(any(test, feature = "devtools"))]
            Self::Temporary(parent) => Profile::open(parent, ProfileMode::Normal),
            Self::Create { parent, portable } => {
                Profile::create(parent, ProfileMode::Normal, *portable)
            }
            Self::Reopen {
                parent, portable, ..
            } => Profile::reopen(parent, ProfileMode::Normal, *portable),
        }
    }

    fn database<'p>(&self, profile: &'p Profile) -> Result<Database<'p>, DbError> {
        match self {
            #[cfg(any(test, feature = "devtools"))]
            Self::Temporary(_) => Database::open(profile),
            Self::Create { .. }
            | Self::Reserved {
                initialize: true, ..
            } => Database::open(profile),
            Self::Reserved {
                initialize: false, ..
            } => Database::open_current(profile),
            Self::Reopen {
                expected, inspect, ..
            } => {
                if expected.is_some_and(|id| id != profile.id()) {
                    return Err(DbError::Stale);
                }
                if *inspect {
                    Database::open_read_only(profile)
                } else {
                    Database::open_current(profile)
                }
            }
        }
    }
}

pub(crate) struct ProfileWorker {
    service: Service,
    persistent: bool,
    profile: u64,
    session: u64,
}

impl ProfileWorker {
    #[cfg(test)]
    pub(crate) async fn start(parent: PathBuf, mode: ProfileMode) -> Reply<Self> {
        let (worker, ()) = Self::start_with(parent, mode, |_, _| ((), None)).await?;
        Ok(worker)
    }

    /// The parent is chosen by the launcher. No home directory or legacy
    /// settings are discovered here. Denied modes touch neither files nor rt.
    pub(crate) async fn start_with<T: Send + 'static>(
        parent: impl Into<Location>,
        mode: ProfileMode,
        prepare: Prepare<T>,
    ) -> Reply<(Self, T)> {
        if mode != ProfileMode::Normal {
            return Err(SubmitError::Disabled);
        }
        let parent = parent.into();
        let persistent = matches!(
            &parent,
            Location::Create { .. }
                | Location::Reserved {
                    profile: Some(_),
                    ..
                }
                | Location::Reopen { inspect: false, .. }
        );
        let (sender, receiver) = async_channel::bounded(CAPACITY);
        let (notify, ready) = oneshot::channel();
        let abort = CancelToken::new();
        let token = abort.clone();
        let thread = spawn_thread(ThreadRole::ProfileWriter, move || {
            let mut startup = Some(notify);
            let result = serve(parent, Inbox(receiver), token, prepare, &mut startup);
            // Failed opening drops every acquired lock before reporting an
            // error, so retrying immediately cannot collide with this owner.
            if let (Some(reply), Err(error)) = (startup, result) {
                let _ = reply.send(Err(error));
            }
            result
        })
        .map_err(|_| SubmitError::Worker)?;
        let service = Service {
            sender,
            abort,
            thread: Some(thread),
        };
        let (profile, session, state) = ready.await.map_err(|_| SubmitError::Worker)??;
        Ok((
            Self {
                service,
                persistent,
                profile,
                session,
            },
            state,
        ))
    }

    pub(crate) fn client(&self) -> ProfileClient {
        ProfileClient {
            sender: self.service.sender.clone(),
            persistent: self.persistent,
            profile: self.profile,
            session: self.session,
        }
    }

    /// Drain admitted work and release the profile. Join on the
    /// background executor or after the application loop has returned.
    pub(crate) fn shutdown(mut self) -> Reply<()> {
        self.service.sender.close();
        self.service
            .thread
            .take()
            .ok_or(SubmitError::Closed)?
            .join()
            .map_err(|_| SubmitError::Worker)?
    }
}

// A failed job can unwind the worker while windows still hold senders. Drop
// all outstanding reply channels now so none of their receivers hangs.
struct Inbox(Receiver<Job>);

impl Drop for Inbox {
    fn drop(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

fn serve<T>(
    mut parent: Location,
    inbox: Inbox,
    abort: CancelToken,
    prepare: Prepare<T>,
    startup: &mut Option<oneshot::Sender<Reply<Ready<T>>>>,
) -> Reply<()> {
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let profile = parent.profile()?;
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let mut db = parent.database(&profile)?;
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let mut config = Config::open(&profile).ok();
    let (state, finish) = prepare(&profile, config.as_ref());
    // An inspector receives the snapshot only. Its clients have no edit
    // handle, and even the shutdown callback cannot publish device state.
    let finish = if matches!(parent, Location::Reopen { inspect: true, .. }) {
        config = None;
        None
    } else {
        finish
    };
    let ready = (db.profile_id(), db.session_id(), state);
    startup
        .take()
        .ok_or(SubmitError::Closed)?
        .send(Ok(ready))
        .map_err(|_| SubmitError::Closed)?;
    while let Ok(job) = inbox.0.recv_blocking() {
        if abort.is_cancelled() {
            return Ok(());
        }
        job(&mut db, config.as_mut());
    }
    if !abort.is_cancelled()
        && let Some(finish) = finish
    {
        finish(config.as_mut())?;
    }
    Ok(())
}
