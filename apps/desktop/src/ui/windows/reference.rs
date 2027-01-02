//! A reference uses the existing peer lifecycle. Never copy the parent's
//! current file, pending chooser, queue, progress token or media handle.
mod mode;

use super::{Desktop, Windows};
use crate::{startup::Mode, ui::kit::Appearance};
use gpui::{Context, EntityId, Window};
use iris_app::{LoadId, Phase, Receipt};
pub(in crate::ui) use mode::ReferenceMode;

#[derive(Clone, Copy)]
pub(in crate::ui) struct Reference {
    source: EntityId,
    mode: ReferenceMode,
}

impl Reference {
    pub(in crate::ui) fn indicator(self, appearance: Appearance) -> &'static str {
        match self.mode {
            ReferenceMode::Play => appearance.label("参考窗", "Reference"),
            ReferenceMode::Preview => appearance.label("静音预览", "Silent preview"),
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn reference_mode(&self) -> ReferenceMode {
        self.reference.map_or(ReferenceMode::Play, |r| r.mode)
    }

    pub(in crate::ui) fn confirm_reference(&mut self, id: LoadId, receipts: &[Receipt]) -> bool {
        self.player.is_current(id)
            && self
                .reference
                .as_mut()
                .is_some_and(|r| r.mode.confirm(id, receipts))
    }

    pub(in crate::ui) fn can_open_reference(&self) -> bool {
        self.reference.is_none()
            && self.mode == Mode::Normal
            && self.player.phase() != Phase::Closed
            && !self.choosing
    }

    fn reference_scope(&self) -> Option<(u64, u64)> {
        self.profile
            .as_ref()
            .map(|client| (client.profile_id(), client.session_id()))
    }

    pub(in crate::ui) fn open_preset_reference(
        &mut self,
        choice: crate::ui::workspaces::PresetReference,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::ui::workspaces::PresetReference;
        let mode = match choice {
            PresetReference::Play => ReferenceMode::Play,
            PresetReference::Preview => ReferenceMode::Preview,
            PresetReference::Hidden => return false,
        };
        self.new_reference(mode, window, cx)
    }

    pub(in crate::ui) fn new_reference(
        &mut self,
        mode: ReferenceMode,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_open_reference() {
            return false;
        }
        let source = cx.entity_id();
        let id = window.window_handle().window_id();
        let scope = self.reference_scope();
        self.open_peer(Mode::Normal, window, cx, move |root, window, cx| {
            // Window creation is asynchronous. Recheck both the entity and
            // the profile session before letting this child accept input.
            let live = cx.global::<Windows>().owners.get(&id).is_some_and(|owner| {
                if owner.entity_id() != source {
                    return false;
                }
                let parent = owner.read(cx);
                parent.reference.is_none()
                    && parent.mode == Mode::Normal
                    && parent.player.phase() != Phase::Closed
                    && parent.reference_scope() == scope
            });
            root.update(cx, |view, cx| {
                view.reference = Some(Reference { source, mode });
                // Cancel and clear any recent-items query/decode that may have
                // started before `initialize` marked this child as a reference.
                view.clear_recent_items(cx);
                if !live || view.reference_scope() != scope {
                    view.request_close(window, cx);
                    return;
                }
                if mode.preview() {
                    // Inspection of the same file must not take over its
                    // preferred resume point. No path lookup is needed.
                    view.history = None;
                }
                // Run the existing picker on the child's own input revision.
                // Cancel leaves an empty reference available for a file drop.
                cx.defer_in(window, |view, window, cx| view.choose(false, window, cx));
            });
        })
    }

    pub(in crate::ui) fn close_references(&self, cx: &mut Context<Self>) {
        if self.reference.is_some() || self.mode != Mode::Normal {
            return;
        }
        let Some(windows) = cx.try_global::<Windows>().filter(|w| !w.quitting) else {
            return;
        };
        let source = cx.entity_id();
        let children: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|handle| handle.downcast::<Self>())
            .filter(|handle| {
                windows
                    .owners
                    .get(&handle.window_id())
                    .is_some_and(|owner| {
                        owner.entity_id() != source
                            && owner.read(cx).reference.is_some_and(|r| r.source == source)
                    })
            })
            .collect();
        for child in children {
            let _ = child.update(cx, Self::request_close);
        }
    }
}
