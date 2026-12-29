//! One native settings window per player. The player owns the session and settings.
use super::{IrisWindow, WindowShell, actions, dialogs, settings, strings, views::model_listener};
use crate::ui::strings::feedback;
use crate::{platform, theme::ThemeTokens};
use gpui::{
    AppContext, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Styled, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowOptions, div, prelude::FluentBuilder, px, size,
};

pub(in crate::ui) struct SettingsWindow {
    parent: WeakEntity<IrisWindow>,
    _subscriptions: Vec<gpui::Subscription>,
    appearance: Option<platform::WindowAppearanceState>,
    pinned: Option<bool>,
    reveal: Option<strings::settings::Setting>,
}

impl SettingsWindow {
    pub(in crate::ui) fn apply_always_on_top(
        &mut self,
        window: &Window,
        pinned: bool,
        force: bool,
    ) {
        if force || self.pinned != Some(pinned) {
            self.pinned = Some(pinned);
            platform::set_always_on_top(window, pinned);
        }
    }
}

impl WindowShell {
    pub(super) fn is_settings_window(&self, window: &Window) -> bool {
        self.settings_window
            .is_some_and(|w| w.window_id() == window.window_handle().window_id())
    }

    pub(super) fn reveal_setting(
        &self,
        id: strings::settings::Setting,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = window.root::<SettingsWindow>().flatten() {
            view.update(cx, |view, cx| {
                view.reveal = Some(id);
                cx.notify();
            });
        }
    }

    pub(super) fn show_settings_window(
        &self,
        opening: bool,
        display_id: Option<gpui::DisplayId>,
        cx: &mut Context<Self>,
    ) {
        let owner_pinned = self.native_always_on_top;
        if let Some(handle) = self.settings_window {
            cx.defer(move |cx| {
                if let Some(typed) = handle.downcast::<SettingsWindow>() {
                    let _ = typed.update(cx, |view, window, cx| {
                        view.apply_always_on_top(window, owner_pinned, owner_pinned);
                        window.activate_window();
                        cx.activate(true);
                    });
                } else {
                    let _ = handle.update(cx, |_, window, cx| {
                        if owner_pinned {
                            platform::set_always_on_top(window, true);
                        }
                        window.activate_window();
                        cx.activate(true);
                    });
                }
            });
            return;
        }
        if !opening {
            return; // GPUI is still creating the requested window.
        }
        let Some(parent) = self.root_view.clone() else {
            return;
        };
        let shell = cx.weak_entity();
        let scale = ThemeTokens::of(cx).ui_scale.clamp(1., 1.25);
        let options = WindowOptions {
            display_id,
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                display_id,
                size(px(760. * scale), px(580. * scale)),
                cx,
            ))),
            window_min_size: Some(size(px(600.), px(410.))),
            titlebar: Some(TitlebarOptions {
                title: Some(strings::settings::modal_title(self.ui_locale()).into()),
                ..Default::default()
            }),
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        };
        let task = cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            platform::sync_window_icon(window);
            cx.new(|cx| {
                let mut subscriptions = Vec::new();
                let mut pinned = owner_pinned;
                if let Some(root) = parent.upgrade() {
                    let model = root.read(cx).shell_entity();
                    pinned = model.read(cx).is_native_always_on_top();
                    if pinned {
                        platform::set_always_on_top(window, true);
                    }
                    model.update(cx, |m, cx| {
                        m.settings_window = Some(handle);
                        m.begin_overlay_focus(window, cx);
                    });
                    subscriptions.push(super::observe_native_window_appearance(
                        window,
                        |this: &mut SettingsWindow| this.appearance = None,
                        cx,
                    ));
                    subscriptions.push(cx.observe(&root, |_, _, cx| cx.notify()));
                    subscriptions
                        .push(cx.observe_release_in(&root, window, |_, _, w, _| w.remove_window()));
                    cx.on_release(move |_, cx| {
                        let _ = shell.update(cx, |m, cx| {
                            m.settings_window = None;
                            m.close_settings_panel();
                            m.notify_ui(cx);
                        });
                    })
                    .detach();
                } else {
                    window.remove_window();
                }
                SettingsWindow {
                    parent,
                    _subscriptions: subscriptions,
                    appearance: None,
                    pinned: Some(pinned),
                    reveal: None,
                }
            })
        });
        cx.spawn(async move |this, cx| {
            if let Err(err) = task.await {
                log::warn!("opening settings window failed: {err:#}");
                let _ = this.update(cx, |m, cx| {
                    m.close_settings_panel();
                    m.show_error_toast(feedback::settings_window_failed(m.ui_locale()), cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn reset_appearance_from_settings(&self, cx: &mut Context<Self>) {
        let player = self.window_handle;
        let shell = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = player.update(cx, |_, window, cx| {
                let _ = shell.update(cx, |this, cx| this.reset_appearance(window, cx));
            });
        });
    }

    pub(super) fn settings_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.back_from_settings_page(window, cx) {
            return;
        }
        if self.overlays.dismiss_settings_escape(&mut self.text_inputs)
            == super::state::EscapeStep::CloseSettings
        {
            window.remove_window();
        } else {
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
        }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(root) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let model: Entity<WindowShell> = root.read(cx).shell_entity();
        // The player can clear a field or cancel recording from another window.
        // GPUI routes keys past this view if the focused handle is no longer mounted.
        let m = model.read(cx);
        let inputs = &m.text_inputs;
        if (inputs.form_focus.is_focused(window)
            && (!inputs.form_belongs_here(window) || inputs.active_form_key().is_none()))
            || (inputs.recorder_focus.is_focused(window) && m.overlays.recording_shortcut.is_none())
        {
            model.update(cx, |m, cx| m.reconcile_input_focus(window, cx));
        }
        let m = model.read(cx);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            m.chrome.probes.retry_settings.set(None);
            for slot in &m.chrome.probes.settings_controls {
                slot.set(None);
            }
            for slot in &m.chrome.probes.account_controls {
                slot.set(None);
            }
        }
        let t = ThemeTokens::of(cx);
        let title = strings::settings::modal_title(m.ui_locale());
        if window.window_title() != title {
            window.set_window_title(title);
        }
        self.apply_always_on_top(window, m.is_native_always_on_top(), false);
        let native_border =
            platform::sync_window_appearance_for_tokens(window, &t, &mut self.appearance, cx);
        let recording = m
            .overlays
            .is_recording(m.text_inputs.recorder_focus.is_focused(window));
        div()
            .id("settings-window")
            .relative()
            .size_full()
            .bg(t.window_bg)
            .when(native_border, |d| d.border_t_1().border_color(t.line))
            .when(!native_border, |d| d.border_1().border_color(t.line_strong))
            .font_family(m.window_theme_fonts().ui)
            .text_color(t.text)
            .key_context(super::build_root_key_context(
                recording,
                true,
                m.text_inputs.is_any_focused(window),
            ))
            .child(
                div()
                    .absolute()
                    .size(px(0.))
                    .track_focus(&m.text_inputs.overlay_focus),
            )
            .on_action(model_listener(
                &model,
                |m, _: &actions::ExitFullscreen, w, cx| m.settings_escape(w, cx),
            ))
            .on_action(model_listener(
                &model,
                |_, _: &actions::CloseWindow, w, _| w.remove_window(),
            ))
            .on_action(model_listener(
                &model,
                |m, _: &actions::ResetAppearance, _, cx| m.reset_appearance_from_settings(cx),
            ))
            .on_key_down(model_listener(&model, WindowShell::handle_root_key_down))
            .on_mouse_down(
                MouseButton::Left,
                model_listener(&model, |m, _, w, cx| m.blur_modal_form_focus(w, cx)),
            )
            .on_mouse_move(model_listener(&model, |m, e, w, cx| {
                if !m.handle_text_field_drag_move(e, w, cx) {
                    m.handle_scrollbar_drag_move(e, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                model_listener(&model, |m, e: &gpui::MouseUpEvent, w, cx| {
                    m.handle_text_field_drag_up(e.position, w, cx);
                    m.finish_scrollbar_drag(cx);
                }),
            )
            .child(settings::render_settings(
                &model,
                self.reveal.take(),
                window,
                cx,
            ))
            .children(dialogs::render_builtin_dialog(&model, window, cx))
            .children(super::chrome::render_toast_overlay(&model, t, cx))
            .into_any_element()
    }
}
