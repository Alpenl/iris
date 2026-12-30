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
    kit::{
        self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, command_button,
        icons,
    },
};
use gpui::{
    Context, FocusHandle, KeyDownEvent, MouseButton, Role, ScrollHandle, Window, div, prelude::*,
    px, relative,
};
use iris_app::{
    Command, LoadId, Phase, Receipt,
    audio_output::{OutputSnapshot, OutputStatus},
};
use menu::Row;
use model::{Feedback, Item, Model, Page, Step};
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
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.audio_output.is_open();
        let lost = self.audio_output.model.snapshot.status == OutputStatus::Reselect;
        let label = if lost {
            a.label(
                "音频输出失效，请重新选择设备",
                "Audio output lost. Choose a device",
            )
        } else {
            a.label("音频输出与音效", "Audio output and effects")
        };
        let button = command_button(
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
        .aria_expanded(open);
        let icon_color = if lost {
            t.danger
        } else if open {
            t.accent
        } else {
            t.text_dim
        };
        let variant = if lost {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Ghost
        };
        kit::style_button(
            button,
            ButtonStyle::new(variant, ButtonSize::Sm)
                .selected(open)
                .accent_when_selected(true),
            t,
        )
        .when(lost, |s| s.group("output-retry"))
        .when(open && !lost, |s| s.border_color(t.line_strong))
        .child(if lost {
            icons::render(Glyph::Sliders, IconSize::Sm, icon_color, t)
                .group_hover("output-retry", move |s| s.text_color(t.bg))
        } else if open {
            icons::render(Glyph::Sliders, IconSize::Sm, icon_color, t)
        } else {
            kit::icon_on_ghost(Glyph::Sliders, IconSize::Sm, icon_color, t)
        })
        .child(if lost {
            a.label("重选", "Retry")
        } else {
            a.label("输出", "Output")
        })
    }

    pub(super) fn output_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let panel = &self.audio_output;
        let dialog = panel.dialog.as_ref()?;
        let lost = panel.model.snapshot.status == OutputStatus::Reselect;
        let compact = !panel.model.available()
            && !panel.model.pending()
            && matches!(
                panel.model.snapshot.status,
                OutputStatus::Waiting | OutputStatus::Reselect
            );
        let scale = t.ui_scale.max(1.);
        let height = if compact { 212. } else { 448. };
        let generation = Rc::clone(&dialog.generation);
        let owner = dialog.owner;

        let mut close_el = None;
        let mut tab_els = Vec::new();
        let mut status_el = None;
        let mut body = div()
            .id("audio-output-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .px(t.sp_3)
            .py(t.sp_2)
            .flex()
            .flex_col()
            .gap(t.sp_2);
        let mut controls = dialog.controls.iter().enumerate();
        for (row, content) in dialog.rows.iter().enumerate() {
            match content {
                Row::Status(text) => {
                    let is_err = lost
                        || matches!(
                            panel.model.feedback,
                            Some(
                                Feedback::NotQueued
                                    | Feedback::OutputRejected
                                    | Feedback::EffectsRejected
                            )
                        );
                    let is_warn = !is_err
                        && (panel.model.pending()
                            || matches!(
                                panel.model.snapshot.status,
                                OutputStatus::Applying
                                    | OutputStatus::Restoring
                                    | OutputStatus::PcmFallback
                            ));
                    let (bg, border, dot, fg) = if is_err {
                        (t.danger_tint, t.danger, t.danger, t.danger)
                    } else if is_warn {
                        (t.accent_tint, t.accent, t.accent, t.text)
                    } else {
                        (t.bg, t.line, t.accent, t.text)
                    };
                    status_el = Some(
                        div().w_full().flex_none().px(t.sp_3).pt(t.sp_2).child(
                            div()
                                .id("audio-output-status")
                                .role(Role::Status)
                                .aria_label(text.clone())
                                .w_full()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(t.r_sm)
                                .bg(bg)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap(t.sp_2)
                                .child(div().flex_none().size(px(6.)).bg(dot))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(t.font_mono)
                                        .text_size(t.text_xs)
                                        .text_color(fg)
                                        .child(text.clone()),
                                ),
                        ),
                    );
                }
                Row::Note(text) => {
                    let is_readout = text.contains("dB");
                    body = body.child(
                        div()
                            .flex_none()
                            .pt(px(if is_readout { 2. } else { 0. }))
                            .when(is_readout, |d| d.font_family(t.font_mono))
                            .text_size(t.text_xs)
                            .text_color(if is_readout { t.text_muted } else { t.text_dim })
                            .child(text.clone()),
                    );
                }
                Row::Buttons(items) => {
                    if row == 0 {
                        for (index, control) in controls.by_ref().take(items.len()) {
                            let el = self.output_option(dialog, index, control, cx);
                            if control.item == Item::Close {
                                close_el = Some(el.into_any_element());
                            } else {
                                tab_els.push(el.into_any_element());
                            }
                        }
                    } else {
                        let is_stepper = items
                            .first()
                            .is_some_and(|item| matches!(item, Item::Adjust(_, _)));
                        let group = div()
                            .w_full()
                            .flex()
                            .flex_none()
                            .gap(if is_stepper { t.sp_1 } else { px(6.) })
                            .items_center()
                            .children(controls.by_ref().take(items.len()).map(
                                |(index, control)| self.output_option(dialog, index, control, cx),
                            ));
                        body = body.child(group);
                    }
                }
            }
        }
        let frame = div()
            .id("audio-output-dialog")
            .role(Role::Dialog)
            .aria_label(a.label("音频输出与音效", "Audio output and effects"))
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .flex()
            .flex_col()
            .w(px((396. * scale).round()))
            .max_w(relative(0.96))
            .h(px((height * scale).round()))
            .max_h(relative(0.94))
            .rounded(t.r_lg)
            .bg(t.surface_raised)
            .border_1()
            .border_color(if lost { t.danger } else { t.line_strong })
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .font_family(t.font_ui)
            .text_size(t.text_md)
            .text_color(t.text)
            .child(kit::panel_header(
                a.label("音频输出与音效", "Audio output and effects"),
                None,
                close_el,
                t,
            ))
            .when(!tab_els.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .flex_none()
                        .px(t.sp_3)
                        .pt(t.sp_2)
                        .child(kit::tab_strip(t).children(tab_els)),
                )
            })
            .children(status_el)
            .child(body);
        Some(
            kit::modal_backdrop("audio-output-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        if view.output_owner() == Some(owner)
                            && view
                                .audio_output
                                .dialog
                                .as_ref()
                                .is_some_and(|now| Rc::ptr_eq(&generation, &now.generation))
                        {
                            view.dismiss_output(window, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(frame),
        )
    }

    fn output_option(
        &self,
        dialog: &Dialog,
        index: usize,
        control: &Control,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let item = control.item;
        let owner = dialog.owner;
        let generation = Rc::clone(&dialog.generation);
        let model = &self.audio_output.model;
        let caption = model.caption(item, a);
        let selected = model.selected(dialog.page, item);
        let active = selected == Some(true);
        let button = command_button(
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
        .when_some(selected, |v, yes| v.aria_selected(yes));

        match item {
            Item::Page(_) => kit::style_tab_item(button, active, t)
                .child(div().min_w_0().truncate().child(caption)),
            Item::Close => kit::style_button(
                button,
                ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm),
                t,
            )
            .child(kit::icon_on_ghost(
                Glyph::Close,
                IconSize::Sm,
                t.text_dim,
                t,
            ))
            .child(caption),
            Item::Device(_) => button
                .flex_1()
                .min_w_0()
                .min_h(t.row_h + px(6.))
                .px(px(10.))
                .py(px(5.))
                .rounded(t.r_md)
                .border_1()
                .border_color(if active { t.accent } else { t.line })
                .bg(if active { t.selected } else { t.bg })
                .flex()
                .items_center()
                .justify_between()
                .gap(t.sp_2)
                .cursor_pointer()
                .text_size(t.text_sm)
                .text_color(if active { t.text } else { t.text_muted })
                .hover(move |s| s.bg(t.hover).text_color(t.text))
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
                .child(
                    kit::hstack(8.)
                        .flex_1()
                        .min_w_0()
                        .child(icons::render(
                            Glyph::Audio,
                            IconSize::Sm,
                            if active { t.accent } else { t.text_dim },
                            t,
                        ))
                        .child(kit::ellipsis_text(caption).flex_1()),
                )
                .when(active, |d| {
                    d.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                }),
            Item::Normalize | Item::Lfe => button
                .flex_1()
                .min_w_0()
                .h(t.control_h_md)
                .px(px(8.))
                .rounded(t.r_sm)
                .border_1()
                .border_color(if active { t.accent } else { t.line_strong })
                .bg(if active { t.selected } else { t.bg })
                .flex()
                .items_center()
                .gap(t.sp_2)
                .cursor_pointer()
                .text_size(t.text_sm)
                .text_color(if active { t.text } else { t.text_muted })
                .hover(move |s| s.bg(t.hover).text_color(t.text))
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
                .child(kit::check_indicator(active, t))
                .child(kit::ellipsis_text(caption).flex_1()),
            Item::Channel(_) | Item::Pass(_) | Item::Preset(_) => {
                kit::style_chip_button(button, active, false, t)
                    .flex_1()
                    .min_w_0()
                    .child(kit::ellipsis_text(caption))
                    .when(active, |d| {
                        d.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                    })
            }
            Item::Adjust(_, step) => {
                let glyph = match step {
                    Step::Less => Some(Glyph::Minus),
                    Step::More => Some(Glyph::Plus),
                    Step::Zero => None,
                };
                kit::style_button(
                    button,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .when(!matches!(step, Step::Zero), |d| d.font_family(t.font_mono))
                .when_some(glyph, |d, g| {
                    d.child(icons::render(g, IconSize::Sm, t.text_dim, t))
                })
                .child(kit::ellipsis_text(caption))
            }
            Item::ResetEffects | Item::ResetOutput => kit::style_button(
                button,
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                t,
            )
            .flex_1()
            .min_w_0()
            .child(icons::render(Glyph::Restore, IconSize::Sm, t.text_dim, t))
            .child(kit::ellipsis_text(caption)),
        }
    }
}
