//! All four values belong to one observed video track. Only a matching
//! command receipt and the requested readback can extend the edit history.
use super::decode::video_ready;
use crate::ui::kit::{Appearance, ControlState};
use iris_app::{Action, Command, LoadId, Receipt, State, VideoAdjustments};

mod choice;
#[cfg(test)]
mod tests;
pub(in crate::ui) use choice::{Axis, Choice};

const HISTORY: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) struct Target {
    owner: LoadId,
    pub(in crate::ui) values: VideoAdjustments,
}

struct Pending {
    target: Target,
    choice: Choice,
    requested: VideoAdjustments,
    command: Option<Command>,
}

#[derive(Clone, Copy)]
enum Issue {
    NotSent,
    Unconfirmed,
}

#[derive(Default)]
pub(in crate::ui) struct Colors {
    owner: Option<LoadId>,
    confirmed: Option<VideoAdjustments>,
    undo: Vec<VideoAdjustments>,
    redo: Vec<VideoAdjustments>,
    pending: Option<Pending>,
    issue: Option<Issue>,
}

fn readback(state: State) -> Option<VideoAdjustments> {
    let values = state.video_adjustments?;
    (video_ready(state)
        && values.revision != 0
        && Axis::ALL
            .into_iter()
            .all(|axis| (-100..=100).contains(&axis.value(values))))
    .then_some(values)
}

impl Colors {
    pub(in crate::ui) fn new(owner: LoadId) -> Self {
        Self {
            owner: Some(owner),
            ..Self::default()
        }
    }

    pub(in crate::ui) fn target(&self, owner: Option<LoadId>, state: State) -> Option<Target> {
        let target = Target {
            owner: owner?,
            values: readback(state)?,
        };
        self.current(target).then_some(target)
    }

    fn current(&self, target: Target) -> bool {
        self.owner == Some(target.owner) && self.confirmed == Some(target.values)
    }

    pub(in crate::ui) fn control(
        &self,
        target: Option<Target>,
        choice: Choice,
        a: Appearance,
    ) -> ControlState {
        let target = target.filter(|target| self.current(*target));
        let disabled = match target {
            None => Some(a.label(
                "需要可调色的原生视频输出",
                "Requires native video output with color controls",
            )),
            Some(_) if choice == Choice::Undo && self.undo.is_empty() => {
                Some(a.label("没有可撤销的调整", "Nothing to undo"))
            }
            Some(_) if choice == Choice::Redo && self.redo.is_empty() => {
                Some(a.label("没有可重做的调整", "Nothing to redo"))
            }
            Some(t) if choice == Choice::Reset && t.values == neutral(t.values) => {
                Some(a.label("已是默认值", "Already at defaults"))
            }
            _ => None,
        };
        ControlState {
            disabled,
            busy: target
                .filter(|t| self.pending(t.owner))
                .map(|_| a.label("等待画面确认", "Waiting for video")),
            selected: None,
        }
    }

    pub(in crate::ui) fn status(
        &self,
        target: Option<Target>,
        a: Appearance,
    ) -> Option<&'static str> {
        let Some(target) = target else {
            return Some(a.label(
                "当前输出无法确认色彩值。软件输出不支持调色。",
                "Color values unavailable. Software output does not support adjustment.",
            ));
        };
        if self.pending(target.owner) {
            return Some(a.label(
                "正在确认调整，仍显示上次确认的数值。",
                "Checking the change. Showing the last confirmed values.",
            ));
        }
        self.issue.map(|issue| match issue {
            Issue::NotSent => a.label(
                "未能提交调整，请重试。",
                "Could not send the adjustment. Try again.",
            ),
            Issue::Unconfirmed => a.label(
                "调整未确认，请核对当前数值。",
                "Adjustment not confirmed. Check the current values.",
            ),
        })
    }

    pub(in crate::ui) fn request(
        &mut self,
        target: Target,
        choice: Choice,
        value: Option<i8>,
    ) -> Option<Action> {
        if !self.current(target) || self.pending.is_some() {
            return None;
        }
        let requested = match (choice, value) {
            (Choice::Slider(axis), Some(value)) => axis.replace(target.values, value),
            (Choice::Reset, None) => neutral(target.values),
            (Choice::Undo, None) => *self.undo.last()?,
            (Choice::Redo, None) => *self.redo.last()?,
            _ => return None,
        };
        if !target.values.permits(requested) {
            return None;
        }
        self.pending = Some(Pending {
            target,
            choice,
            requested,
            command: None,
        });
        self.issue = None;
        Some(Action::VideoAdjust(requested))
    }

    pub(in crate::ui) fn permits(&self, target: Target, action: Action) -> bool {
        self.pending.as_ref().is_some_and(|request| {
            request.target == target
                && request.command.is_none()
                && action == Action::VideoAdjust(request.requested)
        })
    }

    pub(in crate::ui) fn submitted(&mut self, command: Command) {
        if let Some(request) = &mut self.pending
            && request.command.is_none()
            && command.id() == request.target.owner
            && command.action() == Action::VideoAdjust(request.requested)
        {
            request.command = Some(command);
        }
    }

    // perform() synchronously tells us which command entered the queue.
    pub(in crate::ui) fn sent(&mut self) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.command.is_some())
        {
            return true;
        }
        self.pending = None;
        self.issue = Some(Issue::NotSent);
        false
    }

    pub(in crate::ui) fn pending(&self, owner: LoadId) -> bool {
        self.owner == Some(owner) && self.pending.is_some()
    }

    pub(in crate::ui) fn observe(&mut self, owner: LoadId, state: State, receipts: &[Receipt]) {
        if self.owner != Some(owner) {
            return;
        }
        let current = readback(state);
        let previous = std::mem::replace(&mut self.confirmed, current);
        if previous.map(|v| v.revision) != current.map(|v| v.revision) {
            self.pending = None;
            self.issue = None;
            self.undo.clear();
            self.redo.clear();
            return;
        }
        let received = self
            .pending
            .as_ref()
            .and_then(|pending| pending.command)
            .and_then(|command| receipts.iter().find(|receipt| receipt.command() == command));
        if received.is_none() && previous == current {
            return;
        }
        if let Some(request) = self.pending.take() {
            if matches!(received, Some(Receipt::Applied(_))) && current == Some(request.requested) {
                self.commit(request);
                return;
            }
            self.issue = Some(Issue::Unconfirmed);
        } else {
            self.issue = None;
        }
        // An external change, even on the same track, invalidates both
        // directions. Undo must not overwrite values we never committed.
        if previous != current {
            self.undo.clear();
            self.redo.clear();
        }
    }

    fn commit(&mut self, request: Pending) {
        let previous = request.target.values;
        match request.choice {
            Choice::Undo => {
                self.undo.pop();
                self.redo.push(previous);
            }
            Choice::Redo => {
                self.redo.pop();
                self.undo.push(previous);
            }
            Choice::Slider(_) | Choice::Reset => {
                self.redo.clear();
                if self.undo.len() == HISTORY {
                    self.undo.remove(0);
                }
                self.undo.push(previous);
            }
        }
    }
}

fn neutral(values: VideoAdjustments) -> VideoAdjustments {
    VideoAdjustments {
        revision: values.revision,
        ..Default::default()
    }
}
