//! These are choices for one live player. The menu always reads the worker's
//! latest State, never the requested value of an in-flight command.
use crate::ui::kit::{Appearance, ControlState};
use iris_app::{Action, Command, DeinterlaceMode, Hwdec, LoadId, Receipt, State};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum DecodeChoice {
    Hardware(Hwdec),
    Deinterlace(DeinterlaceMode),
}

impl DecodeChoice {
    pub(in crate::ui) const ALL: [Self; 5] = [
        Self::Hardware(Hwdec::AutoSafe),
        Self::Hardware(Hwdec::Off),
        Self::Deinterlace(DeinterlaceMode::Auto),
        Self::Deinterlace(DeinterlaceMode::Yes),
        Self::Deinterlace(DeinterlaceMode::No),
    ];

    fn meta(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Hardware(Hwdec::AutoSafe) => (
                "hwdec-auto",
                "硬件解码 · 自动",
                "Hardware decoding · Auto",
                "hardware decoding auto hwdec 硬解",
            ),
            Self::Hardware(Hwdec::Off) => (
                "hwdec-off",
                "软件解码",
                "Software decoding",
                "software decoding hwdec off 软解",
            ),
            Self::Deinterlace(DeinterlaceMode::Auto) => (
                "deinterlace-auto",
                "去隔行 · 自动",
                "Deinterlace · Auto",
                "deinterlace auto 反交错",
            ),
            Self::Deinterlace(DeinterlaceMode::Yes) => (
                "deinterlace-on",
                "去隔行 · 开启",
                "Deinterlace · On",
                "deinterlace on yes 反交错",
            ),
            Self::Deinterlace(DeinterlaceMode::No) => (
                "deinterlace-off",
                "去隔行 · 关闭",
                "Deinterlace · Off",
                "deinterlace off no 反交错",
            ),
        }
    }

    pub(in crate::ui) fn id(self) -> &'static str {
        self.meta().0
    }
    pub(in crate::ui) fn name(self, a: Appearance) -> &'static str {
        let (_, zh, en, _) = self.meta();
        a.label(zh, en)
    }
    pub(in crate::ui) fn keywords(self) -> &'static str {
        self.meta().3
    }
    pub(in crate::ui) fn action(self) -> Action {
        match self {
            Self::Hardware(value) => Action::Hwdec(value),
            Self::Deinterlace(value) => Action::Deinterlace(value),
        }
    }

    pub(in crate::ui) fn from_action(action: Action) -> Option<Self> {
        match action {
            Action::Hwdec(value) => Some(Self::Hardware(value)),
            Action::Deinterlace(value) => Some(Self::Deinterlace(value)),
            _ => None,
        }
    }

    fn selected(self, state: State) -> Option<bool> {
        match self {
            Self::Hardware(request) => state.hwdec.map(|mode| mode == request),
            Self::Deinterlace(request) => state.deinterlace.map(|mode| mode == request),
        }
    }
}

#[derive(Clone, Copy)]
enum Issue {
    NotQueued,
    Changed,
    Hardware,
    Deinterlace,
}

#[derive(Default)]
pub(in crate::ui) struct Decoding {
    apply_default: bool,
    pending: Option<Command>,
    issue: Option<(LoadId, Issue)>,
}

pub(in crate::ui) fn video_ready(state: State) -> bool {
    state.can_step_frames && !state.still_image && !state.ended
}

impl Decoding {
    pub(in crate::ui) fn for_load(software_resume: bool) -> Self {
        // A recovery ticket is an explicit choice for this whole load, even
        // if hwdec is first observed after the paused frame has arrived.
        Self {
            apply_default: !software_resume,
            ..Self::default()
        }
    }

    pub(in crate::ui) fn initial(&mut self, state: State, hardware: bool) -> Option<Action> {
        if !self.apply_default || !video_ready(state) {
            return None;
        }
        let current = state.hwdec?;
        self.apply_default = false;
        let desired = if hardware {
            Hwdec::AutoSafe
        } else {
            Hwdec::Off
        };
        (current != desired).then_some(Action::Hwdec(desired))
    }

    pub(in crate::ui) fn submitted(&mut self, command: Command) {
        if DecodeChoice::from_action(command.action()).is_some() {
            if matches!(command.action(), Action::Hwdec(_)) {
                self.apply_default = false;
            }
            self.pending = Some(command);
            self.issue = None;
        }
    }

    pub(in crate::ui) fn pending(&self, owner: LoadId) -> bool {
        self.pending.is_some_and(|c| c.id() == owner)
    }

    pub(in crate::ui) fn not_queued(&mut self, owner: LoadId) {
        self.issue = Some((owner, Issue::NotQueued));
    }

    pub(in crate::ui) fn observe(&mut self, owner: LoadId, state: State, receipts: &[Receipt]) {
        let Some(pending) = self.pending.filter(|c| c.id() == owner) else {
            return;
        };
        let Some(receipt) = receipts.iter().find(|r| r.command() == pending) else {
            return;
        };
        self.pending = None;
        let Some(choice) = DecodeChoice::from_action(pending.action()) else {
            return;
        };
        // An acknowledgement may arrive with a newer state. Do not claim
        // success if the setting has already changed or disappeared.
        let issue = match receipt {
            Receipt::Applied(_) if choice.selected(state) == Some(true) => return,
            Receipt::Applied(_) => Issue::Changed,
            Receipt::Rejected(_) => match choice {
                DecodeChoice::Hardware(_) => Issue::Hardware,
                DecodeChoice::Deinterlace(_) => Issue::Deinterlace,
            },
        };
        self.issue = Some((owner, issue));
    }

    pub(in crate::ui) fn control(
        &self,
        owner: Option<LoadId>,
        state: State,
        choice: DecodeChoice,
        a: Appearance,
    ) -> ControlState {
        let valid = owner.is_some() && video_ready(state);
        let selected = choice.selected(state).filter(|_| valid);
        let disabled = if !valid {
            Some(a.label("需要播放中的视频", "Open a playable video"))
        } else if selected.is_none() {
            Some(a.label("当前视频不可用", "Unavailable for this video"))
        } else {
            None
        };
        let busy = owner
            .filter(|id| disabled.is_none() && self.pending(*id))
            .map(|_| a.label("等待播放器确认", "Waiting for player"));
        ControlState {
            selected,
            disabled,
            busy,
        }
    }

    // Keep the actual decoder visible in the page tip while the status
    // line is occupied by this load's pending command or error.
    pub(in crate::ui) fn show_decoder_in_tip(&self, owner: LoadId, state: State) -> bool {
        video_ready(state) && (self.pending(owner) || self.issue.is_some_and(|(id, _)| id == owner))
    }

    pub(in crate::ui) fn status(&self, owner: LoadId, state: State, a: Appearance) -> &'static str {
        if !video_ready(state) {
            return a.label(
                "请在视频播放或暂停时调整。",
                "Adjust during playback or pause.",
            );
        }
        if self.pending(owner) {
            return a.label("正在确认视频设置…", "Checking video settings…");
        }
        if let Some((_, issue)) = self.issue.filter(|(id, _)| *id == owner) {
            return match issue {
                Issue::NotQueued => a.label(
                    "设置未提交，请重试。",
                    "Could not send the change. Try again.",
                ),
                Issue::Changed => a.label(
                    "更改未确认，请检查当前选择。",
                    "Change unconfirmed. Check the current selection.",
                ),
                Issue::Hardware => a.label(
                    "未能确认解码设置，请查看实际解码方式。",
                    "Decoder change unconfirmed. Check the active decoder.",
                ),
                Issue::Deinterlace => a.label(
                    "未能确认去隔行设置，请尝试其他选项。",
                    "Deinterlace change unconfirmed. Try another mode.",
                ),
            };
        }
        actual(state, a)
    }
}

/// The setting identifies a policy. Only the runtime observation identifies
/// the active decoder. Auto deinterlacing does not prove a field was filtered.
pub(in crate::ui) fn actual(state: State, a: Appearance) -> &'static str {
    match (state.hwdec, state.hwdec_active) {
        (_, None) => a.label("实际解码方式尚未确认", "Active decoder unconfirmed"),
        (Some(Hwdec::Off), Some(true)) => a.label(
            "已选软件，硬件解码仍在使用",
            "Software selected. Hardware still active",
        ),
        (_, Some(true)) => a.label("正在使用硬件解码", "Hardware decoding active"),
        (Some(Hwdec::AutoSafe), Some(false)) => {
            a.label("自动模式已回退到软件解码", "Auto mode · Software fallback")
        }
        (_, Some(false)) => a.label("正在使用软件解码", "Software decoding active"),
    }
}
