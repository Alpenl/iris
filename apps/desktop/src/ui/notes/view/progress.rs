//! Which revision of a note's text has reached the profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Job {
    Keep,
    Save,
}

#[derive(Debug)]
pub(super) struct Progress {
    now: u64,
    kept: Option<u64>,
    saved: Option<u64>,
    untouched: bool,
    wanted: Option<Job>,
    running: Option<(Job, u64)>,
    failed: Option<(Job, u64)>,
}

impl Progress {
    pub fn opened(revision: u64, kept: bool, saved: bool) -> Self {
        Self {
            now: revision,
            kept: kept.then_some(revision),
            saved: saved.then_some(revision),
            untouched: !kept,
            wanted: None,
            running: None,
            failed: None,
        }
    }

    pub fn written(&mut self) {
        self.untouched = false;
    }

    /// Returns `true` when `revision` is a new edit.
    pub fn edited(&mut self, revision: u64) -> bool {
        if self.now != revision {
            self.now = revision;
            self.untouched = false;
            true
        } else {
            false
        }
    }

    pub fn dirty(&self) -> bool {
        !self.untouched && self.saved != Some(self.now)
    }

    pub fn exposed(&self) -> bool {
        self.dirty() && self.kept != Some(self.now)
    }

    pub fn unrecorded(&self) -> bool {
        self.kept.is_none() && self.saved.is_none() && self.running.is_none()
    }

    pub fn idle(&self) -> bool {
        self.running.is_none()
    }

    pub fn settled(&self) -> bool {
        self.running.is_none() && self.wanted.is_none()
    }

    pub fn failed(&self) -> bool {
        self.failed.is_some()
    }

    pub fn clear_failure(&mut self) {
        self.failed = None;
    }

    /// A failed `Job::Save` (for example on a damaged original) never blocks
    /// checkpointing the latest text to `NoteDrafts`, nor does an earlier
    /// `Job::Keep` failure block a newer edit revision.
    pub fn needs_keep(&self) -> bool {
        self.settled() && self.exposed() && self.failed != Some((Job::Keep, self.now))
    }

    pub fn want(&mut self, job: Job) {
        if self.wanted != Some(Job::Save) {
            self.wanted = Some(job);
        }
    }

    pub fn next(&mut self) -> Option<Job> {
        if self.running.is_some() {
            return None;
        }
        let job = self.wanted.take()?;
        let needed = match job {
            Job::Keep => self.exposed(),
            Job::Save => self.dirty(),
        };
        needed.then(|| {
            self.start(job);
            job
        })
    }

    pub fn start(&mut self, job: Job) {
        self.running = Some((job, self.now));
    }

    pub fn done(&mut self, ok: bool) {
        self.finish(ok, false);
    }

    /// A failed `Job::Save` that committed a durable draft checkpoint before
    /// failing updates `kept` while keeping `failed` set and `saved` unchanged.
    pub fn done_with_checkpoint(&mut self) {
        self.finish(false, true);
    }

    fn finish(&mut self, ok: bool, kept_on_err: bool) {
        let Some((job, revision)) = self.running.take() else {
            return;
        };
        self.failed = (!ok).then_some((job, revision));
        if ok || kept_on_err {
            self.kept = Some(revision);
        }
        if ok && job == Job::Save {
            self.saved = Some(revision);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Job::*, Progress};

    #[test]
    fn a_late_reply_does_not_cover_newer_text() {
        let mut p = Progress::opened(1, true, true);
        p.edited(2);
        p.want(Save);
        assert_eq!(p.next(), Some(Save));
        p.edited(3);
        p.done(true);
        assert!(p.dirty() && p.exposed());
        p.want(Save);
        assert_eq!(p.next(), Some(Save));
        p.done(true);
        assert!(!p.dirty());
    }

    #[test]
    fn jobs_wait_for_each_other_and_a_save_outranks_a_checkpoint() {
        let mut p = Progress::opened(1, false, false);
        p.edited(2);
        p.want(Keep);
        assert_eq!(p.next(), Some(Keep));
        p.edited(3);
        p.want(Save);
        p.want(Keep);
        assert_eq!(p.next(), None);
        p.done(true);
        assert_eq!(p.next(), Some(Save));
        p.done(true);
        assert_eq!(p.next(), None);
    }

    #[test]
    fn a_failed_save_keeps_the_note_unsaved_until_asked_again() {
        let mut p = Progress::opened(1, true, true);
        p.edited(2);
        p.want(Save);
        p.next();
        p.done(false);
        assert!(p.failed() && p.exposed() && p.next().is_none());
        // Save failure does not block flushing a draft checkpoint.
        assert!(p.needs_keep());
        p.want(Keep);
        assert_eq!(p.next(), Some(Keep));
        p.done(true);
        assert!(!p.failed() && p.dirty() && !p.exposed() && !p.needs_keep());
    }

    #[test]
    fn a_failed_keep_stops_looping_on_the_same_revision_but_retries_on_edit_or_next_flush() {
        let mut p = Progress::opened(1, true, true);
        p.edited(2);
        p.want(Keep);
        assert_eq!(p.next(), Some(Keep));
        p.done(false);
        assert!(p.failed() && p.exposed());
        // Normal control: same-revision Keep failure does not spin during the same flush.
        assert!(!p.needs_keep());

        // A newer edit made after (or during) the failed Keep may still be checkpointed.
        assert!(p.edited(3));
        assert!(!p.edited(3));
        assert!(p.needs_keep());
        p.want(Keep);
        assert_eq!(p.next(), Some(Keep));
        p.done(false);
        assert!(!p.needs_keep());

        // A later flush explicitly clears the block and tries again.
        p.clear_failure();
        assert!(p.needs_keep());
    }

    #[test]
    fn only_a_note_nobody_typed_in_leaves_no_record() {
        let mut p = Progress::opened(1, false, false);
        assert!(!p.dirty() && p.unrecorded());
        p.edited(2);
        assert!(p.dirty() && p.unrecorded());
        p.want(Keep);
        p.next();
        assert!(!p.unrecorded());
        p.done(true);
        assert!(p.dirty() && !p.exposed() && !p.unrecorded());

        let mut quoted = Progress::opened(1, false, false);
        quoted.written();
        assert!(quoted.exposed());
        let rec = Progress::opened(1, true, false);
        assert!(rec.dirty() && !rec.exposed() && !rec.unrecorded());
    }
}
