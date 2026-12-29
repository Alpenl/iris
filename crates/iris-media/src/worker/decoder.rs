//! A decoder policy and the decoder actually in use are separate mpv
//! properties. Neither can be inferred from the chosen renderer.
use super::{Action, Event, Format, Mpv, Observed, State, Value};
use iris_core::{DeinterlaceMode, Hwdec};
use std::time::{Duration, Instant};

const HWDEC: &str = "hwdec";
const ACTIVE: &str = "hwdec-current";
const FIELDS: &str = "deinterlace";

pub(super) fn register(client: &Mpv) {
    // Older system libraries may not provide all the optional controls.
    // A missing observation disables that control, never local playback.
    for (index, name) in [HWDEC, ACTIVE, FIELDS].into_iter().enumerate() {
        let _ = client.observe_property(0x150 + index as u64, name, Format::Str);
    }
}

pub(super) fn track(value: &Value) -> Option<u32> {
    let Value::Str(id) = value else { return None };
    id.parse().ok().filter(|&id| id > 0)
}

fn hardware(value: &str) -> Option<bool> {
    if value == "no" {
        return Some(false);
    }
    // Unknown names, including selection policies such as "auto", do
    // not establish acceleration. Copy-back still uses hardware decoding.
    match value.strip_suffix("-copy").unwrap_or(value) {
        "videotoolbox" | "d3d11va" | "dxva2" | "vaapi" | "vdpau" | "nvdec" | "cuda" | "vulkan"
        | "drm" | "v4l2m2m" => Some(true),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Settings {
    surface: bool,
    track: Option<u32>,
    policy: Option<Hwdec>,
    hardware: Option<bool>,
    fields: Option<DeinterlaceMode>,
}

impl Settings {
    pub(super) fn new(surface: bool) -> Self {
        Self {
            surface,
            ..Self::default()
        }
    }

    pub(super) fn property(&mut self, name: &str, value: &Value) {
        let text = match value {
            Value::Str(text) => text.as_str(),
            _ => "",
        };
        match name {
            "vid" => {
                let next = track(value);
                // The option is player-wide, the active decoder belongs
                // to one track. Initial observations can arrive in any order.
                if self.track.is_some() && self.track != next {
                    self.hardware = None;
                }
                self.track = next;
            }
            HWDEC => {
                self.policy = match text {
                    "no" => Some(Hwdec::Off),
                    "auto-copy" | "auto-safe" | "videotoolbox" => Some(Hwdec::AutoSafe),
                    _ => None,
                };
            }
            ACTIVE => self.hardware = hardware(text),
            FIELDS => {
                self.fields = match text {
                    "auto" => Some(DeinterlaceMode::Auto),
                    "no" => Some(DeinterlaceMode::No),
                    "yes" => Some(DeinterlaceMode::Yes),
                    _ => None,
                };
            }
            _ => {}
        }
    }

    pub(super) fn publish(&self, state: &mut State, pending: Option<Action>) {
        if !state.can_step_frames || self.track.is_none() {
            state.hwdec = None;
            state.hwdec_active = None;
            state.deinterlace = None;
            return;
        }
        if matches!(pending, Some(Action::Hwdec(_))) {
            // The old decoder may still be draining after the option changed.
            state.hwdec_active = None;
        } else {
            state.hwdec = self.policy;
            state.hwdec_active = self.hardware;
        }
        if !matches!(pending, Some(Action::Deinterlace(_))) {
            state.deinterlace = self.fields;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Set(&'static str, &'static str),
    Read(&'static str),
}

impl Request {
    pub(super) fn send(self, client: &Mpv, serial: u64) -> iris_mpv::Result<()> {
        match self {
            Self::Set(key, value) => client.command_with_reply(serial, &["set", key, value]),
            Self::Read(key) => client.get_property_async(serial, key, Format::Str),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Send(Request),
    Wait,
    Applied,
    Rejected,
}

#[derive(Clone, Copy)]
enum Step {
    Send(Request),
    Waiting(Request),
    Discard,
    Confirmed(Option<bool>),
    Failed,
}

pub(super) struct Change {
    pub(super) action: Action,
    track: u32,
    key: &'static str,
    expected: &'static str,
    deadline: Instant,
    restarting: bool,
    step: Step,
}

impl Change {
    pub(super) fn new(action: Action, current: &Observed, now: Instant) -> Option<Self> {
        if !current.loaded || !current.can_step_frames() || current.state.ended || current.seeking {
            return None;
        }
        let settings = &current.decoder;
        let (key, expected) = match action {
            Action::Hwdec(mode) if settings.policy.is_some() => {
                // A software renderer cannot consume zero-copy GPU surfaces.
                // Keep the native path on the same preflighted Mac backend.
                let value = match mode {
                    Hwdec::Off => "no",
                    Hwdec::AutoSafe if settings.surface => "videotoolbox",
                    Hwdec::AutoSafe => "auto-copy",
                };
                (HWDEC, value)
            }
            Action::Deinterlace(mode) if settings.fields.is_some() => {
                let value = match mode {
                    DeinterlaceMode::Auto => "auto",
                    DeinterlaceMode::Yes => "yes",
                    DeinterlaceMode::No => "no",
                };
                (FIELDS, value)
            }
            _ => return None,
        };
        Some(Self {
            action,
            track: settings.track?,
            key,
            expected,
            deadline: now + Duration::from_secs(3),
            restarting: false,
            step: Step::Send(Request::Set(key, expected)),
        })
    }

    pub(super) fn observe(&mut self, serial: u64, event: &Event) {
        match event {
            Event::StartFile(_) | Event::FileLoaded | Event::EndFile { .. } => {
                self.step = Step::Failed;
            }
            Event::PropertyChange { name, value, .. }
                if name == "vid" && track(value) != Some(self.track) =>
            {
                self.step = Step::Failed;
            }
            Event::Seek | Event::PlaybackRestart | Event::VideoReconfig => {
                if !matches!(event, Event::VideoReconfig) {
                    self.restarting = matches!(event, Event::Seek);
                }
                self.invalidate_read();
            }
            Event::PropertyChange { name, .. }
                if name == self.key || (self.key == HWDEC && name == ACTIVE) =>
            {
                self.invalidate_read();
            }
            Event::CommandReply { id, error }
                if *id == serial && matches!(self.step, Step::Waiting(Request::Set(..))) =>
            {
                self.step = if *error == 0 {
                    Step::Send(Request::Read(self.key))
                } else {
                    Step::Failed
                };
            }
            Event::GetPropertyReply {
                id,
                error,
                name,
                value,
            } if *id == serial => {
                self.step = match (self.step, error, value) {
                    (Step::Discard, _, _) => Step::Send(Request::Read(self.key)),
                    (Step::Waiting(Request::Read(ACTIVE)), 0, Value::Str(text))
                        if name == ACTIVE =>
                    {
                        match hardware(text) {
                            Some(active) => Step::Confirmed(Some(active)),
                            None => Step::Failed,
                        }
                    }
                    (Step::Waiting(Request::Read(key)), 0, Value::Str(text))
                        if name == key && text == self.expected =>
                    {
                        if key == HWDEC {
                            Step::Send(Request::Read(ACTIVE))
                        } else {
                            Step::Confirmed(None)
                        }
                    }
                    (Step::Waiting(Request::Read(_)), _, _) => Step::Failed,
                    _ => return,
                };
            }
            _ => {}
        }
    }

    fn invalidate_read(&mut self) {
        // A change may arrive after a read was issued or after its
        // answer in the same event batch. Drain and only re-read.
        self.step = match self.step {
            Step::Waiting(Request::Read(_)) => Step::Discard,
            Step::Confirmed(_) | Step::Send(Request::Read(_)) => {
                Step::Send(Request::Read(self.key))
            }
            other => other,
        };
    }

    pub(super) fn poll(&mut self, current: &mut Observed, now: Instant) -> Progress {
        let settings = &current.decoder;
        if now >= self.deadline
            || !current.loaded
            || current.state.ended
            || !current.can_step_frames()
            || settings.track != Some(self.track)
            || matches!(self.step, Step::Failed)
        {
            return Progress::Rejected;
        }
        if self.restarting || current.seeking {
            return Progress::Wait;
        }
        match self.step {
            Step::Send(request) => {
                self.step = Step::Waiting(request);
                Progress::Send(request)
            }
            Step::Confirmed(actual) => {
                let confirmed = match self.action {
                    // "no" from hwdec-current is mpv's genuine software
                    // fallback for an unsupported codec, not a failed write.
                    Action::Hwdec(mode) => {
                        settings.policy == Some(mode)
                            && actual.is_some()
                            && (settings.hardware.is_none() || settings.hardware == actual)
                            && (mode == Hwdec::AutoSafe || actual == Some(false))
                    }
                    Action::Deinterlace(mode) => settings.fields == Some(mode),
                    _ => false,
                };
                if !confirmed {
                    return Progress::Wait;
                }
                // On a paused restart mpv can invalidate the observation
                // without ever repeating it. Keep the matching, post-restart
                // hwdec-current read until the next native observation.
                if let Some(active) = actual {
                    current.decoder.hardware = Some(active);
                }
                Progress::Applied
            }
            _ => Progress::Wait,
        }
    }
}

#[cfg(test)]
mod tests;
