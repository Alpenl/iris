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
    WeakEntity, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::Id;

use super::super::IrisWindow;
use super::{WorkbenchRenderCtx, bidi, layout};
use crate::{platform, theme::ThemeTokens};

/// Standalone GPUI window view rendering a custom workbench's declared auxiliary view
/// strictly against its parent `IrisWindow`'s playback state.
pub(in crate::ui) struct AuxiliaryWorkbenchWindow {
    parent: WeakEntity<IrisWindow>,
    target_id: String,
    workbench_id: Id,
    focus: FocusHandle,
    focused_once: bool,
    appearance: Option<platform::WindowAppearanceState>,
    pinned: Option<bool>,
    appearance_obs: Option<Subscription>,
    parent_obs: Option<Subscription>,
    visibility: Option<Subscription>,
}

impl AuxiliaryWorkbenchWindow {
    pub(in crate::ui) fn new(
        parent: WeakEntity<IrisWindow>,
        target_id: String,
        workbench_id: Id,
        initial_pinned: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            parent,
            target_id,
            workbench_id,
            focus: cx.focus_handle(),
            focused_once: false,
            appearance: None,
            pinned: Some(initial_pinned),
            appearance_obs: None,
            parent_obs: None,
            visibility: None,
        }
    }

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

impl Render for AuxiliaryWorkbenchWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent_view) = self.parent.upgrade() else {
            window.remove_window();
            return div().size_full().into_any_element();
        };

        if self.appearance_obs.is_none() {
            self.appearance_obs = Some(super::super::observe_native_window_appearance(
                window,
                |this: &mut Self| this.appearance = None,
                cx,
            ));
        }
        if self.parent_obs.is_none() {
            self.parent_obs = Some(cx.observe(&parent_view, |_, _, cx| cx.notify()));
            self.visibility = Some(cx.observe_window_visibility(
                window,
                |this, visibility, _, cx| {
                    if let Some(parent) = this.parent.upgrade() {
                        let shell = parent.read(cx).shell_entity();
                        shell.update(cx, |shell, cx| {
                            shell.media_view_visibility(
                                Some(this.target_id.clone()),
                                visibility.is_visible(),
                                cx,
                            )
                        });
                    }
                },
            ));
        }
        if !self.focused_once {
            self.focused_once = true;
            window.focus(&self.focus, cx);
        }
        let shell_entity = parent_view.read(cx).shell_entity();
        let base_t = ThemeTokens::of(cx);
        let vp_w = f32::from(window.viewport_size().width).max(160.0);

        let (still_open, owner_pinned, loc, rctx) = {
            let shell = shell_entity.read(cx);
            let owner_pinned = shell.is_native_always_on_top();
            let loc = shell.ui_locale();
            let Some(wb) = shell.app.active_custom_workbench() else {
                window.remove_window();
                return div().size_full().into_any_element();
            };
            let is_open = wb.workbench_instance_id == self.workbench_id
                && wb.auxiliary_open.contains(&self.target_id);
            #[cfg(feature = "devtools")]
            let (devtools_dir, devtools_locale, devtools_theme) = (
                shell.mock_scenario.direction_override,
                shell.mock_scenario.locale_override.as_deref(),
                shell.mock_scenario.theme_override.as_deref(),
            );
            #[cfg(not(feature = "devtools"))]
            let (devtools_dir, devtools_locale, devtools_theme) = (
                None::<iris_api::LayoutDirection>,
                None::<&str>,
                None::<&str>,
            );
            let tokens = match devtools_theme {
                Some(id) => ThemeTokens::resolve_scaled(id, None, shell.settings().ui_size),
                None => base_t,
            };
            let active_locale = match devtools_locale {
                Some(tag) => wb
                    .bundle
                    .resolve_locale_tag(Some(tag), &[])
                    .unwrap_or_else(|| tag.to_owned()),
                None => wb.active_locale.clone(),
            };
            let layout_direction = bidi::resolve_workbench_direction(
                devtools_dir,
                wb.spec.direction,
                shell.app.active_plugin_theme_direction(),
                &active_locale,
            );
            let rctx = WorkbenchRenderCtx {
                plugin_id: wb.plugin_id.clone(),
                digest_hex: crate::assets::format_digest_hex(&wb.content_digest),
                workbench_instance_id: wb.workbench_instance_id,
                bundle: Arc::clone(&wb.bundle),
                active_locale,
                system_locale: crate::platform::system_locale_tag(),
                tokens,
                fonts: shell.effective_workbench_fonts(),
                layout_direction,
                mount: None,
                page_path: None,
                page_id: None,
                slot_scope: Some(format!("aux:{}", self.target_id)),
                render_viewport: None,
            };
            (is_open, owner_pinned, loc, rctx)
        };
        let t = rctx.tokens;
        let ui_font = rctx.fonts.ui.clone();

        if !still_open {
            window.remove_window();
            return div().size_full().into_any_element();
        }
        self.apply_always_on_top(window, owner_pinned, false);
        let native_border =
            platform::sync_window_appearance_for_tokens(window, &t, &mut self.appearance, cx);

        super::super::WindowShell::begin_cover_frame(
            &shell_entity,
            Some((self.workbench_id, self.target_id.clone())),
            cx,
        );
        super::super::WindowShell::begin_media_view(
            &shell_entity,
            Some(self.target_id.clone()),
            window.is_visible(),
            cx,
        );
        let body = {
            match rctx.bundle.auxiliary_views.get(&self.target_id) {
                Some(doc) => layout::render_auxiliary_view_node(
                    &shell_entity,
                    &self.target_id,
                    cx,
                    &rctx,
                    &doc.root,
                    vp_w,
                ),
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
            .when(native_border, |d| d.border_t_1().border_color(t.line))
            .when(!native_border, |d| d.border_1().border_color(t.line_strong))
            .font_family(ui_font)
            .text_color(t.text)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                let mods = ev.keystroke.modifiers;
                if !mods.alt
                    && !mods.control
                    && !mods.platform
                    && !mods.shift
                    && ev.keystroke.key == "escape"
                {
                    window.remove_window();
                    cx.stop_propagation();
                }
            }))
            .child(body)
            .child({
                let mut close_btn = div().id("wb-aux-close-btn").absolute().top(px(8.));
                if rctx.layout_direction.is_rtl() {
                    close_btn = close_btn.left(px(8.));
                } else {
                    close_btn = close_btn.right(px(8.));
                }
                close_btn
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
                    .on_click(|_, window, _| window.remove_window())
                    .on_a11y_action(AccessibleAction::Click, |_, window, _| {
                        window.remove_window()
                    })
                    .child("×")
            })
            .into_any_element()
    }
}
