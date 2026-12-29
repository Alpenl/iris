//! A preview is an opening intent, distinct from the normal player's mute
//! switch. A muted regular player still participates in media key routing.
use iris_app::{Action, LoadId, Receipt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ReferenceMode {
    Play,
    Preview,
}

impl ReferenceMode {
    pub(in crate::ui) fn preview(self) -> bool {
        self == Self::Preview
    }

    /// A positive volume command also clears mute in the media worker.
    /// Local inspection, including pause and seek, remains a silent preview.
    pub(in crate::ui) fn claims(self, action: Action) -> bool {
        !self.preview() || matches!(action, Action::Mute(false) | Action::Volume(1..))
    }

    /// Do not promote on send. A refusal, another file's response, or an
    /// automatic replay must leave subsequent files muted as well.
    pub(in crate::ui) fn confirm(&mut self, id: LoadId, receipts: &[Receipt]) -> bool {
        if self.preview()
            && receipts.iter().any(|receipt| {
                matches!(receipt, Receipt::Applied(command)
                    if command.id() == id && self.claims(command.action()))
            })
        {
            *self = Self::Play;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests;
