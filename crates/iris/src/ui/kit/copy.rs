//! A copy action owns its short-lived feedback, including when moved in a list.

use std::time::Duration;

#[cfg(any(debug_assertions, feature = "devtools"))]
use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Context, ElementId, Entity, IntoElement, ParentElement, RenderOnce, Styled, Task, Window,
    px,
};
use iris_core::locale::UiLocale;

use super::{Button, IconSize, form::chip_button, icon};
use crate::assets::Icon;
use crate::theme::{SPACE_SM, ThemeTokens};

#[derive(Default)]
struct Feedback {
    // GPUI cancels a task on drop. Replacing the timer restarts the full
    // interval; a failed request or an unmounted element cancels it outright.
    clear: Option<Task<()>>,
}

impl Feedback {
    fn clear_after(delay: Duration, cx: &Context<Self>) -> Task<()> {
        let timer = cx.background_executor().timer(delay);
        cx.spawn(async move |weak, cx| {
            timer.await;
            let _ = weak.update(cx, |state, cx| {
                state.clear = None;
                cx.notify();
            });
        })
    }

    fn finish(&mut self, requested: bool, schedule: impl FnOnce(Duration) -> Task<()>) {
        self.clear = requested.then(|| schedule(Duration::from_secs(2)));
    }

    fn copied(&self) -> bool {
        self.clear.is_some()
    }
}

#[derive(IntoElement)]
pub(in crate::ui) struct CopyButton {
    id: ElementId,
    label: &'static str,
    loc: UiLocale,
    theme: ThemeTokens,
    request: Box<dyn Fn(&mut App) -> bool>,
    toolbar: bool,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe: Option<Rc<Cell<bool>>>,
}

impl CopyButton {
    /// Return true only after issuing the write. GPUI does not report
    /// whether the platform accepted the clipboard item.
    pub(in crate::ui) fn new<V: 'static>(
        id: impl Into<ElementId>,
        label: &'static str,
        loc: UiLocale,
        theme: ThemeTokens,
        model: &Entity<V>,
        request: impl Fn(&mut V, &mut Context<V>) -> bool + 'static,
    ) -> Self {
        let model = model.downgrade();
        Self {
            id: id.into(),
            label,
            loc,
            theme,
            request: Box::new(move |cx| model.update(cx, &request).unwrap_or(false)),
            toolbar: false,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            probe: None,
        }
    }

    /// An icon and a label without a frame, for a row of tools.
    pub(in crate::ui) fn toolbar(mut self) -> Self {
        self.toolbar = true;
        self
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn observe_copied(mut self, probe: Rc<Cell<bool>>) -> Self {
        self.probe = Some(probe);
        self
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| Feedback::default());
        let copied = state.read(cx).copied();
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(probe) = self.probe {
            probe.set(copied);
        }

        // Keep both labels within the same chip, even in wrapping toolbars.
        let done = self.loc.pick("已复制", "Copied");
        let width = |label: &str| {
            let run = window.text_style().to_run(label.len());
            window
                .text_system()
                .layout_line(label, self.theme.text_sm, &[run], None)
                .width
        };
        let min_width = width(self.label).max(width(done)).ceil() + px(2. * (SPACE_SM + 1.));
        let label = if copied { done } else { self.label };
        let weak = state.downgrade();
        let t = self.theme;
        let button = if self.toolbar {
            let glyph = if copied { Icon::Check } else { Icon::Copy };
            Button::ghost(self.id, t)
                .px(px(SPACE_SM))
                .gap(px(6.))
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(icon(glyph, IconSize::Sm, t.text_muted, t))
                .child(label)
        } else {
            chip_button(self.id, label, copied, t).min_w(min_width)
        };
        button.on_click(move |_, _, cx| {
            let Some(state) = weak.upgrade() else { return };
            let requested = (self.request)(cx);
            state.update(cx, |state, cx| {
                state.finish(requested, |delay| Feedback::clear_after(delay, cx));
                cx.notify();
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Feedback, Task};

    #[test]
    fn only_a_completed_request_schedules_feedback_and_each_success_restarts_it() {
        let mut first = Feedback::default();
        let mut other = Feedback::default();
        let mut delays = Vec::new();
        let mut schedule = |delay| {
            delays.push(delay);
            Task::ready(())
        };
        first.finish(false, &mut schedule);
        assert!(!first.copied());
        first.finish(true, &mut schedule);
        assert!(first.copied() && !other.copied());
        first.finish(true, &mut schedule);
        other.finish(true, &mut schedule);
        assert!(first.copied() && other.copied());
        first.finish(false, &mut schedule);
        assert!(!first.copied() && other.copied());
        assert_eq!(delays, [Duration::from_secs(2); 3]);
    }
}
