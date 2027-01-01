//! Desktop progress coordination. Keep one shared Resume per media revision,
//! and submit only owned database work to the ordinary profile's writer.
mod choices;
pub(crate) use choices::{Choice, Resolution};
pub(crate) mod folders;
pub(crate) mod markers;

use crate::profile::{ProfileClient, SubmitError};
use futures::{future::LocalBoxFuture, lock::Mutex};
use iris_app::{
    Command, LoadId, OpenRequest, Phase, Player,
    resume::{
        Activity, Control, FolderSkip, HistoryCutoff, Intent, IntentHistory, MediaKey, Owner,
        Recording, Resume, Save, Target,
    },
};
use iris_data::{
    ProfileMode,
    db::{Change, Collection, Database, DbError, OpenFile, RecentFile, Record},
    library::LibraryRevision,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type Checkpoint = LocalBoxFuture<'static, Result<bool, DbError>>;
pub type Opening = LocalBoxFuture<'static, Result<Tracking, DbError>>;

fn profile_error(error: SubmitError) -> DbError {
    match error {
        SubmitError::Busy => DbError::Busy,
        SubmitError::Storage(error) => error,
        SubmitError::Closed | SubmitError::Disabled => DbError::Stale,
        SubmitError::Worker => DbError::Storage,
    }
}

/// Share on the desktop event loop, once per normal profile. Windows retain
/// their load-specific receipt handles, never a second copy of the progress.
pub struct History {
    client: ProfileClient,
    active: Arc<AtomicBool>,
    rows: BTreeMap<MediaKey, Slot>,
    intents: IntentHistory,
    pub(crate) clears: Clears,
}

/// Kept by the ordinary profile only. An empty deletion must also invalidate
/// any first save still queued by a window that has already closed.
#[derive(Clone, Default)]
pub(crate) struct Clears {
    pub(crate) progress: HistoryCutoff,
    recent: HistoryCutoff,
}

impl Clears {
    pub(crate) fn clear_progress(&self, db: &mut Database<'_>) -> Result<usize, DbError> {
        let deleted = db.clear_progress(db.session_id())?;
        self.progress.clear();
        Ok(deleted)
    }

    pub(crate) fn clear_recent(&self, db: &mut Database<'_>) -> Result<usize, DbError> {
        let deleted = db.clear_recent(db.session_id())?;
        self.recent.clear();
        Ok(deleted)
    }
}

struct Recent {
    path: String,
    version: [u8; 32],
    recording: Recording,
    saved: AtomicBool,
}

/// A closed standalone row keeps only the one-shot index publication
/// until its intent order can follow the move. No path or clock is retained.
struct Slot {
    row: Weak<Row>,
    file: OpenFile,
}

struct Row {
    client: ProfileClient,
    active: Arc<AtomicBool>,
    progress: Recording,
    file: OpenFile,
    recent: HistoryCutoff,
    resume: RefCell<Resume>,
    // A later close/save waits for the previous acknowledgement, not just
    // for SQLite to release its write lock.
    serial: Mutex<()>,
}

impl Drop for History {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

impl History {
    pub fn new(client: ProfileClient) -> Self {
        Self {
            client,
            active: Arc::new(AtomicBool::new(true)),
            rows: BTreeMap::new(),
            intents: IntentHistory::default(),
            clears: Clears::default(),
        }
    }

    /// Resolve against the current grant at each desktop callback.
    pub fn target(&self, mode: ProfileMode, media: MediaKey, load: LoadId) -> Option<Target> {
        if mode != ProfileMode::Normal
            || media.profile.0 != self.client.profile_id()
            || media.content.0 == 0
        {
            return None;
        }
        Some(Target {
            mode,
            session: self.client.session_id(),
            media,
            load,
        })
    }

    /// An explicit request keeps its original order through authorization and
    /// lookup. Automatic advancement does not take ownership.
    pub fn begin(
        &mut self,
        player: &Player,
        target: Target,
        request: &OpenRequest,
        standalone: Option<LibraryRevision>,
        explicit_user: bool,
        lookup: impl FnOnce(&Path) -> Option<FolderSkip>,
    ) -> Option<Opening> {
        if self.target(target.mode, target.media, request.id()) != Some(target)
            || !player.is_current(target.load)
            || player.phase() != Phase::Opening
        {
            return None;
        }
        let progress = self.clears.progress.recording(request)?;
        let mut existing = None;
        self.rows.retain(|media, slot| {
            let indexed = slot.file.indexed();
            if let Some(row) = slot.row.upgrade().filter(|row| row.progress.current()) {
                if *media == target.media || indexed == Some(target.media) {
                    existing = Some(row);
                }
                return true;
            }
            if let Some(indexed) = indexed {
                self.intents.bind_indexed(*media, indexed);
            }
            media.is_loose() && indexed.is_none() && !slot.file.blocked()
        });
        let row = match existing {
            Some(row) => {
                if let Some(media) = row.file.indexed()
                    && !row.resume.borrow_mut().bind_indexed(media)
                {
                    return None;
                }
                row
            }
            None => {
                let file = self
                    .rows
                    .get(&target.media)
                    .map(|slot| slot.file.clone())
                    .unwrap_or_default();
                let row = Rc::new(Row {
                    client: self.client.clone(),
                    active: self.active.clone(),
                    progress,
                    file: file.clone(),
                    recent: self.clears.recent.clone(),
                    resume: RefCell::new(Resume::pending(player, target, self.intents.clone())?),
                    serial: Mutex::new(()),
                });
                self.rows.insert(
                    target.media,
                    Slot {
                        row: Rc::downgrade(&row),
                        file,
                    },
                );
                row
            }
        };
        let opening = if explicit_user {
            Some(
                row.resume
                    .borrow()
                    .opening(player, target, request, lookup)?,
            )
        } else {
            None
        };
        Some(Box::pin(async move {
            row.load(target, standalone).await?;
            Ok(Tracking {
                target,
                row,
                opening,
                owner: None,
                recent: None,
                folder_rule: None,
                pending: vec![],
                confirmed: None,
                settled: false,
                interrupted: false,
                last_checkpoint: None,
            })
        }))
    }
}

fn valid(db: &Database<'_>, target: Target, active: Option<&AtomicBool>) -> bool {
    active.is_none_or(|flag| flag.load(Ordering::Acquire))
        && db.session_id() == target.session
        && db.profile_id() == target.media.profile.0
        && target.mode == ProfileMode::Normal
}

impl Row {
    async fn load(
        &self,
        target: Target,
        standalone: Option<LibraryRevision>,
    ) -> Result<(), DbError> {
        let _writer = self.serial.lock().await;
        if !self.active.load(Ordering::Acquire) || !self.progress.current() {
            return Err(DbError::Stale);
        }
        let key = self.resume.borrow().pending_key().map(str::to_owned);
        let Some(key) = key else {
            return Ok(());
        };
        let active = self.active.clone();
        let file = self.file.clone();
        let pending = self
            .client
            .submit(move |db| {
                if !valid(db, target, Some(&active)) {
                    return Err(DbError::Stale);
                }
                if target.media.is_loose() {
                    standalone
                        .ok_or(DbError::Stale)?
                        .track_file(db, target.media, &file)?;
                }
                db.get(Collection::Progress, &key)
            })
            .map_err(profile_error)?;
        let record = pending.recv().await.map_err(profile_error)??;
        if !self.active.load(Ordering::Acquire) || !self.progress.current() {
            return Err(DbError::Stale);
        }
        let value = record.map(|r| (r.revision, r.value));
        if !self.resume.borrow_mut().restore(value) {
            return Err(DbError::Corrupt);
        }
        Ok(())
    }

    fn checkpoint(
        self: &Rc<Self>,
        target: Target,
        mut save: Save,
        recent: Option<Arc<Recent>>,
        closing: bool,
    ) -> Checkpoint {
        let row = self.clone();
        Box::pin(async move {
            let _writer = row.serial.lock().await;
            for _ in 0..2 {
                if !row.active.load(Ordering::Acquire) {
                    return Err(DbError::Stale);
                }
                if !row.progress.current() || !row.resume.borrow().refresh_save(&mut save) {
                    return Ok(false);
                }
                let active = row.active.clone();
                let progress = row.progress.clone();
                let file = row.file.clone();
                let entry = recent.clone();
                let write = move |db: &mut Database<'_>| {
                    let result = commit(
                        db,
                        target,
                        &active,
                        &progress,
                        &save,
                        &file,
                        entry.as_deref(),
                    );
                    (save, result)
                };
                let pending = if closing {
                    row.client.submit_wait(write).await
                } else {
                    row.client.submit(write)
                }
                .map_err(profile_error)?;
                let (sent, result) = pending.recv().await.map_err(profile_error)?;
                save = sent;
                match result? {
                    Outcome::Skipped => return Ok(false),
                    Outcome::Written(revision) => {
                        return row
                            .resume
                            .borrow_mut()
                            .committed(&save, revision)
                            .then_some(true)
                            .ok_or(DbError::Stale);
                    }
                    Outcome::Conflict(_) if !save.current() => return Ok(false),
                    Outcome::Conflict(record) => {
                        if !row.resume.borrow_mut().merge_conflict(
                            &save,
                            record.revision,
                            &record.value,
                        ) {
                            return Err(DbError::Conflict);
                        }
                    }
                }
            }
            Err(DbError::Conflict)
        })
    }
}

enum Outcome {
    Skipped,
    Written(u64),
    Conflict(Record),
}

fn commit(
    db: &mut Database<'_>,
    target: Target,
    active: &AtomicBool,
    progress: &Recording,
    save: &Save,
    file: &OpenFile,
    recent: Option<&Recent>,
) -> Result<Outcome, DbError> {
    if !valid(db, target, Some(active)) {
        return Err(DbError::Stale);
    }
    let allowed = || progress.current() && save.current() && !file.blocked();
    if !allowed() {
        return Ok(Outcome::Skipped);
    }
    let recent = recent.filter(|r| r.recording.current() && !r.saved.load(Ordering::Acquire));
    let mut conflict = None;
    let result = save.write(|session, key, expected, value| {
        let indexed = file.indexed().map(iris_app::resume::progress_key);
        let key = indexed.as_deref().unwrap_or(key);
        let change = Change {
            collection: Collection::Progress,
            key,
            expected: file.expected(expected),
            value,
        };
        let file = recent.map(|r| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |t| t.as_millis() as u64);
            RecentFile {
                path: &r.path,
                version: r.version,
                time: now,
            }
        });
        // The same writer serializes clears and saves. A different window
        // can still take ownership while SQLite is reordering recent files.
        let result = db.commit_progress(session, change, file, || {
            (active.load(Ordering::Acquire) && allowed())
                .then_some(())
                .ok_or(DbError::Stale)
        });
        if result.is_ok()
            && let Some(file) = recent
        {
            file.saved.store(true, Ordering::Release);
        }
        if result == Err(DbError::Conflict) {
            conflict = db.get(Collection::Progress, key)?;
        }
        result
    });
    if result == Err(DbError::Stale) && !allowed() {
        return Ok(Outcome::Skipped);
    }
    if let Some(current) = conflict {
        return Ok(Outcome::Conflict(current));
    }
    Ok(result?.map_or(Outcome::Skipped, Outcome::Written))
}

struct Request {
    control: Control,
    intent: Intent,
    resolution: Option<Resolution>,
}

enum Flight {
    User(Request),
    Automatic(Owner),
    Interrupt,
}

/// Owned by the window until the load is replaced. No player snapshot or
/// position is cached here. A command receipt alone never changes the clock.
pub struct Tracking {
    target: Target,
    row: Rc<Row>,
    opening: Option<Intent>,
    owner: Option<Owner>,
    recent: Option<Arc<Recent>>,
    folder_rule: Option<FolderSkip>,
    pending: Vec<(Command, Flight, Option<bool>)>,
    confirmed: Option<Request>,
    settled: bool,
    interrupted: bool,
    last_checkpoint: Option<Instant>,
}

impl Tracking {
    /// Only verified local playback may publish a path. Remote cache files
    /// and muted previews never enter the recent list.
    pub(crate) fn remember_local(
        &mut self,
        request: &OpenRequest,
        stamp: iris_base::fs_util::FileStamp,
    ) {
        if request.id() == self.target.load
            && request.path().is_absolute()
            && let Some(path) = request.path().to_str()
            && let Some(recording) = self.row.recent.recording(request)
        {
            self.recent = Some(Arc::new(Recent {
                path: path.to_owned(),
                version: stamp.revision_key(),
                recording,
                saved: AtomicBool::new(false),
            }));
        }
    }

    pub(crate) fn protect_opening(
        &self,
        player: &Player,
        target: Target,
        clock: &mut iris_app::resume::FolderClock,
    ) {
        if self.recording(player, target) {
            clock.protect_opening(player, target, &self.row.resume.borrow());
        }
    }

    pub(crate) fn update_folder(&mut self, rule: FolderSkip) {
        self.folder_rule = Some(rule);
    }

    /// Time markers belong to the active media, even after clearing history.
    pub fn current(&self, player: &Player, target: Target) -> bool {
        self.target == target
            && player.is_current(target.load)
            && self.row.active.load(Ordering::Acquire)
    }

    pub(crate) fn recording(&self, player: &Player, target: Target) -> bool {
        self.current(player, target) && self.row.progress.current() && !self.row.file.blocked()
    }

    pub(crate) fn progress(
        &self,
        player: &Player,
        target: Target,
    ) -> Option<iris_app::resume::Progress> {
        if !self.recording(player, target) {
            return None;
        }
        self.row.resume.borrow().preferred()
    }

    /// Mark a discontinuity even if no clock update arrives during a drag.
    pub fn interrupt(&mut self) {
        self.interrupted = true;
    }

    /// Pass only accepted transport commands. Use None for a passive pause,
    /// audio switch, automatic replay or another non-user interruption.
    pub fn submitted(
        &mut self,
        player: &Player,
        target: Target,
        command: Command,
        user: Option<Control>,
    ) {
        if !self.current(player, target)
            || command.id() != target.load
            || self.pending.iter().any(|(cmd, ..)| *cmd == command)
        {
            return;
        }
        let flight = user
            .filter(|_| self.row.progress.current())
            .and_then(|control| {
                self.row
                    .resume
                    .borrow_mut()
                    .control(player, target, control)
                    .map(|intent| {
                        Flight::User(Request {
                            control,
                            intent,
                            resolution: None,
                        })
                    })
            })
            .unwrap_or(Flight::Interrupt);
        self.pending.push((command, flight, None));
        self.interrupt();
    }

    /// Consume the exact command from the backend receipt. State may have
    /// already advanced or the pause observation may be in the next delivery.
    pub fn receipt(&mut self, player: &Player, target: Target, command: Command, applied: bool) {
        if !self.current(player, target) || command.id() != target.load {
            return;
        }
        let Some((_, _, outcome)) = self.pending.iter_mut().find(|(cmd, ..)| *cmd == command)
        else {
            return;
        };
        outcome.get_or_insert(applied);
        // Apply receipts in submission order. Several can share one clock tick.
        while let Some(applied) = self.pending.first().and_then(|(_, _, done)| *done) {
            let (_, flight, _) = self.pending.remove(0);
            match flight {
                Flight::User(request) if applied => {
                    self.opening = None;
                    self.confirmed = Some(request);
                }
                Flight::Automatic(owner) if applied && self.owner == Some(owner) => {
                    self.settled = true
                }
                Flight::Automatic(owner) => {
                    self.row.resume.borrow_mut().rejected(player, target, owner)
                }
                _ => {}
            }
        }
        self.interrupt();
    }

    /// After Player::observe accepts this delivery, pass all receipts first.
    /// Only the normal transport path submits any automatic seek.
    pub fn observe(
        &mut self,
        player: &mut Player,
        target: Target,
        activity: Activity,
        now: Instant,
        send: impl FnOnce(Command) -> bool,
    ) -> Option<Checkpoint> {
        if !self.recording(player, target) {
            return None;
        }
        let state = player.state();
        let blocked = !self.pending.is_empty()
            || activity == Activity::Interrupted
            || state.still_image
            || state.duration.is_none();
        if (std::mem::take(&mut self.interrupted) || blocked)
            && let Some(owner) = self.owner
        {
            self.row
                .resume
                .borrow_mut()
                .observe(player, target, owner, Activity::Interrupted, now);
        }
        if blocked {
            return None;
        }
        let user = self.confirmed.is_some();
        if self
            .confirmed
            .as_ref()
            .is_some_and(|request| match request.control {
                Control::Pause => !state.paused,
                Control::Play => state.paused || state.ended,
                Control::Seek => false,
            })
        {
            return None;
        }
        if let Some(request) = self.confirmed.take() {
            self.owner = match request.resolution {
                Some(review) => self.resolve_landing(player, target, request.intent, review),
                None => self
                    .row
                    .resume
                    .borrow_mut()
                    .confirm(player, target, request.intent),
            };
            self.settled = false;
        } else if let Some(intent) = self.opening.take() {
            self.owner = self.row.resume.borrow_mut().confirm(player, target, intent);
            self.settled = false;
        }
        let owner = self.owner?;
        if let Some(rule) = self.folder_rule {
            self.row
                .resume
                .borrow_mut()
                .update_folder(player, target, owner, rule);
        }
        let activity = if std::mem::take(&mut self.settled) {
            Activity::Settled
        } else {
            activity
        };
        let action = self
            .row
            .resume
            .borrow_mut()
            .observe(player, target, owner, activity, now);
        if let Some(action) = action {
            let accepted = player.submit(action, |command| {
                if !send(command) {
                    return false;
                }
                self.pending.push((command, Flight::Automatic(owner), None));
                true
            });
            if !accepted {
                self.row.resume.borrow_mut().rejected(player, target, owner);
            }
        }
        let last = self.last_checkpoint.get_or_insert(now);
        if user
            || state.paused
            || state.ended
            || now.saturating_duration_since(*last) >= Duration::from_secs(5)
        {
            *last = now;
            // EOF may immediately replace the load, with no later close on
            // which to retry a congested writer.
            return self.checkpoint(player, target, state.ended);
        }
        None
    }

    pub(crate) fn checkpoint(
        &self,
        player: &Player,
        target: Target,
        closing: bool,
    ) -> Option<Checkpoint> {
        if !self.recording(player, target) {
            return None;
        }
        let save = self
            .row
            .resume
            .borrow()
            .prepare_save(player, target, self.owner?)?;
        Some(
            self.row
                .checkpoint(target, save, self.recent.clone(), closing),
        )
    }

    /// Capture before Player::close, failed or opening another load. Keep the
    /// returned task alive through its acknowledgement at window shutdown.
    pub fn finish(self, player: &Player, target: Target) -> Option<Checkpoint> {
        self.checkpoint(player, target, true)
    }
}

#[cfg(test)]
#[path = "progress/tests.rs"]
mod tests;
