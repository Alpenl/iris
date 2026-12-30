//! Only a completed, verified route is remembered. Neither menu tokens
//! nor a pending choice may be reused on the next load.
mod menu;
mod model;
#[cfg(feature = "devtools")]
mod probe;
#[cfg(test)]
mod tests;

use super::{
    Desktop,
    kit::{Appearance, command_button},
};
use gpui::{
    Context, FocusHandle, KeyDownEvent, Role, ScrollHandle, Window, div, prelude::*, px, relative,
    rgb, rgba,
};
use iris_app::{
    Command, LoadId, Phase, Receipt,
    audio_output::{OutputSnapshot, OutputStatus},
};
use menu::Row;
use model::{Item, Model, Page};
use std::rc::Rc;

pub(super) struct OutputPanel {
    pub(super) settings: FocusHandle,
    model: Model,
    dialog: Option<Dialog>,
    #[cfg(feature = "devtools")]
    probe: Option<probe::Probe>,
}

impl OutputPanel {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            settings: cx.focus_handle().tab_index(6).tab_stop(true),
            model: Model::default(),
            dialog: None,
            #[cfg(feature = "devtools")]
            probe: None,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn submitted(&mut self, command: Command) {
        #[cfg(feature = "devtools")]
        if let Some(probe) = &mut self.probe {
            probe.submitted(command, &self.model.snapshot);
        }
        self.model.submitted(command);
    }
}

struct Control {
    item: Item,
    focus: FocusHandle,
    row: Option<usize>,
}

struct Dialog {
    owner: LoadId,
    prior: FocusHandle,
    page: Page,
    scroll: ScrollHandle,
    controls: Vec<Control>,
    rows: Vec<Row>,
    generation: Rc<()>,
    // A stepper may temporarily leave the accessibility tree while a
    // native write is pending. Do not steal focus back after navigation.
    resume: Option<Item>,
}

impl Dialog {
    fn focused(&self, window: &Window) -> Option<usize> {
        self.controls
            .iter()
            .position(|c| c.focus.is_focused(window))
    }

    fn focus(&self, index: usize, window: &mut Window, cx: &mut Context<Desktop>) {
        let control = &self.controls[index];
        if let Some(row) = control.row {
            self.scroll.scroll_to_item(row);
        }
        window.focus(&control.focus, cx);
    }

    fn refresh(
        &mut self,
        model: &Model,
        a: Appearance,
        target: Option<Item>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let target = target
            .or(self.resume)
            .or_else(|| self.focused(window).map(|i| self.controls[i].item));
        self.resume = target.filter(|_| model.pending());
        self.rows = model.rows(self.page, a);
        self.generation = Rc::new(());
        let mut controls = Vec::new();
        for (row, content) in self.rows.iter().enumerate() {
            let Row::Buttons(items) = content else {
                continue;
            };
            for &item in items {
                let focus = self
                    .controls
                    .iter()
                    .find(|c| c.item == item)
                    .map_or_else(|| cx.focus_handle(), |c| c.focus.clone());
                controls.push(Control {
                    item,
                    focus,
                    row: row.checked_sub(2),
                });
            }
        }
        self.controls = controls;
        // Every page has the three navigation buttons and Close.
        let index = self
            .controls
            .iter()
            .position(|c| Some(c.item) == target)
            .or_else(|| {
                self.controls
                    .iter()
                    .position(|c| c.item == Item::Page(self.page))
            })
            .unwrap_or_default();
        self.focus(index, window, cx);
    }
}

impl Desktop {
    fn output_owner(&self) -> Option<LoadId> {
        let id = self.media.as_ref()?.id();
        (self.player.is_current(id)
            && !self.player.state().still_image
            && matches!(
                self.player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            ))
        .then_some(id)
    }

    pub(super) fn observe_output(
        &mut self,
        id: LoadId,
        snapshot: &OutputSnapshot,
        receipts: &[Receipt],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.output_owner() != Some(id) {
            return;
        }
        let panel = &mut self.audio_output;
        #[cfg(feature = "devtools")]
        if let Some(probe) = &mut panel.probe {
            probe.observe(id, self.player.state(), snapshot, receipts);
        }
        let routing = panel.model.routing();
        let changed = panel.model.observe(id, snapshot, receipts);
        if routing
            && !panel.model.pending()
            && let Some(route) = panel.model.confirmed_route()
        {
            self.route = route;
            if let Some(controls) = &self.device_controls {
                controls.output(route);
            }
        }
        if changed && let Some(dialog) = &mut panel.dialog {
            let target =
                if snapshot.status == OutputStatus::Reselect && dialog.page != Page::Devices {
                    dialog.page = Page::Devices;
                    dialog.scroll = ScrollHandle::new();
                    Some(Item::Page(Page::Devices))
                } else {
                    None
                };
            dialog.refresh(&panel.model, self.appearance, target, window, cx);
            cx.notify();
        }
    }

    pub(super) fn dismiss_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.audio_output.dialog.take() {
            if dialog.focused(window).is_some() {
                window.focus(&dialog.prior, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn output_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.audio_output.dialog else {
            return;
        };
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.dismiss_output(window, cx),
            "tab" | "up" | "down" | "left" | "right" => {
                let backwards = matches!(key.key.as_str(), "up" | "left")
                    || (key.key == "tab" && key.modifiers.shift);
                let n = dialog.controls.len();
                let index = dialog.focused(window).unwrap_or_default();
                let next = (index + if backwards { n - 1 } else { 1 }) % n;
                dialog.resume = None;
                dialog.focus(next, window, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn output_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            Item::Close => return self.dismiss_output(window, cx),
            Item::Page(page) => {
                let Some(dialog) = &mut self.audio_output.dialog else {
                    return;
                };
                dialog.page = page;
                dialog.scroll = ScrollHandle::new();
                dialog.resume = None;
            }
            _ => {
                let Some(action) = self.audio_output.model.action(item) else {
                    return;
                };
                self.perform(action, cx);
                // Only perform's successful send path registers a pending command.
                if !self.audio_output.model.pending() {
                    self.audio_output.model.submission_failed();
                }
            }
        }
        let panel = &mut self.audio_output;
        if let Some(dialog) = &mut panel.dialog {
            dialog.refresh(&panel.model, self.appearance, Some(item), window, cx);
        }
        cx.notify();
    }

    pub(super) fn output_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = self.output_owner();
        let a = self.appearance;
        let colors = a.colors();
        let lost = self.audio_output.model.snapshot.status == OutputStatus::Reselect;
        let label = if lost {
            a.label(
                "音频输出失效，请重新选择设备",
                "Audio output lost. Choose a device",
            )
        } else {
            a.label("音频输出与音效", "Audio output and effects")
        };
        command_button(
            "audio-output-settings",
            label,
            &self.audio_output.settings,
            cx,
            move |view, window, cx| {
                let Some(owner) = owner else {
                    return;
                };
                if view.output_owner() != Some(owner) || view.modal_open() || view.choosing {
                    return;
                }
                view.cancel_speed(cx);
                view.cancel_preview(cx);
                #[cfg(feature = "devtools")]
                if view.mode == crate::startup::Mode::Normal
                    && view.title == "silence.wav"
                    && view.audio_output.probe.is_none()
                {
                    view.audio_output.probe = probe::Probe::arm(
                        owner,
                        view.player.state(),
                        &view.audio_output.model.snapshot,
                    );
                }
                let mut dialog = Dialog {
                    owner,
                    prior: window
                        .focused(cx)
                        .unwrap_or_else(|| view.audio_output.settings.clone()),
                    page: Page::Devices,
                    controls: Vec::new(),
                    rows: Vec::new(),
                    scroll: ScrollHandle::new(),
                    generation: Rc::new(()),
                    resume: None,
                };
                dialog.refresh(&view.audio_output.model, view.appearance, None, window, cx);
                view.audio_output.dialog = Some(dialog);
                view.message = None;
                cx.notify();
            },
        )
        .aria_expanded(self.audio_output.is_open())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(a.metrics().row))
        .px(px(6.))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)))
        .focus_visible(|s| s.border_color(rgb(colors.accent)))
        .text_color(rgb(if lost { colors.accent } else { colors.text }))
        .child(if lost {
            a.label("重选", "Retry")
        } else {
            a.label("输出", "Output")
        })
    }

    pub(super) fn output_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let a = self.appearance;
        let colors = a.colors();
        let metrics = a.metrics();
        let panel = &self.audio_output;
        let dialog = panel.dialog.as_ref()?;
        let compact = !panel.model.available()
            && !panel.model.pending()
            && matches!(
                panel.model.snapshot.status,
                OutputStatus::Waiting | OutputStatus::Reselect
            );
        let height = if compact { 6. } else { 15. };
        let mut frame = div()
            .id("audio-output-dialog")
            .role(Role::Dialog)
            .aria_label(a.label("音频输出与音效", "Audio output and effects"))
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .flex()
            .flex_col()
            .w(px(28. * metrics.text))
            .max_w(relative(0.96))
            .h(px(height * metrics.row))
            .max_h(relative(0.95))
            .p(px(12.))
            .gap(px(8.))
            .border_1()
            .border_color(rgb(colors.line))
            .bg(rgb(colors.panel))
            .text_color(rgb(colors.text))
            .text_size(px(metrics.text));
        let mut body = div()
            .id("audio-output-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .flex()
            .flex_col()
            .gap(px(6.));
        let mut controls = dialog.controls.iter().enumerate();
        for (row, content) in dialog.rows.iter().enumerate() {
            match content {
                Row::Status(text) => {
                    frame = frame.child(
                        div()
                            .id("audio-output-status")
                            .role(Role::Status)
                            .aria_label(text.clone())
                            .flex_none()
                            .child(text.clone()),
                    );
                }
                Row::Note(text) => {
                    body = body.child(
                        div()
                            .flex_none()
                            .text_size(px(metrics.small))
                            .text_color(rgb(colors.muted))
                            .child(text.clone()),
                    );
                }
                Row::Buttons(items) => {
                    let group = div()
                        .flex()
                        .flex_none()
                        .gap(px(4.))
                        .items_center()
                        .children(controls.by_ref().take(items.len()).map(|(index, control)| {
                            self.output_option(dialog, index, control, cx)
                        }));
                    if row == 0 {
                        frame = frame.child(group);
                    } else {
                        body = body.child(group);
                    }
                }
            }
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .bg(rgba(colors.scrim))
                .child(frame.child(body)),
        )
    }

    fn output_option(
        &self,
        dialog: &Dialog,
        index: usize,
        control: &Control,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let item = control.item;
        let owner = dialog.owner;
        let generation = Rc::clone(&dialog.generation);
        let a = self.appearance;
        let colors = a.colors();
        let model = &self.audio_output.model;
        let caption = model.caption(item, a);
        let selected = model.selected(dialog.page, item);
        let active = selected == Some(true);
        command_button(
            format!("audio-output-option-{index}"),
            model.accessible(item, &caption, a),
            &control.focus,
            cx,
            move |view, window, cx| {
                if view.output_owner() == Some(owner)
                    && view
                        .audio_output
                        .dialog
                        .as_ref()
                        .is_some_and(|now| Rc::ptr_eq(&generation, &now.generation))
                {
                    view.output_item(item, window, cx);
                }
            },
        )
        .when_some(selected, |v, yes| v.aria_selected(yes))
        .flex_1()
        .min_w_0()
        .flex()
        .h(px(a.metrics().row))
        .px(px(4.))
        .items_center()
        .when(!matches!(item, Item::Device(_)), |v| v.justify_center())
        .text_color(rgb(if active { colors.accent } else { colors.text }))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)))
        .focus_visible(|s| s.border_color(rgb(colors.accent)))
        .child(div().min_w_0().truncate().child(if active {
            format!("✓ {caption}")
        } else {
            caption
        }))
    }
}
