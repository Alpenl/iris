//! Keyboard focus lent to blocking overlays. OverlayState remains the sole source
//! of which surface is open and which one Esc dismisses.

use gpui::{App, Context, Window};
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::kit::text_buffer::TextInputBuffers;
use super::state::{BrowsePage, settings_keys};

#[derive(Debug, PartialEq, Eq)]
enum FocusTarget {
    Viewport,
    Search,
    Form(String),
}

#[derive(Default)]
pub(super) struct OverlayFocus {
    origin: Option<FocusTarget>,
    // Settings inputs can be covered by a dialog or the shortcut recorder.
    // Host consent can similarly suspend a plugin field within the overlay.
    covered_field: Option<String>,
}

impl OverlayFocus {
    pub(super) fn active(&self) -> bool {
        self.origin.is_some()
    }

    fn needs_capture(&self, blocking: bool, trusted: bool, overlay_focused: bool) -> bool {
        // A trusted prompt can arrive over a settings or plugin field while
        // the outer overlay already owns the original focus target.
        blocking && (!self.active() || (trusted && !overlay_focused))
    }

    fn capture(&mut self, inputs: &mut TextInputBuffers, search: bool, form: bool) {
        let target = if search && inputs.search_open {
            inputs.search_input.marked_range = None;
            FocusTarget::Search
        } else if form && let Some(key) = inputs.active_form_key.take() {
            if let Some(field) = inputs.form_fields.get_mut(&key) {
                field.marked_range = None;
            }
            FocusTarget::Form(key)
        } else {
            FocusTarget::Viewport
        };
        if self.origin.is_none() {
            self.origin = Some(target);
        } else if let FocusTarget::Form(key) = target
            && (key.starts_with(settings_keys::PREFIX) || key.starts_with("modal:"))
        {
            self.covered_field = Some(key);
        }
    }

    fn release(
        &mut self,
        blocking: bool,
        covering_form: bool,
        owns_handle: bool,
        focused_field: Option<&str>,
    ) -> Option<FocusTarget> {
        let target = if !blocking {
            self.covered_field = None;
            self.origin.take()
        } else if !covering_form {
            self.covered_field.take().map(FocusTarget::Form)
        } else {
            None
        };
        target.filter(|_| owns_handle && focused_field.is_none())
    }
}

impl FocusTarget {
    fn validated(
        self,
        inputs: &TextInputBuffers,
        search_visible: bool,
        field_visible: impl FnOnce(&str) -> bool,
    ) -> Self {
        match &self {
            Self::Search if inputs.search_open && search_visible => self,
            Self::Form(key) if inputs.form_fields.contains_key(key) && field_visible(key) => self,
            _ => Self::Viewport,
        }
    }
}

impl WindowShell {
    // Called before assigning a new dialog's field key. Ordinary menus do not
    // assign a field, so reconcile_input_focus can do this at their open sites.
    pub(super) fn begin_overlay_focus(&mut self, window: &mut Window, cx: &mut App) {
        let ti = &mut self.text_inputs;
        self.overlays.focus.capture(
            &mut ti.buffers,
            ti.search_focus.is_focused(window),
            ti.form_focus.is_focused(window),
        );
        ti.reset_text_interaction();
        ti.overlay_focus.focus(window, cx);
    }

    pub(super) fn search_visible(&self) -> bool {
        self.text_inputs.search_open
            && self.sidebar_is_visible()
            && self.app.sidebar_mode() == SidebarMode::Browse
            && self.effective_browse_page() == BrowsePage::Location
            && !self.has_blocking_overlay()
    }

    pub(super) fn focus_surface(&self, window: &mut Window, cx: &mut App) {
        if self.has_blocking_overlay() {
            self.text_inputs.overlay_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(in crate::ui) fn reconcile_input_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocking = self.has_blocking_overlay();
        let trusted = self.has_trusted_modal();
        if self.overlays.focus.needs_capture(
            blocking,
            trusted,
            self.text_inputs.overlay_focus.is_focused(window),
        ) {
            self.begin_overlay_focus(window, cx);
        }
        let ti = &self.text_inputs;
        let form_focused = ti.form_focus.is_focused(window);
        let form_visible = form_focused
            && ti.active_form_key.as_deref().is_some_and(|key| {
                ti.form_fields.contains_key(key) && self.is_form_key_visible(key)
            });
        let recorder_focused = ti.recorder_focus.is_focused(window);
        let recording = self.overlays.is_recording(recorder_focused);
        let palette_closed = ti.palette_focus.is_focused(window) && !self.overlays.palette_open;
        let invalid = (ti.search_focus.is_focused(window) && !self.search_visible())
            || palette_closed
            || (form_focused && !form_visible)
            || (recorder_focused && !recording);
        // The closing surface clears only its own field key. A different
        // field can already be using the very same form_focus handle.
        let owns_handle = ti.overlay_focus.is_focused(window)
            || palette_closed
            || form_focused
            || (recorder_focused && !recording);
        let covering_form = trusted || self.overlays.dialog.is_some() || recording;
        let focused_field = if form_focused {
            ti.active_form_key.as_deref()
        } else {
            None
        };
        let target =
            self.overlays
                .focus
                .release(blocking, covering_form, owns_handle, focused_field);
        let mut dirty = !form_visible && self.text_inputs.active_form_key.take().is_some();
        dirty |= !recording && self.overlays.recording_shortcut.take().is_some();
        if invalid || target.is_some() {
            self.text_inputs.reset_text_interaction();
            match target.map(|target| {
                target.validated(&self.text_inputs, self.search_visible(), |key| {
                    self.is_form_key_visible(key)
                })
            }) {
                Some(FocusTarget::Search) => self.text_inputs.search_focus.focus(window, cx),
                Some(FocusTarget::Form(key)) => {
                    self.text_inputs.active_form_key = Some(key);
                    self.text_inputs.form_focus.focus(window, cx);
                }
                _ => self.focus_surface(window, cx),
            }
            dirty = true;
        }
        if dirty {
            self.notify_ui(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{
        context_menu::{ContextMenu, ContextTarget},
        kit::text_buffer::TextInputState,
        state::{
            BuiltinDialog, EscapeStep, OverlayState, PluginModalLayer, PopoverKind, SettingsTab,
        },
    };

    #[test]
    fn menus_and_palette_keep_the_original_search_through_replacements() {
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        inputs.search_open = true;
        inputs.search_input.replace_and_mark_utf16(None, "中", None);
        overlays.open_context_menu(ContextMenu {
            pos: Default::default(),
            target: ContextTarget::Viewport,
        });
        overlays.focus.capture(&mut inputs, true, false);
        assert!(inputs.search_input.marked_range.is_none());
        overlays.toggle_popover(PopoverKind::More);
        overlays.toggle_popover(PopoverKind::Speed);
        assert_eq!(
            overlays
                .focus
                .release(overlays.has_menu_or_modal(), false, true, None),
            None
        );
        assert!(overlays.toggle_palette());
        overlays.focus.capture(&mut inputs, false, false);
        assert!(!inputs.sync_plugin_modal(None));
        assert_eq!(
            overlays.dismiss_next_escape(&mut inputs, PluginModalLayer::None, true),
            EscapeStep::ClosePalette
        );
        let target = overlays
            .focus
            .release(overlays.has_menu_or_modal(), false, true, None)
            .unwrap();
        assert_eq!(
            target.validated(&inputs, true, |_| false),
            FocusTarget::Search
        );
        inputs.search_input.replace_utf16(None, "文");
        assert_eq!(inputs.search_input.text(), "中文");
        assert!(!overlays.focus.active());
    }

    #[test]
    fn dismissal_never_reclaims_another_field_or_a_different_handle() {
        for (owns_handle, key) in [(false, None), (true, Some("sb:demo:b"))] {
            let mut overlays = OverlayState::default();
            let mut inputs = TextInputBuffers::default();
            for field in ["sb:demo:a", "sb:demo:b"] {
                inputs
                    .form_fields
                    .insert(field.into(), TextInputState::default());
            }
            inputs.active_form_key = Some("sb:demo:a".into());
            overlays.focus.capture(&mut inputs, false, true);
            overlays.open_dialog(BuiltinDialog::OpenUrl);
            inputs.active_form_key = key.map(str::to_owned);
            assert!(!inputs.sync_plugin_modal(None));
            assert_eq!(
                overlays.dismiss_next_escape(&mut inputs, PluginModalLayer::None, false),
                EscapeStep::CloseBuiltinDialog
            );
            assert_eq!(inputs.active_form_key.as_deref(), key);
            assert_eq!(
                overlays.focus.release(
                    false,
                    false,
                    owns_handle,
                    inputs.active_form_key.as_deref()
                ),
                None
            );
            assert!(!overlays.focus.active());
        }
    }

    #[test]
    fn recorder_escape_resumes_the_filter_only_while_its_page_is_visible() {
        for tab in [SettingsTab::Shortcuts, SettingsTab::General] {
            let mut overlays = OverlayState {
                settings_open: true,
                settings_tab: SettingsTab::Shortcuts,
                ..Default::default()
            };
            let mut inputs = TextInputBuffers::default();
            overlays.focus.capture(&mut inputs, false, false);
            let key = settings_keys::SHORTCUT_FILTER;
            inputs
                .form_fields
                .insert(key.into(), TextInputState::with_text("pause"));
            inputs.active_form_key = Some(key.into());
            overlays.focus.capture(&mut inputs, false, true);
            overlays.recording_shortcut = Some(("toggle_pause".into(), String::new()));
            assert!(
                overlays
                    .focus
                    .release(true, overlays.is_recording(true), false, None)
                    .is_none()
            );
            assert_eq!(
                overlays.dismiss_next_escape(&mut inputs, PluginModalLayer::None, false),
                EscapeStep::CancelRecording
            );
            overlays.settings_tab = tab;
            let target = overlays
                .focus
                .release(
                    overlays.has_menu_or_modal(),
                    overlays.is_recording(true),
                    true,
                    None,
                )
                .unwrap();
            assert_eq!(
                target.validated(&inputs, false, |key| overlays
                    .is_settings_form_key_visible(key, false)),
                if tab == SettingsTab::Shortcuts {
                    FocusTarget::Form(key.into())
                } else {
                    FocusTarget::Viewport
                }
            );
            assert_eq!(inputs.form_fields[key].text(), "pause");
        }
    }

    #[test]
    fn cancelling_consent_after_refresh_respects_the_current_plugin_field() {
        use iris_api::{PluginModal, Widget};

        let modal = PluginModal {
            id: "login".into(),
            title: "Login".into(),
            subtitle: None,
            widgets: ["account", "server"]
                .map(|id| Widget::Input {
                    id: id.into(),
                    label: None,
                    value: String::new(),
                    placeholder: String::new(),
                    secret: false,
                    action_id: None,
                    visible_when: None,
                })
                .into(),
            submit_label: None,
            cancel_label: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
            secondary_actions: Vec::new(),
            status: None,
        };
        let mut inputs = TextInputBuffers::default();
        let mut focus = OverlayFocus::default();
        focus.capture(&mut inputs, false, false);
        assert!(inputs.sync_plugin_modal(Some(("demo", &modal))));
        let account = inputs.active_form_key.take().unwrap();
        let server = "modal:demo:login:server";
        for moved in [false, true] {
            inputs.active_form_key = Some(server.into());
            focus.capture(&mut inputs, false, true);
            assert_eq!(focus.release(true, true, true, None), None);
            if moved {
                inputs.active_form_key = Some(account.clone());
            }
            assert!(!inputs.sync_plugin_modal(Some(("demo", &modal))));
            let target = focus.release(true, false, true, inputs.active_form_key.as_deref());
            assert_eq!(target, (!moved).then(|| FocusTarget::Form(server.into())));
            assert_eq!(inputs.active_form_key.as_ref(), moved.then_some(&account));
        }
    }

    #[test]
    fn dialog_resumes_visible_settings_field_and_rejects_stale_origins() {
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        inputs.search_open = true;
        overlays.settings_open = true;
        overlays.focus.capture(&mut inputs, true, false);
        let field = settings_keys::GLOBAL_SEARCH;
        inputs
            .form_fields
            .insert(field.into(), TextInputState::with_text("keep"));
        inputs.active_form_key = Some(field.into());
        overlays.focus.capture(&mut inputs, false, true);
        overlays.open_dialog_over_settings(BuiltinDialog::InstallGithubPlugin);
        inputs.active_form_key = Some("github_plugin_spec".into());
        assert_eq!(
            overlays.dismiss_next_escape(&mut inputs, PluginModalLayer::None, false),
            EscapeStep::CloseBuiltinDialog
        );
        let target = overlays
            .focus
            .release(
                overlays.has_menu_or_modal(),
                overlays.dialog.is_some(),
                true,
                inputs.active_form_key.as_deref(),
            )
            .unwrap();
        assert_eq!(
            target.validated(&inputs, false, |key| overlays
                .is_settings_form_key_visible(key, true)),
            FocusTarget::Form(field.into())
        );
        overlays.close_settings();
        let target = overlays
            .focus
            .release(overlays.has_menu_or_modal(), false, true, None)
            .unwrap();
        assert_eq!(
            target.validated(&inputs, false, |_| true),
            FocusTarget::Viewport
        );
        inputs.form_fields.remove(field);
        assert_eq!(
            FocusTarget::Form(field.into()).validated(&inputs, true, |_| true),
            FocusTarget::Viewport
        );
    }

    #[test]
    fn trusted_workbench_modal_keeps_covered_settings_field_parked_until_dismissed() {
        let mut overlays = OverlayState {
            settings_open: true,
            ..Default::default()
        };
        let mut inputs = TextInputBuffers::default();
        // 1. Settings opens (establishing `origin`), then user focuses Global Search.
        overlays.focus.capture(&mut inputs, false, false);
        let field = settings_keys::GLOBAL_SEARCH;
        inputs
            .form_fields
            .insert(field.into(), TextInputState::with_text("query"));
        inputs.active_form_key = Some(field.into());

        // 2. The workbench can reconcile focus before any plugin focus sync.
        // Capture the search field once, before visibility checks clear its key.
        let has_trusted_modal = true;
        let blocking = overlays.has_menu_or_modal() || has_trusted_modal;
        assert!(!overlays.focus.needs_capture(blocking, false, false));
        assert!(
            overlays
                .focus
                .needs_capture(blocking, has_trusted_modal, false)
        );
        overlays.focus.capture(&mut inputs, false, true);
        assert!(inputs.active_form_key.is_none());
        assert!(
            !overlays
                .focus
                .needs_capture(blocking, has_trusted_modal, true)
        );
        let covering_form = has_trusted_modal || overlays.dialog.is_some();
        assert_eq!(
            overlays.focus.release(blocking, covering_form, true, None),
            None
        );
        assert!(overlays.focus.active());

        // 3. Once the trusted workbench modal closes, focus returns cleanly to Settings search.
        let has_trusted_modal = false;
        let blocking = overlays.has_menu_or_modal() || has_trusted_modal;
        let covering_form = has_trusted_modal || overlays.dialog.is_some();
        let target = overlays
            .focus
            .release(blocking, covering_form, true, None)
            .expect("restores covered settings field");
        assert_eq!(
            target.validated(&inputs, false, |key| {
                !has_trusted_modal && overlays.is_settings_form_key_visible(key, true)
            }),
            FocusTarget::Form(field.into())
        );
    }
}
