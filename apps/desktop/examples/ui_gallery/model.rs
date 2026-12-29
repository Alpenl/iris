//! Local-only exercises. No player, network, clipboard or profile handles.
use crate::kit::{Appearance, Change, ControlState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Reset,
    Setting(Change),
    Width,
    Floating,
    Account,
    Granted,
    Busy,
    Submit,
    Position,
    Mute,
}

impl Control {
    pub fn all() -> Vec<Self> {
        use Control::*;
        std::iter::once(Reset)
            .chain(Change::ALL.map(Setting))
            .chain([
                Width, Floating, Account, Granted, Busy, Submit, Position, Mute,
            ])
            .collect()
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Reset => "gallery-reset",
            Self::Setting(setting) => setting.id(),
            Self::Width => "gallery-width",
            Self::Floating => "gallery-floating",
            Self::Account => "gallery-account",
            Self::Granted => "gallery-grant",
            Self::Busy => "gallery-busy",
            Self::Submit => "gallery-submit",
            Self::Position => "gallery-position",
            Self::Mute => "gallery-mute",
        }
    }

    fn region(self) -> usize {
        match self {
            Self::Reset | Self::Setting(_) => 0,
            Self::Position | Self::Mute => 2,
            _ => 1,
        }
    }
}

pub const LENGTH: u16 = 300;
pub const STEP: u16 = 5;
const WIDTHS: [u16; 3] = [824, 1280, 430];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Focus(Control),
    Position(u16),
    Close,
}

#[derive(Default)]
pub struct Sample {
    pub appearance: Appearance,
    pub floating: bool,
    pub account: bool,
    pub granted: bool,
    pub busy: bool,
    pub submissions: u32,
    pub seconds: u16,
    pub muted: bool,
    width: usize,
}

impl Sample {
    pub fn new(appearance: Appearance) -> Self {
        Self {
            appearance,
            seconds: 75,
            ..Default::default()
        }
    }
    pub fn width(&self) -> u16 {
        WIDTHS[self.width]
    }
    pub fn set_seconds(&mut self, seconds: f64) {
        if seconds.is_finite() {
            self.seconds = seconds.round().clamp(0., LENGTH.into()) as u16;
        }
    }

    pub fn state(&self, control: Control) -> ControlState {
        use Control::*;
        let a = self.appearance;
        let mut state = ControlState::default();
        match control {
            Setting(change) if !a.supports(change) => {
                state.disabled = Some(a.label("未找到备用字体", "No alternate font"))
            }
            Account => state.selected = Some(self.account),
            Granted => state.selected = Some(self.granted),
            Busy => state.selected = Some(self.busy),
            Floating => state.selected = Some(self.floating),
            Mute => state.selected = Some(self.muted),
            Submit => {
                state.busy = self.busy.then_some(a.label("处理中", "Busy"));
                state.disabled = if !self.granted {
                    Some(a.label("未授权", "Permission denied"))
                } else if !self.account {
                    Some(a.label("需模拟账号", "Mock sign-in required"))
                } else {
                    None
                };
            }
            _ => {}
        }
        state
    }

    pub fn activate(&mut self, control: Control) -> bool {
        use Control::*;
        if !self.state(control).enabled() {
            return false;
        }
        match control {
            Reset => {
                self.appearance.apply(Change::Reset);
                *self = Self::new(self.appearance);
            }
            Setting(change) => return self.appearance.apply(change),
            Width => self.width = (self.width + 1) % WIDTHS.len(),
            Floating => self.floating = !self.floating,
            Account => self.account = !self.account,
            Granted => self.granted = !self.granted,
            Busy => self.busy = !self.busy,
            Submit => self.submissions = self.submissions.saturating_add(1),
            Mute => self.muted = !self.muted,
            Position => return false,
        }
        true
    }

    /// Buttons get Enter and Space from GPUI's one click handler on key-up.
    pub fn key(&self, focus: Control, key: &str, reverse: bool) -> Option<Key> {
        use Control::*;
        match key {
            "escape" => Some(Key::Close),
            "f6" => {
                let region = (focus.region() + if reverse { 2 } else { 1 }) % 3;
                Some(Key::Focus(
                    [Setting(Change::Theme), Width, Position][region],
                ))
            }
            "tab" => {
                let ordered = Control::all();
                let start = ordered.iter().position(|c| *c == focus)?;
                let n = ordered.len();
                (1..=n)
                    .map(|i| ordered[(start + if reverse { n - i } else { i }) % n])
                    .find(|control| self.state(*control).enabled())
                    .map(Key::Focus)
            }
            _ if focus == Position && !reverse => Some(Key::Position(match key {
                "home" => 0,
                "end" => LENGTH,
                "left" | "down" => self.seconds.saturating_sub(STEP),
                "right" | "up" => (self.seconds + STEP).min(LENGTH),
                _ => return None,
            })),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
