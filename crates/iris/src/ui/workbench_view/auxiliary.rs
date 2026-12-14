//! Lightweight auxiliary tool/inspector window (`AuxiliaryWorkbenchWindow`) attached to a
//! parent `IrisWindow` (e.g. Amber Dial's floating lyrics window `assets/lyrics.json`).
//!
//! Guarantees:
//! - Reads live `media.title`, `lyrics.current_line`, and `playback.position` strictly from
//!   the parent `IrisWindow`'s `PlaybackView` — ZERO new `Session`, ZERO new `PluginHost` window.
//! - Closes cleanly on `Esc`, close button, or if the parent `IrisWindow` / custom workbench exits.

use std::sync::Arc;

use gpui::{
    AccessibleAction, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled, Subscription,
    WeakEntity, Window, div, px,
};
use iris_plugin_host::ValidatedWorkbenchBundle;

use super::super::IrisWindow;
use super::super::window_manager::WindowManager;
use super::{WorkbenchRenderCtx, layout};
use crate::theme::{ThemeFonts, ThemeTokens};

/// Standalone GPUI window view rendering a custom workbench's declared auxiliary view
/// strictly against its parent `IrisWindow`'s playback state.
pub(in crate::ui) struct AuxiliaryWorkbenchWindow {
    parent: WeakEntity<IrisWindow>,
    target_id: String,
    bundle: Arc<ValidatedWorkbenchBundle>,
    focus: FocusHandle,
    focused_once: bool,
    parent_obs: Option<Subscription>,
    close_hook_installed: bool,
}

impl AuxiliaryWorkbenchWindow {
    pub(in crate::ui) fn new(
        parent: WeakEntity<IrisWindow>,
        target_id: String,
        bundle: Arc<ValidatedWorkbenchBundle>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            parent,
            target_id,
            bundle,
            focus: cx.focus_handle(),
            focused_once: false,
            parent_obs: None,
            close_hook_installed: false,
        }
    }

    fn detach_from_parent(&self, cx: &mut Context<Self>) {
        if let Some(parent_view) = self.parent.upgrade() {
            let shell = parent_view.read(cx).shell_entity();
            let parent_wid = shell.read(cx).window_id;
            let target = self.target_id.clone();
            shell.update(cx, |m, cx| {
                if m.app.close_auxiliary_window(&target) {
                    m.notify_ui(cx);
                }
            });
            let target_for_mgr = self.target_id.clone();
            cx.defer(move |cx| {
                WindowManager::close_auxiliary_window(parent_wid, &target_for_mgr, cx);
            });
        }
    }
}

impl Render for AuxiliaryWorkbenchWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent_view) = self.parent.upgrade() else {
            window.remove_window();
            return div().size_full().into_any_element();
        };

        if self.parent_obs.is_none() {
            self.parent_obs = Some(cx.observe(&parent_view, |_, _, cx| cx.notify()));
        }
        if !self.focused_once {
            self.focused_once = true;
            window.focus(&self.focus, cx);
        }
        if !self.close_hook_installed {
            self.close_hook_installed = true;
            let parent_for_close = self.parent.clone();
            let target_for_close = self.target_id.clone();
            window.on_window_should_close(cx, move |_, cx| {
                if let Some(pv) = parent_for_close.upgrade() {
                    let shell = pv.read(cx).shell_entity();
                    let parent_wid = shell.read(cx).window_id;
                    shell.update(cx, |m, cx| {
                        if m.app.close_auxiliary_window(&target_for_close) {
                            m.notify_ui(cx);
                        }
                    });
                    let target_for_mgr = target_for_close.clone();
                    cx.defer(move |cx| {
                        WindowManager::close_auxiliary_window(parent_wid, &target_for_mgr, cx);
                    });
                }
                true
            });
        }

        let shell_entity = parent_view.read(cx).shell_entity();
        let t = ThemeTokens::of(cx);
        let ui_font = ThemeFonts::of(cx).ui;
        let vp_w = f32::from(window.viewport_size().width).max(160.0);

        let (still_open, loc, rctx) = {
            let shell = shell_entity.read(cx);
            let loc = shell.ui_locale();
            let Some(wb) = shell.app.active_custom_workbench() else {
                window.remove_window();
                return div().size_full().into_any_element();
            };
            let is_open = wb.auxiliary_open.contains(&self.target_id);
            let rctx = WorkbenchRenderCtx {
                plugin_id: wb.plugin_id.clone(),
                digest_hex: crate::assets::format_digest_hex(&wb.content_digest),
                workbench_instance_id: wb.workbench_instance_id,
                bundle: Arc::clone(&self.bundle),
                active_locale: wb.active_locale.clone(),
                system_locale: crate::platform::system_locale_tag(),
                tokens: t,
                is_auxiliary: true,
            };
            (is_open, loc, rctx)
        };

        if !still_open {
            window.remove_window();
            return div().size_full().into_any_element();
        }

        let body = {
            let shell = shell_entity.read(cx);
            match self.bundle.auxiliary_views.get(&self.target_id) {
                Some(doc) => layout::render_auxiliary_view_node(shell, &rctx, &doc.root, vp_w),
                None => div()
                    .p(px(12.))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick("辅助视图不可用", "Auxiliary view unavailable"))
                    .into_any_element(),
            }
        };

        let close_label = loc.pick("关闭辅助窗口", "Close Auxiliary Window");
        div()
            .id(SharedString::from(format!(
                "wb-aux-window-{}",
                self.target_id
            )))
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.window_bg)
            .font_family(ui_font)
            .text_color(t.text)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let mods = ev.keystroke.modifiers;
                if !mods.alt
                    && !mods.control
                    && !mods.platform
                    && !mods.shift
                    && ev.keystroke.key == "escape"
                {
                    this.detach_from_parent(cx);
                    window.remove_window();
                    cx.stop_propagation();
                }
            }))
            .child(body)
            .child(
                div()
                    .id("wb-aux-close-btn")
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(t.radius_sm)
                    .bg(t.overlay)
                    .border_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .cursor_pointer()
                    .focusable()
                    .role(Role::Button)
                    .aria_label(close_label)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.detach_from_parent(cx);
                        window.remove_window();
                    }))
                    .on_a11y_action(AccessibleAction::Click, {
                        let weak = cx.weak_entity();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.detach_from_parent(cx);
                                window.remove_window();
                            });
                        }
                    })
                    .child("×"),
            )
            .into_any_element()
    }
}
