//! One process-owned writer for a normal profile. Windows only hold clients.
//! Queue short reads and transactions here. Keep scans and decoding off this
//! thread, then check the window and load generation before submitting writes.
use async_channel::{Receiver, Sender, TrySendError};
use futures::channel::oneshot;
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use iris_data::{
    Profile, ProfileMode,
    db::{Database, DbError},
};
use std::{io, path::PathBuf, thread::JoinHandle};

#[cfg(test)]
mod tests;

const CAPACITY: usize = 16;
type Job = Box<dyn FnOnce(&mut Database<'_>) + Send>;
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
    profile: u64,
    session: u64,
}

impl ProfileClient {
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
        let (job, pending) = Self::job(task);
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
        let (job, pending) = Self::job(task);
        self.sender
            .send(job)
            .await
            .map_err(|_| SubmitError::Closed)?;
        Ok(pending)
    }

    fn job<T: Send + 'static>(
        task: impl FnOnce(&mut Database<'_>) -> T + Send + 'static,
    ) -> (Job, Pending<T>) {
        let (reply, pending) = oneshot::channel();
        let job: Job = Box::new(move |database| {
            if !reply.is_canceled() {
                let result = task(database);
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
        if self.thread.is_some() {
            self.cancel();
        }
    }
}

/// The launcher supplies work that must retain a borrow of this exact
/// profile until the writer exits. Only its owned snapshot crosses threads.
pub(crate) type Finish<'p> = Box<dyn FnOnce() -> io::Result<()> + 'p>;
type Prepare<T> = for<'p> fn(&'p Profile) -> (T, Option<Finish<'p>>);
type Ready<T> = (u64, u64, T);

pub(crate) struct ProfileWorker {
    service: Service,
    profile: u64,
    session: u64,
}

impl ProfileWorker {
    #[cfg(test)]
    pub(crate) async fn start(parent: PathBuf, mode: ProfileMode) -> Reply<Self> {
        let (worker, ()) = Self::start_with(parent, mode, |_| ((), None)).await?;
        Ok(worker)
    }

    /// The parent is chosen by the launcher. No home directory or legacy
    /// settings are discovered here. Denied modes touch neither files nor rt.
    pub(crate) async fn start_with<T: Send + 'static>(
        parent: PathBuf,
        mode: ProfileMode,
        prepare: Prepare<T>,
    ) -> Reply<(Self, T)> {
        if mode != ProfileMode::Normal {
            return Err(SubmitError::Disabled);
        }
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
                profile,
                session,
            },
            state,
        ))
    }

    pub(crate) fn client(&self) -> ProfileClient {
        ProfileClient {
            sender: self.service.sender.clone(),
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
    parent: PathBuf,
    inbox: Inbox,
    abort: CancelToken,
    prepare: Prepare<T>,
    startup: &mut Option<oneshot::Sender<Reply<Ready<T>>>>,
) -> Reply<()> {
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let profile = Profile::open(&parent, ProfileMode::Normal)?;
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let mut db = Database::open(&profile)?;
    if abort.is_cancelled() {
        return Err(SubmitError::Closed);
    }
    let (state, finish) = prepare(&profile);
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
        job(&mut db);
    }
    if !abort.is_cancelled()
        && let Some(finish) = finish
    {
        finish()?;
    }
    Ok(())
}
