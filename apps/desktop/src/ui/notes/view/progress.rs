//! Which revision of a note's text has reached the profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Job {
    /// A checkpoint that survives a crash.
    Keep,
    Save,
}

#[derive(Debug)]
pub(super) struct Progress {
    /// Revision of the text in the editor.
    now: u64,
    kept: Option<u64>,
    saved: Option<u64>,
    /// New and never typed in. It leaves no record.
    untouched: bool,
    wanted: Option<Job>,
    running: Option<(Job, u64)>,
    pub failed: bool,
}

impl Progress {
    /// `kept`: the text came out of the profile, saved or as a draft.
    pub fn opened(revision: u64, kept: bool, saved: bool) -> Self {
        Self {
            now: revision,
            kept: kept.then_some(revision),
            saved: saved.then_some(revision),
            untouched: !kept,
            wanted: None,
            running: None,
            failed: false,
        }
    }

    /// The note starts out with text, which has to be stored too.
    pub fn written(&mut self) {
        self.untouched = false;
    }

    pub fn edited(&mut self, revision: u64) {
        if self.now != revision {
            self.now = revision;
            self.untouched = false;
        }
    }

    /// There is text the saved note does not have.
    pub fn dirty(&self) -> bool {
        !self.untouched && self.saved != Some(self.now)
    }

    /// There is text a crash would lose.
    pub fn exposed(&self) -> bool {
        self.dirty() && self.kept != Some(self.now)
    }

    /// Nothing of this note was ever written to the profile.
    pub fn unrecorded(&self) -> bool {
        self.kept.is_none() && self.saved.is_none() && self.running.is_none()
    }

    pub fn idle(&self) -> bool {
        self.running.is_none()
    }

    /// Nothing is under way and nothing is waiting its turn.
    pub fn settled(&self) -> bool {
        self.running.is_none() && self.wanted.is_none()
    }

    pub fn want(&mut self, job: Job) {
        if self.wanted != Some(Job::Save) {
            self.wanted = Some(job);
        }
    }

    /// One job at a time, so an older checkpoint never lands on a newer save.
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

    /// Storing a picture also stores the text around it.
    pub fn start(&mut self, job: Job) {
        self.running = Some((job, self.now));
    }

    /// The reply counts for the revision that was sent, not for what was
    /// typed since.
    pub fn done(&mut self, ok: bool) {
        let Some((job, revision)) = self.running.take() else {
            return;
        };
        self.failed = !ok;
        if ok {
            self.kept = Some(revision);
            if job == Job::Save {
                self.saved = Some(revision);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Job, Progress};

    #[test]
    fn a_late_reply_does_not_cover_newer_text() {
        let mut p = Progress::opened(1, true, true);
        p.edited(2);
        p.want(Job::Save);
        assert_eq!(p.next(), Some(Job::Save));
        p.edited(3);
        p.done(true);
        assert!(p.dirty() && p.exposed());
        p.want(Job::Save);
        assert_eq!(p.next(), Some(Job::Save));
        p.done(true);
        assert!(!p.dirty());
    }

    #[test]
    fn jobs_wait_for_each_other_and_a_save_outranks_a_checkpoint() {
        let mut p = Progress::opened(1, false, false);
        p.edited(2);
        p.want(Job::Keep);
        assert_eq!(p.next(), Some(Job::Keep));
        p.edited(3);
        p.want(Job::Save);
        p.want(Job::Keep);
        assert_eq!(p.next(), None);
        p.done(true);
        assert_eq!(p.next(), Some(Job::Save));
        p.done(true);
        assert_eq!(p.next(), None);
    }

    #[test]
    fn a_failed_save_keeps_the_note_unsaved_until_asked_again() {
        let mut p = Progress::opened(1, true, true);
        p.edited(2);
        p.want(Job::Save);
        p.next();
        p.done(false);
        assert!(p.failed && p.exposed());
        assert_eq!(p.next(), None);
        p.want(Job::Keep);
        assert_eq!(p.next(), Some(Job::Keep));
        p.done(true);
        assert!(!p.failed && p.dirty());
    }

    #[test]
    fn only_a_note_nobody_typed_in_leaves_no_record() {
        let mut p = Progress::opened(1, false, false);
        assert!(!p.dirty() && p.unrecorded());
        p.edited(2);
        assert!(p.dirty() && p.unrecorded());
        p.want(Job::Keep);
        p.next();
        assert!(!p.unrecorded());
        p.done(true);
        assert!(p.dirty() && !p.exposed() && !p.unrecorded());

        let mut quoted = Progress::opened(1, false, false);
        quoted.written();
        assert!(quoted.exposed());

        let recovered = Progress::opened(1, true, false);
        assert!(recovered.dirty() && !recovered.exposed() && !recovered.unrecorded());
    }
}
