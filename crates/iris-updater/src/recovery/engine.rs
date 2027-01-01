//! Pure decisions shared by the update check, the coordinator and the launcher.
use std::io;

pub type Result<T> = std::result::Result<T, Failure>;
pub type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Disabled,
    Trust,
    /// The live ledger explicitly withdrew this program. A lost device
    /// grant, an invalid signature or an unavailable ledger is never this.
    ProgramRevoked,
    Replay,
    Cancelled,
    NoSpace,
    ChangedBase,
    DamagedPackage,
    NotReady,
    BadProfile,
    OptionalExtension,
    Unhealthy,
    InvalidRecord,
    Io(io::ErrorKind),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::NoSpace,
            kind => Self::Io(kind),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Disabled => "update not available in this mode or installation",
            Self::Trust => "update identity, signature or authorization rejected",
            Self::ProgramRevoked => "program withdrawn",
            Self::Replay => "stale or conflicting update",
            Self::Cancelled => "update cancelled",
            Self::NoSpace => "insufficient space for update",
            Self::ChangedBase => "delta baseline changed",
            Self::DamagedPackage => "package or reconstructed program failed verification",
            Self::NotReady => "update switch is not ready",
            Self::BadProfile => "incompatible profile generation",
            Self::OptionalExtension => "optional extension failed during trial",
            Self::Unhealthy => "trial startup failed",
            Self::InvalidRecord => "invalid program and data selector",
            Self::Io(kind) => return write!(f, "update storage failure ({kind})"),
        })
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Policy {
    #[default]
    Notify,
    PreDownload,
    Disabled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Online,
    Offline,
    /// Safe and private sessions may not even open an update journal.
    Restricted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    Automatic,
    CheckNow,
    DownloadNow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Stop,
    Notify,
    Stage,
}

impl Policy {
    /// Exact spelling shared by the local device preference and its editor.
    /// This value never grants access to a feed or an installer.
    pub const fn preference(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::PreDownload => "pre-download",
            Self::Disabled => "disabled",
        }
    }

    /// Absence is handled by the caller. An unreadable or newer preference
    /// must not silently turn automatic checks back on.
    pub fn from_preference(value: &[u8]) -> Result<Self> {
        [Self::Notify, Self::PreDownload, Self::Disabled]
            .into_iter()
            .find(|choice| choice.preference().as_bytes() == value)
            .ok_or(Failure::InvalidRecord)
    }

    /// Explicit requests do not change the user's automatic check preference.
    pub fn action(self, mode: Mode, request: Request) -> Action {
        if mode != Mode::Online {
            return Action::Stop;
        }
        match (self, request) {
            (Self::Disabled, Request::Automatic) => Action::Stop,
            (Self::PreDownload, Request::Automatic) | (_, Request::DownloadNow) => Action::Stage,
            _ => Action::Notify,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Program {
    pub sequence: u64,
    /// Canonical digest of the installed program tree, not the archive.
    pub tree: Digest,
}

pub struct Package {
    pub url: String,
    pub size: u64,
    pub sha256: Digest,
}

pub struct Delta {
    pub base: Program,
    pub package: Package,
}

/// A failed single-step delta may use exactly this manifest's full package.
/// No other failures, including platform signature errors, are recoverable.
pub(crate) fn transfer(
    active: Program,
    full: &Package,
    delta: Option<&Delta>,
    mut build: impl FnMut(&Package, Option<Program>) -> Result<()>,
) -> Result<()> {
    if let Some(d) = delta.filter(|d| d.base == active && d.package.size < full.size) {
        match build(&d.package, Some(d.base)) {
            Err(Failure::ChangedBase | Failure::DamagedPackage) => {}
            result => return result,
        }
    }
    build(full, None)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Data {
    pub profile: u64,
    pub generation: u64,
    pub format: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pair {
    pub program: Program,
    pub data: Data,
}

impl Pair {
    pub(crate) fn validate(self, host: &mut impl Launcher) -> Result<()> {
        host.authorize(self.program)?;
        host.validate(self)?;
        host.authorize(self.program)
    }

    fn valid(self) -> bool {
        self.program.sequence != 0
            && self.data.profile != 0
            && self.data.generation != 0
            && self.data.format != 0
    }

    fn follows(self, old: Self) -> bool {
        self.valid()
            && self.program.sequence > old.program.sequence
            && self.data.profile == old.data.profile
            && self.data.format >= old.data.format
            && (self.data.format == old.data.format)
                == (self.data.generation == old.data.generation)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Readiness {
    pub confirmed: bool,
    pub playback_stopped: bool,
    pub drafts_saved: bool,
    pub jobs_resolved: bool,
}

pub struct Health {
    pub main_window: bool,
    pub data_read_write: bool,
    pub native_backend: bool,
}

/// Check cancellation, device, authorization and version revocations live.
/// Never trust a grant copied out of a snapshot.
pub trait Authorization {
    /// Return ProgramRevoked only for the exact withdrawn program. A device
    /// or user denial takes precedence, including during a repair.
    fn authorize(&mut self, target: Program) -> Result<()>;
}

/// The desktop owns program slots and delegates coherent snapshots to its data
/// owner. All generation IDs are local capabilities, never paths from a feed.
pub trait Launcher: Authorization {
    /// Recheck the exact program (tree and platform signature) and profile.
    fn validate(&mut self, pair: Pair) -> Result<()>;
    /// Independently authorize use of this specific protected profile for a
    /// forward repair. Confirm its identity, generation, format, integrity,
    /// current device and user grants without executing the withdrawn binary
    /// or restoring grants from its snapshot. Missing proof denies repair.
    fn authorize_repair_source(&mut self, _protected: Pair) -> Result<()> {
        Err(Failure::Trust)
    }
    /// Create and sync a fresh, consistent writable generation of the same
    /// profile. Exclude original media, cache, models and authority records.
    fn migrate_copy(&mut self, source: Data, target_format: u32) -> Result<u64>;
    /// The trial must not lose, change or add ordinary user work. Reconcile
    /// the migrated generation with the protected source before publication.
    fn validate_migration(&mut self, source: Data, candidate: Data) -> Result<()>;
    /// Probe with ordinary writes blocked. Check writability in a transaction
    /// that is always rolled back, including when the format stays the same.
    fn probe(&mut self, candidate: Pair) -> Result<Health>;
    fn disable_failed_extension(&mut self) -> Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Startup {
    Active(Pair),
    /// Both generations are for explicit repair only. Neither is authorized
    /// for a downgraded launch or a destructive restore.
    Repair {
        protected: Pair,
        retained: Option<Pair>,
        reason: Failure,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Pending {
    Prepared(Pair),
    Trial(Pair),
}

/// Attached in memory to the exact staged package. Recovery never infers
/// consent to repair from a persisted trial or a generic trust failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Current,
    Withdrawn(Pair),
}

impl Source {
    pub fn check(self, active: Pair, target: Program, host: &mut impl Authorization) -> Result<()> {
        match self {
            Self::Current => host.authorize(active.program),
            Self::Withdrawn(protected) => {
                if protected != active || target.tree == protected.program.tree {
                    return Err(Failure::Replay);
                }
                match host.authorize(active.program) {
                    Err(Failure::ProgramRevoked) => Ok(()),
                    Err(other) => Err(other),
                    Ok(()) => Err(Failure::NotReady),
                }
            }
        }
    }

    fn authorize(self, active: Pair, target: Program, host: &mut impl Launcher) -> Result<()> {
        self.check(active, target, host)?;
        if let Self::Withdrawn(protected) = self {
            host.authorize_repair_source(protected)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct State {
    pub active: Pair,
    pub retained: Option<Pair>,
    pub pending: Option<Pending>,
}

impl State {
    pub fn initial(active: Pair) -> Self {
        Self {
            active,
            retained: None,
            pending: None,
        }
    }

    pub fn valid(self) -> bool {
        self.active.valid()
            && self
                .retained
                .is_none_or(|old| old.valid() && self.active.follows(old))
            && self.pending.is_none_or(|p| {
                let (Pending::Prepared(next) | Pending::Trial(next)) = p;
                next.follows(self.active)
                    && self.retained.is_none_or(|old| {
                        next.data.generation != old.data.generation || next.data == old.data
                    })
            })
    }

    /// Before commit the candidate never owns user writes. After commit a
    /// launch failure must protect the new data even if the old program works.
    pub fn resume(&self, host: &mut impl Launcher) -> Startup {
        match self.active.validate(host) {
            Ok(()) => Startup::Active(self.active),
            Err(reason) => Startup::Repair {
                protected: self.active,
                retained: self.retained,
                reason,
            },
        }
    }

    pub fn install(
        self,
        target: Program,
        format: u32,
        source: Source,
        ready: Readiness,
        host: &mut impl Launcher,
        mut publish: impl FnMut(Self) -> Result<()>,
    ) -> Result<Pair> {
        if self.pending.is_some()
            || !ready.confirmed
            || !ready.playback_stopped
            || !ready.drafts_saved
            || !ready.jobs_resolved
        {
            return Err(Failure::NotReady);
        }
        if target.sequence <= self.active.program.sequence || format < self.active.data.format {
            return Err(Failure::Replay);
        }
        match source {
            Source::Current => self.active.validate(host)?,
            Source::Withdrawn(_) => source.authorize(self.active, target, host)?,
        }
        host.authorize(target)?;
        let mut data = self.active.data;
        if data.format != format {
            data.generation = host.migrate_copy(data, format)?;
            data.format = format;
        }
        let candidate = Pair {
            program: target,
            data,
        };
        let prepared = Self {
            pending: Some(Pending::Prepared(candidate)),
            ..self
        };
        if !prepared.valid() {
            return Err(Failure::BadProfile);
        }
        source.authorize(self.active, target, host)?;
        candidate.validate(host)?;
        publish(prepared)?;
        publish(Self {
            pending: Some(Pending::Trial(candidate)),
            ..self
        })?;
        source.authorize(self.active, target, host)?;
        host.authorize(target)?;
        let health = match host.probe(candidate) {
            Err(Failure::OptionalExtension) => {
                host.disable_failed_extension()?;
                source.authorize(self.active, target, host)?;
                candidate.validate(host)?;
                host.probe(candidate)?
            }
            result => result?,
        };
        if !(health.main_window && health.data_read_write && health.native_backend) {
            return Err(Failure::Unhealthy);
        }
        // A healthy candidate cannot vouch for the rollback pair after a
        // migration and trial. Never reopen a withdrawn program for repair.
        if source == Source::Current {
            self.active.validate(host)?;
        }
        candidate.validate(host)?;
        if data != self.active.data {
            source.authorize(self.active, target, host)?;
            host.validate_migration(self.active.data, data)?;
        }
        // A platform or tree check may take long enough for either grant
        // to change. Consult both live authorities immediately before commit.
        source.authorize(self.active, target, host)?;
        host.authorize(target)?;
        publish(Self {
            active: candidate,
            retained: Some(self.active),
            pending: None,
        })?;
        Ok(candidate)
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
