//! Opt-in Next direct installs only. The legacy updater never opens this
//! journal. No Next endpoint, signing key or OS installer is enabled here.
//!
//! The launcher owns isolated program and profile generations. It reads one
//! durable selector at startup, and only enables ordinary writes after
//! `install` returns successfully or `resume` selects an active pair.

mod engine;
mod journal;
pub mod local;
mod packages;
pub mod status;

pub use engine::{
    Action, Authorization, Data, Delta, Digest, Failure, Health, Launcher, Mode, Package, Pair,
    Policy, Program, Readiness, Request, Result, Startup,
};
pub use local::LocalLauncher;
pub use packages::{Artifacts, Feed, Offer, Release, Signed, Staged, Target};

use engine::{Source, State};
use journal::Journal;
use std::path::Path;

/// An exclusively locked, host-provisioned private Next control directory,
/// separate from program slots, user snapshots and the revocation ledger.
pub struct Coordinator {
    journal: Journal,
    mode: Mode,
}

impl Coordinator {
    /// First-time setup for an already independently installed Next program.
    /// Never call as a fallback for a failed open, or with a legacy baseline.
    pub fn initialize(
        root: &Path,
        target: Target,
        mode: Mode,
        active: Pair,
        host: &mut impl Launcher,
    ) -> Result<Self> {
        target.check(mode)?;
        if !State::initial(active).valid() {
            return Err(Failure::BadProfile);
        }
        active.validate(host)?;
        Ok(Self {
            journal: Journal::create(root, target, active)?,
            mode,
        })
    }

    pub fn open(root: &Path, target: Target, mode: Mode) -> Result<Self> {
        target.check(mode)?;
        Ok(Self {
            journal: Journal::open(root, target)?,
            mode,
        })
    }

    /// Recover from the last completed publication. A failed write or a
    /// corrupted journal must be investigated, never treated as first run.
    pub fn resume(&mut self, host: &mut impl Launcher) -> Result<Startup> {
        let mut state = self.journal.state()?;
        let startup = state.resume(host);
        // An interrupted repair never makes its trial a recovery point.
        // Only retire it after independent permission to use the protected
        // source. Keep both slots and the high-water mark for the next try.
        if state.pending.is_some()
            && match startup {
                Startup::Active(_) => true,
                Startup::Repair {
                    protected,
                    reason: Failure::ProgramRevoked,
                    ..
                } => host.authorize_repair_source(protected).is_ok(),
                Startup::Repair { .. } => false,
            }
        {
            state.pending = None;
            self.journal.publish(state)?;
        } else {
            // Program and profile verification can be slow. Never authorize
            // a launch from a selector or lock replaced during that work.
            self.journal.state()?;
        }
        Ok(startup)
    }

    /// Call before requesting any metadata. Missing Next pins, disabled
    /// checks and offline sessions never authorize a request.
    pub fn action(&self, feed: &Feed<'_>, request: Request) -> Result<Action> {
        let action = feed.policy.action(self.mode, request);
        if action != Action::Stop {
            feed.configured(&self.journal.target)?;
            self.journal.baseline()?;
        }
        Ok(action)
    }

    /// Keep the decoded target private until both signature and scope pass.
    /// The host supplies the approved decoder for the exact signed bytes.
    /// There is intentionally no alternate or unsigned wire format.
    pub fn check(
        &mut self,
        feed: &Feed<'_>,
        request: Request,
        signed: Signed<'_>,
        decode: impl FnOnce(&[u8]) -> Result<Release>,
        store: &mut impl Artifacts,
    ) -> Result<Offer> {
        let action = self.action(feed, request)?;
        if action == Action::Stop {
            return Err(Failure::Disabled);
        }
        let active = self.journal.baseline()?;
        let offer = feed.verify(&self.journal.target, signed, decode, active, action)?;
        store.authorize(offer.program())?;
        self.journal
            .observe(offer.program().sequence, offer.manifest)?;
        Ok(offer)
    }

    /// Downloading or prefetching cannot switch the active program.
    pub fn stage(&self, offer: Offer, store: &mut impl Artifacts) -> Result<Staged> {
        self.stage_from(offer, Source::Current, store)
    }

    /// Explicit forward repair of the exact pair reported by `resume`. Only
    /// the signed full archive can be used, even with a matching delta.
    /// `install` still needs fresh confirmation and separate profile approval.
    pub fn stage_repair(
        &self,
        protected: Pair,
        offer: Offer,
        store: &mut impl Artifacts,
    ) -> Result<Staged> {
        self.stage_from(offer, Source::Withdrawn(protected), store)
    }

    fn stage_from(
        &self,
        offer: Offer,
        source: Source,
        store: &mut impl Artifacts,
    ) -> Result<Staged> {
        self.check_current(&offer)?;
        offer.stage(store, source)
    }

    /// The launcher must hold the profile and application quiescence guards
    /// until commit. On error close the trial and call resume before relaunch.
    pub fn install(
        &mut self,
        staged: Staged,
        ready: Readiness,
        host: &mut impl Launcher,
    ) -> Result<Pair> {
        let offer = staged.offer();
        self.check_current(offer)?;
        self.journal.state()?.install(
            offer.program(),
            offer.format(),
            staged.source,
            ready,
            host,
            |state| self.journal.publish(state),
        )
    }

    fn check_current(&self, offer: &Offer) -> Result<()> {
        // A predownload can outlive its originating session. Recheck the
        // current mode before both staging and switching the selected pair.
        if self.mode != Mode::Online || offer.action() != Action::Stage {
            return Err(Failure::Disabled);
        }
        if offer.target() != &self.journal.target
            || self.journal.baseline()? != offer.baseline
            || !self
                .journal
                .current(offer.program().sequence, offer.manifest)
        {
            return Err(Failure::Replay);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) const TEST_READY: Readiness = Readiness {
    confirmed: true,
    playback_stopped: true,
    drafts_saved: true,
    jobs_resolved: true,
};

#[cfg(test)]
pub(crate) fn test_host_target() -> Target {
    let (platform, arch, install_type) = if cfg!(windows) {
        ("windows", "x86_64", "windows-zip")
    } else if cfg!(target_os = "linux") {
        ("linux", "x86_64", "linux-appimage")
    } else if cfg!(target_arch = "x86_64") {
        ("macos", "x86_64", "macos-app")
    } else {
        ("macos", "arm64", "macos-app")
    };
    Target {
        app_id: "io.github.alpenl.iris-next.dev".into(),
        channel: "dev".into(),
        platform: platform.into(),
        arch: arch.into(),
        install_type: install_type.into(),
        repository: "fixture/next".into(),
    }
}

#[cfg(test)]
mod tests;
