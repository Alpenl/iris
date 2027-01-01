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
    Command, LoadId, Receipt,
    audio_output::{DeviceChoice, OutputSnapshot, OutputStatus},
};
use menu::Row;
use model::{Feedback, Item, Model, Page, Step};
use std::rc::Rc;

#[derive(Default)]
pub(super) struct OutputPanel {
    model: Model,
    dialog: Option<Dialog>,
    #[cfg(feature = "devtools")]
    probe: Option<probe::Probe>,
}

impl OutputPanel {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn snapshot(&self) -> &OutputSnapshot {
        &self.model.snapshot
    }

    pub(super) fn live_device(&self) -> Option<DeviceChoice> {
        self.model.live_device()
    }

    pub(super) fn pcm(&self) -> bool {
        self.model.pcm()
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
    pub(super) fn output_owner(&self) -> Option<LoadId> {
        self.subtitle_owner()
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
                if n == 0 {
                    return;
                }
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

    pub(super) fn output_lost(&self) -> bool {
        self.audio_output.model.snapshot.status == OutputStatus::Reselect
    }

    /// The name of the device that has been confirmed to play this item.
    pub(super) fn output_device(&self, a: kit::Appearance) -> Option<String> {
        let model = &self.audio_output.model;
        let live = model.live_device()?;
        let device = model.snapshot.devices.iter().find(|d| d.choice == live)?;
        Some(menu::device_label(device, a))
    }

    pub(super) fn show_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.show_output_page(Page::Devices, window, cx);
    }

    pub(super) fn show_output_channels(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.show_output_page(Page::Channels, window, cx)
    }

    fn show_output_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let owner = self.output_owner().ok_or_else(|| {
            self.appearance.label(
                "请先在打开设置的窗口中播放音频或视频。",
                "First play audio or video in the window that opened Settings.",
            )
        })?;
        let page = if self.output_lost() {
            Page::Devices
        } else {
            page
        };
        if self.audio_output.is_open() {
            self.output_item(Item::Page(page), window, cx);
            return Ok(());
        }
        if self.modal_open() || self.choosing {
            return Err(self.appearance.label(
                "请先关闭播放窗口中的菜单或对话框。",
                "Close the menu or dialog in the playback window first.",
            ));
        }
        self.prepare_dock_overlay(cx);
        #[cfg(feature = "devtools")]
        if self.mode == crate::startup::Mode::Normal
            && self.title == "silence.wav"
            && self.audio_output.probe.is_none()
        {
            self.audio_output.probe = probe::Probe::arm(
                owner,
                self.player.state(),
                &self.audio_output.model.snapshot,
            );
        }
        let mut dialog = Dialog {
            owner,
            prior: window.focused(cx).unwrap_or_else(|| self.focus.clone()),
            page,
            controls: Vec::new(),
            rows: Vec::new(),
            scroll: ScrollHandle::new(),
            generation: Rc::new(()),
            resume: None,
        };
        dialog.refresh(&self.audio_output.model, self.appearance, None, window, cx);
        self.audio_output.dialog = Some(dialog);
        cx.notify();
        Ok(())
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
        let (w_px, h_px) = {
            let s = t.ui_scale.max(1.);
            (
                (396. * s).round(),
                ((if compact { 212. } else { 448. }) * s).round(),
            )
        };
        let (generation, owner) = (Rc::clone(&dialog.generation), dialog.owner);
        let (mut close_el, mut tab_els, mut status_el) = (None, Vec::new(), None);
        let mut body = kit::vstack(f32::from(t.sp_2))
            .id("audio-output-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .px(t.sp_3)
            .py(t.sp_2);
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
                    let banner = kit::hstack(f32::from(t.sp_2))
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
                        .child(div().flex_none().size(px(6.)).bg(dot))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(fg)
                                .child(text.clone()),
                        );
                    status_el = Some(
                        div()
                            .w_full()
                            .flex_none()
                            .px(t.sp_3)
                            .pt(t.sp_2)
                            .child(banner),
                    );
                }
                Row::Note(text) => {
                    let readout = text.contains("dB");
                    body = body.child(
                        div()
                            .flex_none()
                            .pt(px(if readout { 2. } else { 0. }))
                            .when(readout, |d| d.font_family(t.font_mono))
                            .text_size(t.text_xs)
                            .text_color(if readout { t.text_muted } else { t.text_dim })
                            .child(text.clone()),
                    );
                }
                Row::Buttons(items) if row == 0 => {
                    for (index, control) in controls.by_ref().take(items.len()) {
                        let el = self
                            .output_option(dialog, index, control, cx)
                            .into_any_element();
                        if control.item == Item::Close {
                            close_el = Some(el);
                        } else {
                            tab_els.push(el);
                        }
                    }
                }
                Row::Buttons(items) => {
                    let gap = if matches!(items.first(), Some(Item::Adjust(_, _))) {
                        f32::from(t.sp_1)
                    } else {
                        6.
                    };
                    body = body.child(
                        kit::hstack(gap).w_full().flex_none().children(
                            controls
                                .by_ref()
                                .take(items.len())
                                .map(|(i, c)| self.output_option(dialog, i, c, cx)),
                        ),
                    );
                }
            }
        }
        let title = a.label("音频输出与音效", "Audio output and effects");
        let frame = kit::modal_card("audio-output-dialog", title, w_px, h_px, false, t)
            .h(px(h_px))
            .max_w(relative(0.96))
            .max_h(relative(0.94))
            .bg(t.surface_raised)
            .border_color(if lost { t.danger } else { t.line_strong })
            .occlude()
            .font_family(t.font_ui)
            .text_size(t.text_md)
            .text_color(t.text)
            .child(kit::panel_header(title, None, close_el, t))
            .when(!tab_els.is_empty(), |d| {
                let strip = kit::tab_strip(t).children(tab_els);
                d.child(
                    div()
                        .w_full()
                        .flex_none()
                        .px(t.sp_3)
                        .pt(t.sp_2)
                        .child(strip),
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
        let (item, owner, generation) = (control.item, dialog.owner, Rc::clone(&dialog.generation));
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

        let selectable_row = |el: gpui::Stateful<gpui::Div>| {
            el.flex_1()
                .min_w_0()
                .border_1()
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
        };

        match item {
            Item::Page(_) => {
                kit::style_tab_item(button, active, t).child(kit::ellipsis_text(caption))
            }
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
            Item::Device(_) => {
                let ink = if active { t.text } else { t.text_dim };
                let label = kit::hstack(8.)
                    .flex_1()
                    .min_w_0()
                    .child(icons::render(Glyph::Audio, IconSize::Sm, ink, t))
                    .child(kit::ellipsis_text(caption).flex_1());
                selectable_row(button)
                    .min_h(t.row_h + px(6.))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(t.r_md)
                    .border_color(t.line)
                    .justify_between()
                    .child(label)
                    .when(active, |d| {
                        d.child(icons::accent(Glyph::Check, IconSize::Sm, t))
                    })
            }
            Item::Normalize | Item::Lfe => selectable_row(button)
                .h(t.control_h_md)
                .px(px(8.))
                .rounded(t.r_sm)
                .border_color(t.line_strong)
                .child(kit::check_indicator(active, t))
                .child(kit::ellipsis_text(caption).flex_1()),
            Item::Channel(_) | Item::Pass(_) | Item::Preset(_) => {
                kit::style_chip_button(button, active, false, t)
                    .flex_1()
                    .min_w_0()
                    .child(kit::ellipsis_text(caption))
                    .when(active, |d| {
                        d.child(icons::accent(Glyph::Check, IconSize::Sm, t))
                    })
            }
            Item::Adjust(_, _) | Item::ResetEffects | Item::ResetOutput => {
                let glyph = match item {
                    Item::Adjust(_, Step::Less) => Some(Glyph::Minus),
                    Item::Adjust(_, Step::More) => Some(Glyph::Plus),
                    Item::Adjust(_, Step::Zero) => None,
                    _ => Some(Glyph::Restore),
                };
                kit::style_button(
                    button,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .when(
                    matches!(item, Item::Adjust(_, Step::Less | Step::More)),
                    |d| d.font_family(t.font_mono),
                )
                .when_some(glyph, |d, g| d.child(icons::muted(g, IconSize::Sm, t)))
                .child(kit::ellipsis_text(caption))
            }
        }
    }
}
