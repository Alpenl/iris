//! Optional playback commands and the trusted end of notes.append v1.
//! No guest receives a note body, an attachment path or a playback handle.
mod curve;
pub mod delivery;
pub mod native;
pub mod study;
#[cfg(test)]
mod tests;

use crate::{
    grants::{Access, Binding, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::{Call, Session},
};
pub use iris_api::v2::{
    Capability, DeliveryOutcome, ErrorCode, Generation, HostCommand, HostEvent, Id,
};
use iris_core::{
    Action,
    history::{TimeLink, valid_digest},
    library::MediaKey,
};
pub use iris_core::{
    annotations::{Addition, AppendTarget, NoteTarget},
    library::Location,
};
use std::time::{Duration, Instant};

/// Borrow live host facts at each boundary. The source may be a different
/// package in the same window providing heat or an indexed transcript.
pub struct Host<'a> {
    pub index: &'a ManifestIndex,
    pub registration: &'a Registration,
    /// Host-assigned installation handle used for delegated requests.
    pub instance: u64,
    pub session: &'a mut Session,
    pub scope: Scope,
    pub access: Access,
    pub source: Option<(&'a Session, Scope)>,
}

fn same_window(a: Scope, b: Scope) -> bool {
    matches!(
        (a, b),
        (
            Scope::Normal { profile: p, window: w, media: m, .. },
            Scope::Normal { profile, window, media, .. }
        ) if (p, w, m) == (profile, window, media)
    )
}

#[derive(Clone)]
struct Origin {
    registration: Registration,
    instance: u64,
    scope: Scope,
    binding: Binding,
}

impl Origin {
    fn matches_session(&self, index: &ManifestIndex, session: &Session) -> bool {
        session.is_enabled(&self.registration)
            && session
                .bind(index, self.binding.access())
                .is_ok_and(|live| live.same_grant(&self.binding))
    }

    fn valid(&self, host: &Host<'_>) -> bool {
        let (session, scope) = if host.registration == &self.registration {
            if self.instance != host.instance {
                return false;
            }
            (&*host.session, host.scope)
        } else if let Some(pair) = host.source {
            pair
        } else {
            return false;
        };
        self.scope == scope
            && same_window(scope, host.scope)
            && self.matches_session(host.index, session)
    }
}

/// A single host event. Only trusted input dispatch creates this value.
/// A continuation retains the exact grant captured by the rendered control.
pub struct Invocation {
    origin: Origin,
    call: Call,
}

impl Invocation {
    pub fn begin(
        host: &mut Host<'_>,
        binding: &Binding,
        deadline: Instant,
    ) -> Result<Self, ErrorCode> {
        if host.instance == 0
            || host.access.requester != Requester::User
            || !host.session.is_enabled(host.registration)
        {
            return Err(ErrorCode::Denied);
        }
        let call = host
            .session
            .begin(host.index, binding, host.scope, host.access, deadline)?;
        Ok(Self {
            origin: Origin {
                registration: host.registration.clone(),
                instance: host.instance,
                scope: host.scope,
                binding: binding.clone(),
            },
            call,
        })
    }

    pub fn worker(&self) -> &Call {
        &self.call
    }

    /// A queued local operation must check again inside the profile writer.
    pub fn active(&self) -> bool {
        !self.call.cancel_token().is_cancelled()
            && !self.call.worker().is_cancelled()
            && !self.call.deadline().is_expired()
    }

    fn matches(&self, host: &Host<'_>, caps: &[Capability]) -> bool {
        host.registration == &self.origin.registration
            && self.origin.valid(host)
            && host.access == self.origin.binding.access()
            && caps.contains(&host.access.capability)
            && self.active()
    }

    fn finish<T>(
        self,
        host: &mut Host<'_>,
        caps: &[Capability],
        effect: impl FnOnce() -> T,
    ) -> Result<T, ErrorCode> {
        if !self.matches(host, caps) {
            return Err(ErrorCode::Denied);
        }
        host.session
            .execute(host.index, &self.call, host.scope, host.access, effect)
    }
}

impl Drop for Invocation {
    fn drop(&mut self) {
        // An abandoned review must not leave a live delivery behind.
        self.call.cancel_token().cancel();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scene {
    pub key: MediaKey,
    pub generation: Generation,
    pub duration_ms: u64,
    pub live: bool,
}

impl Scene {
    fn valid(self, scope: Scope) -> bool {
        matches!(
            scope, Scope::Normal { profile, media, .. }
                if profile != 0 && profile == self.key.profile.0
                    && media != 0 && media == self.generation.media.0
        ) && self.key.content.0 != 0
            && self.key.revision.0 != 0
            && !self.live
            && self.duration_ms != 0
    }

    fn same_load(self, other: Self) -> bool {
        self.key == other.key
            && self.generation.media == other.generation.media
            && self.generation.context == other.generation.context
            && self.duration_ms == other.duration_ms
            && self.live == other.live
    }

    fn link(self, ms: u64, digest: &str) -> Result<TimeLink, ErrorCode> {
        if ms > self.duration_ms || !valid_digest(digest) {
            return Err(ErrorCode::RangeInvalid);
        }
        Ok(TimeLink {
            position_ms: ms,
            media: Some(digest.to_owned()),
        })
    }
}

pub const COMMANDS: [&str; 3] = ["next_highlight", "play_highlights", "note_highlight"];

fn declared(host: &Host<'_>, command: &str) -> bool {
    COMMANDS.contains(&command)
        && host
            .index
            .get(host.registration)
            .is_some_and(|m| m.entry.is_some() && m.commands.iter().any(|c| c.id == command))
}

fn has_commands(index: &ManifestIndex, registration: &Registration) -> bool {
    index.get(registration).is_some_and(|m| {
        m.entry.is_some() && m.commands.iter().any(|c| COMMANDS.contains(&c.id.as_str()))
    })
}

struct Analysis {
    source: Origin,
    reader: Option<Origin>,
    scene: Scene,
    curve: curve::Curve,
    audio: bool,
}

struct Clips {
    origin: Origin,
    index: usize,
    waiting: bool,
}

#[derive(Default)]
pub struct Highlights {
    analysis: Option<Analysis>,
    clips: Option<Clips>,
}

#[derive(Clone, Copy, Default)]
pub struct Clock {
    pub position_ms: u64,
    pub paused: bool,
    /// The seek belongs to this sequence and the backend presented its frame.
    pub settled: bool,
    pub manual_seek: bool,
    pub failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    NoData,
    LastPeak,
    Stopped,
    Waiting,
    Jumped,
    Finished,
}

impl Highlights {
    pub fn stop_sequence(&mut self) {
        self.clips = None;
    }

    pub fn has_peaks(&self) -> bool {
        self.analysis
            .as_ref()
            .is_some_and(|a| !a.curve.peaks.is_empty())
    }

    pub fn playing(&self) -> bool {
        self.clips.is_some()
    }

    pub fn clear(&mut self) {
        self.analysis = None;
        self.clips = None;
    }

    /// Called from the existing SetTimelineMeta branch after the host has
    /// validated the chapter/skip fields. They never enter the peak detector.
    pub fn timeline(
        &mut self,
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
        command: &HostCommand,
    ) -> Result<(), ErrorCode> {
        let HostCommand::SetTimelineMeta {
            media,
            generation,
            heat,
            activity,
            ..
        } = command
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        if *generation != scene.generation || *media != scene.generation.media {
            return Err(ErrorCode::StaleHandle);
        }
        if !activity.is_empty()
            && !host
                .index
                .get(host.registration)
                .and_then(|m| m.api_version.as_deref())
                .and_then(iris_api::ApiVersion::parse)
                .is_some_and(|v| {
                    v.supports(iris_api::ApiVersion {
                        major: 0,
                        minor: 0,
                        patch: 9,
                    })
                })
        {
            return Err(ErrorCode::Unsupported);
        }
        let origin = event.origin.clone();
        let scope = host.scope;
        event.finish(host, &[Capability::MediaEnhance], || {
            if !scene.valid(scope) {
                self.clear();
                return Ok(());
            }
            let next = curve::Curve::audience(scene.duration_ms, heat, activity)?;
            self.clips = None;
            self.analysis = next.map(|curve| Analysis {
                source: origin,
                reader: None,
                scene,
                curve,
                audio: false,
            });
            Ok(())
        })?
    }

    /// Only a host-authorized RMS snapshot is accepted. Audience data wins.
    pub fn levels(
        &mut self,
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
        levels: &[(u64, f32)],
    ) -> Result<(), ErrorCode> {
        let source = event.origin.clone();
        let scope = host.scope;
        let retain = self
            .current(host, scene)
            .is_some_and(|analysis| !analysis.audio || self.clips.is_some());
        event.finish(host, &[Capability::ReadMediaAudio], || {
            if !scene.valid(scope) {
                self.clear();
                return Ok(());
            }
            if retain {
                return Ok(());
            }
            let next = curve::Curve::audio(scene.duration_ms, levels)?;
            self.clips = None;
            self.analysis = next.map(|curve| Analysis {
                source,
                reader: None,
                scene,
                curve,
                audio: true,
            });
            Ok(())
        })?
    }

    fn current(&self, host: &Host<'_>, scene: Scene) -> Option<&Analysis> {
        self.analysis.as_ref().filter(|a| {
            scene.valid(host.scope)
                && scene.same_load(a.scene)
                && host.instance != 0
                && host.session.is_enabled(host.registration)
                && host.index.get(host.registration).is_some()
                && a.source.valid(host)
        })
    }

    /// A missing or revoked source leaves the ordinary seek bar intact.
    pub fn samples(&self, host: &Host<'_>, scene: Scene) -> Option<&[f32; 256]> {
        if !has_commands(host.index, host.registration) {
            return None;
        }
        let analysis = self.current(host, scene)?;
        if analysis.source.registration != *host.registration
            && !host
                .session
                .allows(host.registration, Capability::ReadState)
        {
            return None;
        }
        Some(&analysis.curve.samples)
    }

    /// A separately installed highlighter can be authorized for a particular
    /// source snapshot. Only the command handler can attach this reader.
    pub fn bind_surface(
        &mut self,
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
    ) -> Result<(), ErrorCode> {
        self.samples(host, scene).ok_or(ErrorCode::Denied)?;
        let analysis = self.analysis.as_mut().ok_or(ErrorCode::StaleHandle)?;
        let origin = event.origin.clone();
        event.finish(host, &[Capability::ReadState], || {
            analysis.reader = Some(origin)
        })
    }

    /// Read through one window's PluginCenter. The original bindings were
    /// issued to specific sessions and cannot move to another window or
    /// survive an equal-looking regrant. Inspection starts no workers.
    pub fn samples_if_current(
        &self,
        index: &ManifestIndex,
        sessions: &[Session],
        scene: Scene,
    ) -> Option<&[f32; 256]> {
        let analysis = self.analysis.as_ref()?;
        let source = &analysis.source;
        let current = |origin: &Origin| sessions.iter().any(|s| origin.matches_session(index, s));
        if !scene.valid(source.scope) || !analysis.scene.same_load(scene) || !current(source) {
            return None;
        }
        let reader = analysis.reader.as_ref().unwrap_or(source);
        if !same_window(source.scope, reader.scope)
            || !has_commands(index, &reader.registration)
            || (analysis.reader.is_some() && !current(reader))
        {
            return None;
        }
        Some(&analysis.curve.samples)
    }

    fn nearest(
        &self,
        host: &Host<'_>,
        scene: Scene,
        now: u64,
        digest: &str,
    ) -> Result<(Origin, TimeLink), ErrorCode> {
        if !declared(host, "note_highlight") || now > scene.duration_ms {
            return Err(ErrorCode::Denied);
        }
        let a = self.current(host, scene).ok_or(ErrorCode::Unsupported)?;
        let ms = a
            .curve
            .peaks
            .iter()
            .min_by_key(|p| p.abs_diff(now))
            .ok_or(ErrorCode::Unsupported)?;
        Ok((a.source.clone(), scene.link(*ms, digest)?))
    }

    pub fn command(
        &mut self,
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
        command: &str,
        clock: Clock,
        mut dispatch: impl FnMut(Action) -> bool,
    ) -> Result<Playback, ErrorCode> {
        if !matches!(command, "next_highlight" | "play_highlights") || !declared(host, command) {
            return Err(ErrorCode::Unsupported);
        }
        let peaks = self
            .current(host, scene)
            .map(|a| a.curve.peaks.clone())
            .unwrap_or_default();
        let origin = event.origin.clone();
        event.finish(host, &[Capability::ControlPlayback], || {
            let was_playing = self.clips.take().is_some();
            if command == "play_highlights" && was_playing {
                return Ok(Playback::Stopped);
            }
            if peaks.is_empty() || clock.position_ms > scene.duration_ms {
                return Ok(Playback::NoData);
            }
            if command == "next_highlight" {
                let Some(ms) = peaks
                    .into_iter()
                    .find(|p| *p > clock.position_ms.saturating_add(500))
                else {
                    return Ok(Playback::LastPeak);
                };
                if !dispatch(Action::Seek(Duration::from_millis(ms))) {
                    return Err(ErrorCode::BadState);
                }
            } else {
                let half = half_clip(scene.duration_ms);
                if !dispatch(Action::Seek(Duration::from_millis(
                    peaks[0].saturating_sub(half),
                ))) || (clock.paused && !dispatch(Action::Toggle))
                {
                    return Err(ErrorCode::BadState);
                }
                self.clips = Some(Clips {
                    origin,
                    index: 0,
                    waiting: true,
                });
            }
            Ok(Playback::Jumped)
        })?
    }

    /// Only a confirmed player clock advances the sequence. User seeks,
    /// replacement loads, withdrawal and failed seeks end it without effects.
    pub fn tick(
        &mut self,
        host: &Host<'_>,
        scene: Scene,
        clock: Clock,
        mut dispatch: impl FnMut(Action) -> bool,
    ) -> Playback {
        let Some(mut clips) = self.clips.take() else {
            return Playback::Stopped;
        };
        let Some(a) = self.current(host, scene) else {
            self.clear();
            return Playback::Stopped;
        };
        if !clips.origin.valid(host)
            || host.registration != &clips.origin.registration
            || clock.manual_seek
            || clock.failed
            || clock.position_ms > scene.duration_ms
        {
            return Playback::Stopped;
        }
        let Some(&point) = a.curve.peaks.get(clips.index) else {
            return Playback::Stopped;
        };
        let half = half_clip(scene.duration_ms);
        let end = point.saturating_add(half).min(scene.duration_ms);
        let mut status = Playback::Waiting;
        if clips.waiting {
            if clock.settled
                && clock.position_ms >= point.saturating_sub(half).saturating_sub(250)
                && clock.position_ms < end
            {
                clips.waiting = false;
            } else if clock.settled {
                return Playback::Stopped;
            }
        } else if !clock.paused && clock.position_ms >= end {
            clips.index += 1;
            let Some(&next) = a.curve.peaks.get(clips.index) else {
                return if dispatch(Action::Toggle) {
                    Playback::Finished
                } else {
                    Playback::Stopped
                };
            };
            if !dispatch(Action::Seek(Duration::from_millis(
                next.saturating_sub(half),
            ))) {
                return Playback::Stopped;
            }
            clips.waiting = true;
            status = Playback::Jumped;
        }
        self.clips = Some(clips);
        status
    }
}

fn half_clip(duration: u64) -> u64 {
    (duration / 24).clamp(1000, 7000)
}
