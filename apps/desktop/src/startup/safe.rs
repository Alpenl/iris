//! Only an explicitly selected ordinary Next window owns startup history.
//! Keep the same profile lock from inspection through the writer's first
//! window acknowledgement. A peer, verifier or recovery window cannot clear it.
mod policy;
mod shortcut;
#[cfg(test)]
mod tests;

use super::{Mode, ProfileAction, Scope};
use iris_data::{Profile, ProfileMode, config::StartupFile};
use policy::Record;
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Offer {
    Repeated,
    Unreadable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Choice {
    Automatic,
    Safe,
    Normal,
    Cancel,
}

struct Check {
    profile: Profile,
    file: Option<(StartupFile, Record)>,
}

pub(crate) struct Attempt(StartupFile);

pub(crate) struct Review {
    scope: Scope,
    check: Option<Check>,
}

pub(crate) struct Start {
    pub(crate) scope: Scope,
    pub(crate) reserved: Option<(Profile, Attempt)>,
}

impl Review {
    pub(crate) fn inspect(
        scope: Scope,
        batch: &iris_app::LocalBatch,
    ) -> Result<Option<Self>, &'static str> {
        Self::inspect_open(scope, shortcut::held, |scope| {
            super::forward::send(scope, batch)
        })
    }

    #[cfg(test)]
    pub(crate) fn inspect_with(
        scope: Scope,
        held: impl FnOnce() -> bool,
    ) -> Result<Self, &'static str> {
        Self::inspect_open(scope, held, |_| None)?.ok_or("empty launch cannot be forwarded")
    }

    fn inspect_open(
        mut scope: Scope,
        held: impl FnOnce() -> bool,
        on_busy: impl FnOnce(&Scope) -> Option<Result<(), &'static str>>,
    ) -> Result<Option<Self>, &'static str> {
        let ordinary = scope.mode == Mode::Normal
            && scope
                .persistent
                .as_ref()
                .is_none_or(|p| p.action == ProfileAction::Window);
        #[cfg(feature = "devtools")]
        let ordinary = ordinary && scope.fixture.is_none();
        if ordinary && held() {
            scope.persistent = None;
            scope.mode = Mode::Safe;
        }
        match Check::inspect(&scope) {
            Ok(check) => Ok(Some(Self { scope, check })),
            // Only the initial writer election can forward. A later busy
            // database or a failed recovery must never duplicate a gesture.
            Err(Inspection::Busy) => {
                let result = on_busy(&scope);
                scope.finish()?;
                result.unwrap_or(Err("selected profile already in use"))?;
                Ok(None)
            }
            Err(Inspection::Rejected(error)) => {
                scope.finish()?;
                Err(error)
            }
        }
    }

    pub(crate) fn offer(&self) -> Option<Offer> {
        self.check.as_ref().and_then(Check::offer)
    }

    pub(crate) fn choose(self, choice: Choice) -> Result<Option<Start>, &'static str> {
        let offer = self.offer();
        let Self { mut scope, check } = self;
        let reserved = match (choice, offer) {
            (Choice::Cancel, _) => {
                scope.finish()?;
                return Ok(None);
            }
            (Choice::Safe, Some(_)) => {
                scope.persistent = None;
                scope.mode = Mode::Safe;
                None
            }
            (Choice::Automatic, None) | (Choice::Normal, Some(Offer::Repeated)) => {
                match check.map(Check::begin).transpose() {
                    Ok(reserved) => reserved,
                    Err(error) => {
                        scope.finish()?;
                        return Err(error);
                    }
                }
            }
            _ => {
                scope.finish()?;
                return Err("startup selection rejected");
            }
        };
        Ok(Some(Start { scope, reserved }))
    }
}

impl Attempt {
    /// Called only by the profile writer once the ordinary window is live.
    pub(crate) fn ready(mut self, profile: &Profile) -> io::Result<()> {
        self.0.publish(profile, Record::Ready.bytes())
    }
}

enum Inspection {
    Busy,
    Rejected(&'static str),
}

impl Check {
    fn inspect(scope: &Scope) -> Result<Option<Self>, Inspection> {
        let Some(selected) = scope.persistent.as_ref() else {
            return Ok(None);
        };
        if scope.mode != Mode::Normal || selected.action != ProfileAction::Window {
            return Ok(None);
        }
        let parent = scope
            .profile_parent()
            .ok_or(Inspection::Rejected("selected profile ownership changed"))?;
        let profile = Profile::reopen(&parent, ProfileMode::Normal, selected.portable).map_err(
            |err| match err.kind() {
                io::ErrorKind::WouldBlock => Inspection::Busy,
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                    Inspection::Rejected("selected profile is read-only or requires recovery")
                }
                _ => Inspection::Rejected(
                    "cannot reopen selected profile. Use --init-profile only for a new location",
                ),
            },
        )?;
        let file = StartupFile::open(&profile).ok().and_then(|file| {
            let record = Record::decode(file.bytes())?;
            Some((file, record))
        });
        Ok(Some(Self { profile, file }))
    }

    fn offer(&self) -> Option<Offer> {
        match &self.file {
            None => Some(Offer::Unreadable),
            Some((_, record)) if record.offer() => Some(Offer::Repeated),
            Some(_) => None,
        }
    }

    /// A fresh retry must keep reporting the previous failures until a
    /// window really opens. A read error must never authorize replacement.
    fn begin(self) -> Result<(Profile, Attempt), &'static str> {
        let (mut file, record) = self.file.ok_or("startup record requires recovery")?;
        file.publish(&self.profile, record.begin().bytes())
            .map_err(|_| "cannot record startup. Try --safe-mode without a profile")?;
        Ok((self.profile, Attempt(file)))
    }
}
