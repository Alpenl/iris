//! Only local requests enter here. A window without progress ownership
//! still uses the same cut decisions without manufacturing a media ID.
mod edit;
#[cfg(test)]
mod tests;

use super::Desktop;
use crate::{
    progress::folders::{Folder, Snapshot},
    startup::{Mode, file_title},
};
pub(super) use edit::{Choices, Edit, Review};
use gpui::{Context, Global};
use iris_app::{
    Command, LoadId, OpenRequest, Receipt,
    resume::{Activity, FolderClock, FolderSkip, local_parent},
};
use iris_data::ProfileMode;
use std::{
    cell::Cell,
    collections::HashMap,
    rc::{Rc, Weak},
    time::Instant,
};

/// Each load reads SQLite, even when another window is already playing
/// here. A late read or write acknowledgement cannot roll back a newer cut.
#[derive(Default)]
struct Directories(HashMap<Folder, Weak<Cell<Published>>>);
impl Global for Directories {}

#[derive(Clone, Copy)]
struct Published {
    snapshot: Snapshot,
    undo: Option<FolderSkip>,
}

impl Directories {
    fn attach(&mut self, snapshot: Snapshot) -> Rc<Cell<Published>> {
        self.0.retain(|_, slot| slot.strong_count() != 0);
        if let Some(slot) = self.0.get(&snapshot.folder).and_then(Weak::upgrade) {
            if slot.get().snapshot.revision < snapshot.revision {
                slot.set(Published {
                    snapshot,
                    undo: None,
                });
            }
            return slot;
        }
        let slot = Rc::new(Cell::new(Published {
            snapshot,
            undo: None,
        }));
        self.0.insert(snapshot.folder, Rc::downgrade(&slot));
        slot
    }
}

pub(super) struct Binding {
    load: LoadId,
    label: String,
    shared: Rc<Cell<Published>>,
    // A held review must never become another window's undo slot.
    held: Option<Review>,
    saving: bool,
    untracked: Option<Untracked>,
}

struct Untracked {
    clock: FolderClock,
    pending: Vec<Command>,
    automatic: Option<Command>,
}

impl Untracked {
    fn submitted(&mut self, command: Command) {
        if !self.pending.contains(&command) {
            self.pending.push(command);
            self.clock.interrupt();
        }
    }

    /// A manual seek may complete in the same observation as an automatic
    /// command. Neither interval is evidence of crossing the credits.
    fn waiting(&mut self, receipts: &[Receipt]) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        self.pending
            .retain(|command| !receipts.iter().any(|receipt| receipt.command() == *command));
        if self
            .automatic
            .is_some_and(|auto| !self.pending.contains(&auto))
        {
            self.automatic = None;
        }
        self.clock.interrupt();
        true
    }
}

impl Desktop {
    pub(super) fn bind_folder(
        &mut self,
        request: &OpenRequest,
        snapshot: Snapshot,
        tracked_open: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.profile.as_ref() else {
            return;
        };
        if self.mode != Mode::Normal
            || self.reference_mode().preview()
            || self.source_playback.is_some()
            || !self.player.is_current(request.id())
            || Folder::capture(client, ProfileMode::Normal, request) != Some(snapshot.folder)
        {
            return;
        }
        let Some(parent) = local_parent(request) else {
            return;
        };
        let shared = cx.default_global::<Directories>().attach(snapshot);
        let untracked = if tracked_open {
            None
        } else {
            let Some(mut clock) = FolderClock::open(
                &self.player,
                ProfileMode::Normal,
                request,
                shared.get().snapshot.rule,
            ) else {
                return;
            };
            if let (Some(track), Some(target)) = (&self.tracking, self.current_progress()) {
                track.protect_opening(&self.player, target, &mut clock);
            }
            Some(Untracked {
                clock,
                pending: vec![],
                automatic: None,
            })
        };
        self.skip = Some(Binding {
            load: request.id(),
            label: file_title(parent),
            shared,
            held: None,
            saving: false,
            untracked,
        });
    }

    fn current_folder(&self) -> Option<&Binding> {
        let binding = self.skip.as_ref()?;
        (self.mode == Mode::Normal
            && !self.reference_mode().preview()
            && self.source_playback.is_none()
            && binding
                .shared
                .get()
                .snapshot
                .folder
                .owns(self.profile.as_ref()?)
            && self.command_owner() == Some(binding.load))
        .then_some(binding)
    }

    pub(super) fn submitted_folder(&mut self, command: Command) {
        if self
            .current_folder()
            .is_some_and(|binding| binding.load == command.id())
            && let Some(untracked) = self
                .skip
                .as_mut()
                .and_then(|binding| binding.untracked.as_mut())
        {
            untracked.submitted(command);
        }
    }

    /// True interrupts progress sampling during a skip by an automatically
    /// advanced window that may since have received explicit user controls.
    pub(super) fn observe_folder(
        &mut self,
        receipts: &[Receipt],
        activity: Activity,
        now: Instant,
    ) -> bool {
        let Some(binding) = self.current_folder() else {
            return false;
        };
        let rule = binding.shared.get().snapshot.rule;
        let Some(untracked) = self
            .skip
            .as_mut()
            .and_then(|binding| binding.untracked.as_mut())
        else {
            if let Some(tracking) = &mut self.tracking {
                // The media worker publishes its first ready update after a
                // decoded frame or confirmed audio-only presentation. Audio
                // in the very same directory must still resume normally.
                let state = self.player.state();
                tracking.update_folder(if !state.can_step_frames && state.audio.is_some() {
                    FolderSkip::default()
                } else {
                    rule
                });
            }
            return false;
        };
        let automatic = untracked.automatic.is_some();
        if untracked.waiting(receipts) {
            return automatic;
        }
        untracked.clock.update_folder(rule);
        let Some(action) = untracked.clock.observe(&self.player, activity, now) else {
            return false;
        };
        let Some(media) = &self.media else {
            return false;
        };
        let accepted = self.player.submit(action, |command| {
            if media.send(command).is_err() {
                return false;
            }
            untracked.automatic = Some(command);
            untracked.pending.push(command);
            true
        });
        if !accepted {
            untracked.clock.interrupt();
        }
        accepted
    }
}
