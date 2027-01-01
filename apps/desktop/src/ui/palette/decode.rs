//! Video choices stay in the settings palette, including its search field,
//! history and stable row handles. Disabled rows are readable but inert.
use super::{Desktop, Item, Page, Palette, Position, navigate};
use crate::ui::{
    kit::{self, ControlState},
    video::{self, DecodeChoice},
};
use gpui::{Context, FocusHandle, Window};
use iris_app::{Action, LoadId, Phase, Receipt, shortcuts::Content};

#[cfg(test)]
mod tests;

fn move_among(indices: &[usize], at: Position, key: &str, shift: bool) -> Option<Position> {
    let current = match at {
        Position::Row(index) => indices
            .iter()
            .position(|&i| i == index)
            .map_or(Position::Search, Position::Row),
        other => other,
    };
    match navigate(current, indices.len(), key, shift)? {
        Position::Row(index) => indices.get(index).copied().map(Position::Row),
        other => Some(other),
    }
}

impl Desktop {
    pub(super) fn video_owner(&self, page: Page) -> Option<LoadId> {
        let panel = self.palette.as_ref()?;
        if panel.page != page
            || panel.nav.target.content != Content::Video
            || panel.prompt.is_some()
            || !panel.matches(self)
            || !matches!(self.player.phase(), Phase::Playing | Phase::Paused)
        {
            return None;
        }
        panel.nav.target.owner
    }

    fn decode_control(&self, choice: DecodeChoice) -> ControlState {
        self.decoding.control(
            self.video_owner(Page::Decode),
            self.player.state(),
            choice,
            self.appearance,
        )
    }

    pub(super) fn decode_row(&self, choice: DecodeChoice) -> kit::Row {
        let state = self.decode_control(choice);
        let a = self.appearance;
        let hint = if state.selected == Some(true) {
            a.label("已选", "Selected")
        } else {
            ""
        };
        kit::Row {
            id: choice.id().into(),
            name: choice.name(a).into(),
            hint: hint.into(),
            state,
        }
    }

    pub(super) fn decode_tip(&self) -> String {
        let a = self.appearance;
        let note = a.label(
            "仅对当前视频生效。去隔行显示播放器确认的设置。",
            "This video only. Deinterlace shows the confirmed setting.",
        );
        let state = self.player.state();
        if let Some(owner) = self.video_owner(Page::Decode)
            && self.decoding.show_decoder_in_tip(owner, state)
        {
            return format!("{} · {note}", video::actual(state, a));
        }
        note.into()
    }

    pub(super) fn video_status(&self, panel: &Palette) -> Option<&'static str> {
        if panel.page == Page::Color {
            return self.colors.status(self.color_target(), self.appearance);
        }
        if panel.page != Page::Decode {
            return None;
        }
        let a = self.appearance;
        Some(match self.video_owner(Page::Decode) {
            Some(owner) => self.decoding.status(owner, self.player.state(), a),
            None => a.label(
                "请在视频播放或暂停时调整。",
                "Adjust during playback or pause.",
            ),
        })
    }

    fn row_enabled(&self, item: Item) -> bool {
        match item {
            Item::Decode(choice) => self.decode_control(choice).enabled(),
            Item::Color(choice) => self.color_control(choice).enabled(),
            _ => true,
        }
    }

    pub(super) fn first_row(&self, panel: &Palette) -> Option<usize> {
        panel
            .rows
            .iter()
            .position(|row| self.row_enabled(row.result.item))
    }

    pub(super) fn palette_move(
        &self,
        panel: &Palette,
        at: Position,
        key: &str,
        shift: bool,
    ) -> Option<Position> {
        if !matches!(panel.page, Page::Decode | Page::Color) {
            return navigate(at, panel.rows.len(), key, shift);
        }
        let enabled: Vec<_> = panel
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| self.row_enabled(row.result.item).then_some(i))
            .collect();
        move_among(&enabled, at, key, shift)
    }

    pub(in crate::ui) fn permits_decode(&self, action: Action) -> bool {
        DecodeChoice::from_action(action).is_some_and(|choice| {
            let state = self.decode_control(choice);
            state.enabled() && state.selected == Some(false)
        })
    }

    pub(super) fn select_decode(
        &mut self,
        choice: DecodeChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.video_owner(Page::Decode) else {
            return;
        };
        if !self.permits_decode(choice.action()) {
            return;
        }
        self.perform(choice.action(), cx);
        if !self.decoding.pending(owner) {
            self.decoding.not_queued(owner);
        } else {
            self.wait_for_video(window, cx);
        }
        cx.notify();
    }

    pub(super) fn wait_for_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.palette.as_mut()
            && let Some(row) = panel.rows.iter().find(|r| r.focus.is_focused(window))
        {
            // Busy rows have no GPUI focus target. Track the item identity so
            // filtering or remounting rows while busy still restores focus cleanly.
            panel.video_resume = Some(row.result.item);
            window.focus(&panel.back, cx);
        }
    }

    pub(in crate::ui) fn observe_video_controls(
        &mut self,
        owner: LoadId,
        receipts: &[Receipt],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.decoding.observe(owner, self.player.state(), receipts);
        self.colors.observe(owner, self.player.state(), receipts);
        let Some(panel) = self.palette.as_mut() else {
            return;
        };
        let pending = match panel.page {
            Page::Decode => self.decoding.pending(owner),
            Page::Color => self.colors.pending(owner),
            _ => return,
        };
        if !panel.back.is_focused(window) {
            panel.video_resume = None;
        }
        if pending {
            return;
        }
        let resume = panel.video_resume.take();
        if let Some(focus) = self.video_focus(window, resume) {
            window.focus(&focus, cx);
        }
    }

    fn video_focus(&self, window: &Window, resume: Option<Item>) -> Option<FocusHandle> {
        let panel = self.palette.as_ref()?;
        for row in &panel.rows {
            if row.focus.is_focused(window) && !self.row_enabled(row.result.item) {
                return Some(panel.back.clone());
            }
            if Some(row.result.item) == resume && self.row_enabled(row.result.item) {
                return Some(row.focus.clone());
            }
        }
        None
    }
}
