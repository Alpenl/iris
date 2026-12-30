//! Media-stage gestures are window-local preferences. Import and the picker
//! share the same short list of actions. No command ID from a file is run.
use super::{Bindings, Command, Content, Error, Host, Keymap, Preview};

macro_rules! choices {
    ($name:ident { $($variant:ident, $id:literal, $zh:literal, $en:literal;)+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const fn id(self) -> &'static str { match self { $(Self::$variant => $id),+ } }
            pub fn from_id(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$variant),)+ _ => None }
            }
            pub const fn zh(self) -> &'static str { match self { $(Self::$variant => $zh),+ } }
            pub const fn en(self) -> &'static str { match self { $(Self::$variant => $en),+ } }
        }
    }
}

choices! { Gesture {
    Middle, "middle_click", "鼠标中键", "Middle click";
    SideButtons, "side_buttons", "鼠标侧键", "Mouse back and forward buttons";
    Wheel, "video_wheel", "鼠标滚轮", "Mouse wheel";
    ControlWheel, "ctrl_wheel", "Ctrl / ⌘ + 滚轮", "Ctrl / Cmd + wheel";
    ShiftWheel, "shift_wheel", "Shift + 滚轮", "Shift + wheel";
    Click, "single_click_pause", "单击画面", "Single click";
    DoubleClick, "video_double_click", "双击画面", "Double click";
}}

choices! { GestureAction {
    Pause, "toggle_playback", "播放或暂停", "Play or pause";
    Fullscreen, "toggle_fullscreen", "切换全屏", "Toggle fullscreen";
    Mute, "toggle_mute", "切换静音", "Toggle mute";
    Palette, "open_palette", "打开命令面板", "Open command palette";
    Media, "media_prev_next", "上一个或下一个媒体", "Previous or next media";
    Seek, "seek", "快退或快进", "Seek backward or forward";
    Volume, "volume", "调节音量", "Adjust volume";
    Zoom, "zoom", "缩放画面", "Zoom video";
    Speed, "speed", "调节播放速度", "Adjust playback speed";
}}

impl Host {
    /// Use the same host identity as the keyboard map. Never bind the OS
    /// launcher key, or combine two independent wheel gestures.
    pub fn wheel_gesture(self, control: bool, platform: bool, shift: bool) -> Option<Gesture> {
        match (control, platform, shift) {
            (false, false, false) => Some(Gesture::Wheel),
            (false, false, true) => Some(Gesture::ShiftWheel),
            (true, false, false) => Some(Gesture::ControlWheel),
            (false, true, false) if self == Self::Mac => Some(Gesture::ControlWheel),
            _ => None,
        }
    }
}

impl Gesture {
    pub fn choices(self, content: Content) -> &'static [GestureAction] {
        use Content::*;
        use GestureAction::*;
        match (content, self) {
            (Video | Audio, Self::Middle | Self::DoubleClick) => {
                &[Pause, Fullscreen, Mute, Palette]
            }
            (Video | Audio, Self::Click) => &[Pause],
            (Video | Audio, Self::SideButtons) => &[Media, Seek, Volume],
            (Video, Self::ControlWheel) => &[Zoom, Volume, Seek, Speed],
            (Video | Audio, Self::Wheel | Self::ControlWheel | Self::ShiftWheel) => {
                &[Volume, Seek, Speed]
            }
            (Image, Self::Middle) => &[Fullscreen, Palette],
            (Image, Self::SideButtons) => &[Media],
            _ => &[],
        }
    }
}

impl Default for Bindings {
    fn default() -> Self {
        use Content::*;
        use Gesture::*;
        use GestureAction::*;
        let mut gestures = std::collections::BTreeMap::new();
        for scope in [Video, Audio] {
            for (slot, action) in [
                (Click, Pause),
                (DoubleClick, Fullscreen),
                (Middle, Fullscreen),
                (SideButtons, Media),
                (Wheel, Volume),
                (ShiftWheel, Seek),
            ] {
                gestures.insert((scope, slot), action);
            }
        }
        gestures.insert((Video, ControlWheel), Zoom);
        gestures.insert((Image, SideButtons), Media);
        Self {
            scheme: Default::default(),
            overrides: Default::default(),
            extra_bindings: Default::default(),
            gestures,
        }
    }
}

impl GestureAction {
    /// Forward side button or upward wheel motion selects the positive step.
    pub fn command(self, positive: bool) -> Command {
        use Command::*;
        match self {
            Self::Pause => TogglePause,
            Self::Fullscreen => ToggleFullscreen,
            Self::Mute => ToggleMute,
            Self::Palette => OpenPalette,
            Self::Media if positive => OpenNext,
            Self::Media => OpenPrev,
            Self::Seek if positive => SeekForward,
            Self::Seek => SeekBack,
            Self::Volume if positive => VolumeUp,
            Self::Volume => VolumeDown,
            Self::Zoom if positive => ZoomIn,
            Self::Zoom => ZoomOut,
            Self::Speed if positive => SpeedUp,
            Self::Speed => SpeedDown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureChange {
    pub content: Content,
    pub gesture: Gesture,
    pub before: Option<GestureAction>,
    pub after: Option<GestureAction>,
    pub conflict: bool,
}

impl Bindings {
    pub(super) fn validate_gestures(&self) -> Result<(), Error> {
        for (&(scope, gesture), action) in &self.gestures {
            if !gesture.choices(scope).contains(action) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}

impl Keymap {
    pub fn gesture(&self, content: Content, gesture: Gesture) -> Option<GestureAction> {
        self.source.gestures.get(&(content, gesture)).copied()
    }

    pub fn edit_gesture(
        &self,
        content: Content,
        gesture: Gesture,
        action: Option<GestureAction>,
    ) -> Result<Preview, Error> {
        let choices = gesture.choices(content);
        if choices.is_empty() || action.is_some_and(|a| !choices.contains(&a)) {
            return Err(Error::Unavailable);
        }
        let mut next = self.clone();
        if let Some(action) = action {
            next.source.gestures.insert((content, gesture), action);
        } else {
            next.source.gestures.remove(&(content, gesture));
        }
        Ok(self.preview(next, false))
    }

    pub(super) fn gesture_changes(&self, next: &Self) -> Vec<GestureChange> {
        let mut changes = Vec::new();
        for content in Content::ALL {
            for &gesture in Gesture::ALL {
                let before = self.gesture(content, gesture);
                let after = next.gesture(content, gesture);
                if before != after {
                    changes.push(GestureChange {
                        content,
                        gesture,
                        before,
                        after,
                        conflict: before.is_some() && after.is_some(),
                    });
                }
            }
        }
        changes
    }
}

#[cfg(test)]
mod tests;
