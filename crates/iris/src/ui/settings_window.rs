//! One native settings window per player. The player owns the session and settings.
use super::{IrisWindow, WindowShell, actions, dialogs, settings, strings, views::model_listener};
use crate::{
    platform,
    theme::{ThemeFonts, ThemeTokens},
};
use gpui::{
    AppContext, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Styled, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowOptions, div, px, size,
};

struct SettingsWindow {
    parent: WeakEntity<IrisWindow>,
    _subscriptions: Vec<gpui::Subscription>,
    dark: Option<bool>,
}

impl WindowShell {
    pub(super) fn is_settings_window(&self, window: &Window) -> bool {
        self.settings_window
            .is_some_and(|w| w.window_id() == window.window_handle().window_id())
    }

    pub(super) fn show_settings_window(
        &self,
        opening: bool,
        display_id: Option<gpui::DisplayId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.settings_window {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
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
                if let Some(root) = parent.upgrade() {
                    let model = root.read(cx).shell_entity();
                    model.update(cx, |m, cx| {
                        m.settings_window = Some(handle);
                        m.begin_overlay_focus(window, cx);
                    });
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
                    dark: None,
                }
            })
        });
        cx.spawn(async move |this, cx| {
            if let Err(err) = task.await {
                log::warn!("opening settings window failed: {err:#}");
                let _ = this.update(cx, |m, cx| {
                    m.close_settings_panel();
                    m.show_error_toast(
                        m.ui_locale()
                            .pick("无法打开设置窗口", "Could not open Settings"),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub(super) fn settings_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let m = model.read(cx);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        m.chrome.probes.retry_settings.set(None);
        let t = ThemeTokens::of(cx);
        let title = strings::settings::modal_title(m.ui_locale());
        if window.window_title() != title {
            window.set_window_title(title);
        }
        if self.dark != Some(t.is_dark()) {
            platform::sync_window_appearance(window, t.is_dark(), cx);
            self.dark = Some(t.is_dark());
        }
        let recording = m
            .overlays
            .is_recording(m.text_inputs.recorder_focus.is_focused(window));
        div()
            .id("settings-window")
            .relative()
            .size_full()
            .bg(t.window_bg)
            .font_family(ThemeFonts::of(cx).ui)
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
            .child(settings::render_settings(&model, window, cx))
            .children(dialogs::render_builtin_dialog(&model, window, cx))
            .into_any_element()
    }
}
